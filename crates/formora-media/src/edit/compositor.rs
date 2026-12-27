//! Linear-light multi-track video compositor for `edit.render`.
//! See `docs/video-editing.md`.
use crate::avi::{DemuxedAvi, VideoCodec, decode_video_frame, demux_avi};
use formora_core::edit_timeline::{
    EditClipDoc, EditTimelineDoc, EditTransitionDoc, FrameSequenceFormat, MAX_EDIT_FRAMES,
    MediaAssetDoc, MediaKind, TrackKind, TransitionKind, parse_track_kind, track_sort_key,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::image::{linear_to_srgb, srgb_u8_to_linear_rgba};
use formora_core::operation::Result;
use formora_core::project::AssetId;
use formora_render::exr_io::{MAX_IMAGE_PIXELS, decode_multilayer_exr};
use png::{ColorType, Decoder, Transformations};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

/// Linear-light RGBA float image (`width * height` pixels of `[r, g, b, a]`).
#[derive(Debug, Clone)]
pub struct LinearRgbaFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 4]>,
}

impl LinearRgbaFrame {
    pub fn black(width: u32, height: u32) -> Self {
        let count = (width as usize) * (height as usize);
        Self {
            width,
            height,
            pixels: vec![[0.0, 0.0, 0.0, 1.0]; count],
        }
    }

    /// Returns a nearest-neighbor resized copy if dimensions differ from `(target_w, target_h)`.
    pub fn fit_to(&self, target_w: u32, target_h: u32) -> Self {
        if self.width == target_w && self.height == target_h {
            return self.clone();
        }
        let tw = target_w as usize;
        let th = target_h as usize;
        let sw = self.width as usize;
        let sh = self.height as usize;
        let mut pixels = Vec::with_capacity(tw * th);
        for y in 0..th {
            let sy = ((y as u64) * (sh as u64) / (th as u64)).min((sh - 1) as u64) as usize;
            for x in 0..tw {
                let sx = ((x as u64) * (sw as u64) / (tw as u64)).min((sw - 1) as u64) as usize;
                pixels.push(self.pixels[sy * sw + sx]);
            }
        }
        Self {
            width: target_w,
            height: target_h,
            pixels,
        }
    }

    /// Encodes linear RGBA pixels into display sRGB packed `RGB8`.
    pub fn to_srgb_rgb8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 3);
        for px in &self.pixels {
            for &c in &px[0..3] {
                let srgb = linear_to_srgb(f64::from(c).clamp(0.0, 1.0));
                out.push(libm::round(srgb.clamp(0.0, 1.0) * 255.0) as u8);
            }
        }
        out
    }
}

/// Decodes a PNG byte slice preserving alpha into a linear-light [`LinearRgbaFrame`].
pub fn decode_png_linear_rgba(bytes: &[u8]) -> Result<LinearRgbaFrame> {
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| {
        Error::new(
            Code::MediaUnsupportedFormat,
            "/file",
            format!("invalid PNG image: {e}"),
        )
    })?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| Error::new(Code::MediaUnsupportedFormat, "/file", "PNG size overflows"))?;
    if buf_size > 256 * 1024 * 1024 {
        return Err(Error::new(
            Code::LimitExceeded,
            "/file",
            "PNG frame exceeds 256 MiB decoded limit",
        ));
    }
    let mut buf = vec![0u8; buf_size];
    let info = reader.next_frame(&mut buf).map_err(|e| {
        Error::new(
            Code::MediaUnsupportedFormat,
            "/file",
            format!("PNG decode failed: {e}"),
        )
    })?;
    let raw = &buf[..info.buffer_size()];
    let mut pixels = Vec::with_capacity((info.width as usize) * (info.height as usize));
    match info.color_type {
        ColorType::Rgba => {
            for p in raw.chunks_exact(4) {
                let lin = srgb_u8_to_linear_rgba([p[0], p[1], p[2], p[3]]);
                pixels.push([lin[0] as f32, lin[1] as f32, lin[2] as f32, lin[3] as f32]);
            }
        }
        ColorType::Rgb => {
            for p in raw.chunks_exact(3) {
                let lin = srgb_u8_to_linear_rgba([p[0], p[1], p[2], 255]);
                pixels.push([lin[0] as f32, lin[1] as f32, lin[2] as f32, 1.0]);
            }
        }
        ColorType::Grayscale => {
            for &g in raw {
                let lin = srgb_u8_to_linear_rgba([g, g, g, 255]);
                pixels.push([lin[0] as f32, lin[1] as f32, lin[2] as f32, 1.0]);
            }
        }
        ColorType::GrayscaleAlpha => {
            for p in raw.chunks_exact(2) {
                let lin = srgb_u8_to_linear_rgba([p[0], p[0], p[0], p[1]]);
                pixels.push([lin[0] as f32, lin[1] as f32, lin[2] as f32, lin[3] as f32]);
            }
        }
        ColorType::Indexed => {
            return Err(Error::new(
                Code::MediaUnsupportedFormat,
                "/file",
                "indexed PNG frame is not supported",
            ));
        }
    }
    Ok(LinearRgbaFrame {
        width: info.width,
        height: info.height,
        pixels,
    })
}

/// Decodes an OpenEXR 2.0 byte slice into a linear-light [`LinearRgbaFrame`].
pub fn decode_exr_linear_rgba(bytes: &[u8]) -> Result<LinearRgbaFrame> {
    let img = decode_multilayer_exr(bytes, Path::new("frame.exr"), "/file", MAX_IMAGE_PIXELS)
        .map_err(|e| {
            Error::new(
                Code::MediaUnsupportedFormat,
                "/file",
                format!("invalid OpenEXR frame: {}", e.message),
            )
        })?;
    let layer = img
        .layers
        .iter()
        .find(|l| l.name == "color")
        .or_else(|| img.layers.first())
        .ok_or_else(|| {
            Error::new(
                Code::MediaUnsupportedFormat,
                "/file",
                "OpenEXR frame contains no image layers",
            )
        })?;
    let count = (img.width as usize) * (img.height as usize);
    let find_ch = |name: &str| {
        layer
            .channels
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.data.as_slice())
    };
    let r = find_ch("R");
    let g = find_ch("G");
    let b = find_ch("B");
    let a = find_ch("A");
    let mut pixels = Vec::with_capacity(count);
    for i in 0..count {
        let rv = r.and_then(|s| s.get(i).copied()).unwrap_or(0.0);
        let gv = g.and_then(|s| s.get(i).copied()).unwrap_or(0.0);
        let bv = b.and_then(|s| s.get(i).copied()).unwrap_or(0.0);
        let av = a.and_then(|s| s.get(i).copied()).unwrap_or(1.0);
        pixels.push([rv, gv, bv, av]);
    }
    Ok(LinearRgbaFrame {
        width: img.width,
        height: img.height,
        pixels,
    })
}

/// Converts packed sRGB RGB8 bytes into a linear-light [`LinearRgbaFrame`].
fn rgb8_srgb_to_linear_rgba(width: u32, height: u32, rgb: &[u8]) -> LinearRgbaFrame {
    let mut pixels = Vec::with_capacity((width as usize) * (height as usize));
    for p in rgb.chunks_exact(3) {
        let lin = srgb_u8_to_linear_rgba([p[0], p[1], p[2], 255]);
        pixels.push([lin[0] as f32, lin[1] as f32, lin[2] as f32, 1.0]);
    }
    LinearRgbaFrame {
        width,
        height,
        pixels,
    }
}

/// Composites `src` over `dst` in linear light using Porter-Duff alpha-over.
fn alpha_over(dst: &mut LinearRgbaFrame, src: &LinearRgbaFrame) {
    for (d, s) in dst.pixels.iter_mut().zip(src.pixels.iter()) {
        let sa = s[3].clamp(0.0, 1.0);
        let inv = 1.0 - sa;
        d[0] = s[0] * sa + d[0] * inv;
        d[1] = s[1] * sa + d[1] * inv;
        d[2] = s[2] * sa + d[2] * inv;
        d[3] = sa + d[3] * inv;
    }
}

/// Blends two same-sized linear RGBA frames according to `kind` at progress `t` in `[0, 1]`.
fn blend_transition(
    from: &LinearRgbaFrame,
    to: &LinearRgbaFrame,
    kind: TransitionKind,
    t: f64,
) -> LinearRgbaFrame {
    let w = from.width;
    let h = from.height;
    let mut pixels = Vec::with_capacity((w as usize) * (h as usize));
    match kind {
        TransitionKind::Cross | TransitionKind::AudioCrossfade => {
            let tf = t as f32;
            let inv = 1.0 - tf;
            for (a, b) in from.pixels.iter().zip(to.pixels.iter()) {
                pixels.push([
                    a[0] * inv + b[0] * tf,
                    a[1] * inv + b[1] * tf,
                    a[2] * inv + b[2] * tf,
                    a[3] * inv + b[3] * tf,
                ]);
            }
        }
        TransitionKind::Wipe => {
            let wf = w as f64;
            for y in 0..(h as usize) {
                for x in 0..(w as usize) {
                    let idx = y * (w as usize) + x;
                    let u = ((x as f64) + 0.5) / wf;
                    if u < t {
                        pixels.push(to.pixels[idx]);
                    } else {
                        pixels.push(from.pixels[idx]);
                    }
                }
            }
        }
    }
    LinearRgbaFrame {
        width: w,
        height: h,
        pixels,
    }
}

/// Decodes frames from project assets with a single-frame cache per media clip.
struct FrameLoader<'a, F>
where
    F: Fn(&AssetId) -> Result<Arc<[u8]>>,
{
    media_clips: &'a BTreeMap<String, MediaAssetDoc>,
    read_asset: F,
    demuxed_avis: BTreeMap<String, (VideoCodec, DemuxedAvi)>,
    last_frame: BTreeMap<String, (u64, LinearRgbaFrame)>,
}

impl<'a, F> FrameLoader<'a, F>
where
    F: Fn(&AssetId) -> Result<Arc<[u8]>>,
{
    fn new(media_clips: &'a BTreeMap<String, MediaAssetDoc>, read_asset: F) -> Self {
        Self {
            media_clips,
            read_asset,
            demuxed_avis: BTreeMap::new(),
            last_frame: BTreeMap::new(),
        }
    }

    fn load_frame(&mut self, media_id: &str, frame_idx: u64) -> Result<LinearRgbaFrame> {
        let Some(media) = self.media_clips.get(media_id) else {
            return Err(Error::new(
                Code::MediaNotFound,
                "/media",
                format!("media clip {} does not exist", quoted(media_id)),
            ));
        };
        let clamped_idx = frame_idx.min(media.frames.saturating_sub(1));
        if let Some((cached_idx, cached_frame)) = self.last_frame.get(media_id) {
            if *cached_idx == clamped_idx {
                return Ok(cached_frame.clone());
            }
        }

        let frame = match media.kind {
            MediaKind::FrameSequence => {
                let asset_str = media.assets.get(clamped_idx as usize).ok_or_else(|| {
                    Error::new(
                        Code::EditSourceOutOfRange,
                        "/source_start",
                        format!("frame {clamped_idx} missing in media {}", quoted(media_id)),
                    )
                })?;
                let asset_id: AssetId = asset_str.parse()?;
                let bytes = (self.read_asset)(&asset_id)?;
                match media.frame_format.unwrap_or(FrameSequenceFormat::Png) {
                    FrameSequenceFormat::Png => decode_png_linear_rgba(&bytes)?,
                    FrameSequenceFormat::Exr => decode_exr_linear_rgba(&bytes)?,
                }
            }
            MediaKind::Avi => {
                if !self.demuxed_avis.contains_key(media_id) {
                    let asset_id: AssetId = media.assets[0].parse()?;
                    let bytes = (self.read_asset)(&asset_id)?;
                    let demux = demux_avi(&bytes)?;
                    let codec = match demux.probe.codec.as_str() {
                        "mjpeg" => VideoCodec::Mjpeg,
                        "png" => VideoCodec::Png,
                        other => {
                            return Err(Error::new(
                                Code::VideoUnsupportedCodec,
                                "",
                                format!("unsupported AVI codec {other}"),
                            ));
                        }
                    };
                    self.demuxed_avis
                        .insert(media_id.to_owned(), (codec, demux));
                }
                let (codec, demux) = &self.demuxed_avis[media_id];
                let payload = demux
                    .video_chunks
                    .get(clamped_idx as usize)
                    .ok_or_else(|| {
                        Error::new(
                            Code::EditSourceOutOfRange,
                            "/source_start",
                            format!(
                                "AVI frame {clamped_idx} missing in media {}",
                                quoted(media_id)
                            ),
                        )
                    })?;
                let (w, h, rgb) = decode_video_frame(*codec, payload)?;
                rgb8_srgb_to_linear_rgba(w, h, &rgb)
            }
        };
        self.last_frame
            .insert(media_id.to_owned(), (clamped_idx, frame.clone()));
        Ok(frame)
    }
}

/// Maps timeline frame `frame` to the source frame index for `clip`, clamped to clip bounds.
fn clip_source_frame(clip: &EditClipDoc, frame: u64, media_frames: u64) -> u64 {
    let local = if frame < clip.at {
        0
    } else if frame >= clip.end() {
        clip.frames.saturating_sub(1)
    } else {
        frame - clip.at
    };
    let offset = libm::floor((local as f64) * clip.speed) as u64;
    clip.source_start
        .saturating_add(offset)
        .min(media_frames.saturating_sub(1))
}

/// Renders all video frames `0..edit.total_frames()` to packed sRGB `RGB8` buffers.
pub fn render_edit_video_frames<F>(
    edit: &EditTimelineDoc,
    media_clips: &BTreeMap<String, MediaAssetDoc>,
    read_asset: F,
) -> Result<Vec<Vec<u8>>>
where
    F: Fn(&AssetId) -> Result<Arc<[u8]>>,
{
    let total_frames = edit.total_frames();
    if total_frames > MAX_EDIT_FRAMES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/edit",
            format!("timeline length {total_frames} exceeds limit {MAX_EDIT_FRAMES}"),
        ));
    }
    let frame_pixels = u64::from(edit.width)
        .checked_mul(u64::from(edit.height))
        .ok_or_else(|| Error::new(Code::LimitExceeded, "/width", "frame dimensions overflow"))?;
    let linear_frame_bytes = frame_pixels
        .checked_mul(16)
        .ok_or_else(|| Error::new(Code::LimitExceeded, "/width", "frame buffer size overflows"))?;
    if linear_frame_bytes > 256 * 1024 * 1024 {
        return Err(Error::new(
            Code::LimitExceeded,
            "/width",
            format!("single linear frame ({linear_frame_bytes} bytes) exceeds 256 MiB limit"),
        ));
    }
    let total_rgb_bytes = total_frames
        .checked_mul(frame_pixels)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| {
            Error::new(
                Code::VideoTooLarge,
                "/output",
                "video buffer size overflows",
            )
        })?;
    if total_rgb_bytes > 2_147_483_648 {
        return Err(Error::new(
            Code::VideoTooLarge,
            "/output",
            format!("decoded video frames ({total_rgb_bytes} bytes) exceed 2 GiB limit"),
        ));
    }
    let mut track_set: BTreeSet<&str> = BTreeSet::new();
    for clip in edit.clips.values() {
        if parse_track_kind(&clip.track) == Some(TrackKind::Video) {
            track_set.insert(clip.track.as_str());
        }
    }
    let mut tracks: Vec<&str> = track_set.into_iter().collect();
    tracks.sort_by_key(|t| track_sort_key(t));

    // Group clips and video transitions per track.
    let mut track_clips: BTreeMap<&str, Vec<&EditClipDoc>> = BTreeMap::new();
    for &t in &tracks {
        let mut list: Vec<&EditClipDoc> = edit.clips.values().filter(|c| c.track == t).collect();
        list.sort_by_key(|c| (c.at, c.id.as_str()));
        track_clips.insert(t, list);
    }
    let mut track_transitions: BTreeMap<&str, Vec<&EditTransitionDoc>> = BTreeMap::new();
    for tr in &edit.transitions {
        if tr.kind == TransitionKind::AudioCrossfade {
            continue;
        }
        if let Some(from_clip) = edit.clips.get(&tr.from) {
            if parse_track_kind(&from_clip.track) == Some(TrackKind::Video) {
                track_transitions
                    .entry(from_clip.track.as_str())
                    .or_default()
                    .push(tr);
            }
        }
    }

    let mut loader = FrameLoader::new(media_clips, read_asset);
    let mut out_frames = Vec::with_capacity(total_frames as usize);

    for f in 0..total_frames {
        let mut canvas = LinearRgbaFrame::black(edit.width, edit.height);
        for &track in &tracks {
            // Check if a video transition covers frame `f` on this track.
            let active_tr = track_transitions.get(track).and_then(|trs| {
                trs.iter()
                    .copied()
                    .find(|t| f >= t.start_frame && f < t.end_frame)
            });
            if let Some(tr) = active_tr {
                let Some(from_clip) = edit.clips.get(&tr.from) else {
                    continue;
                };
                let Some(to_clip) = edit.clips.get(&tr.to) else {
                    continue;
                };
                let from_len = media_clips.get(&from_clip.media).map_or(1, |m| m.frames);
                let to_len = media_clips.get(&to_clip.media).map_or(1, |m| m.frames);
                let src_a = clip_source_frame(from_clip, f, from_len);
                let src_b = clip_source_frame(to_clip, f, to_len);
                let frame_a = loader
                    .load_frame(&from_clip.media, src_a)?
                    .fit_to(edit.width, edit.height);
                let frame_b = loader
                    .load_frame(&to_clip.media, src_b)?
                    .fit_to(edit.width, edit.height);
                let k = f - tr.start_frame;
                let t = ((k as f64) + 0.5) / (tr.frames as f64);
                let blended = blend_transition(&frame_a, &frame_b, tr.kind, t);
                alpha_over(&mut canvas, &blended);
                continue;
            }

            if let Some(clip) = track_clips
                .get(track)
                .and_then(|clips| clips.iter().copied().find(|c| f >= c.at && f < c.end()))
            {
                let media_len = media_clips.get(&clip.media).map_or(1, |m| m.frames);
                let src_idx = clip_source_frame(clip, f, media_len);
                let frame = loader
                    .load_frame(&clip.media, src_idx)?
                    .fit_to(edit.width, edit.height);
                alpha_over(&mut canvas, &frame);
            }
        }
        out_frames.push(canvas.to_srgb_rgb8());
    }

    Ok(out_frames)
}

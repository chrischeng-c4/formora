//! Clean-room CPU linear-light premultiplied RGBA compositor engine.
//! See `docs/compositor.md`.
pub mod operations;

use formora_core::composite::{
    CompositeGraphDoc, CompositeIssue, CompositeNode, MAX_COMPOSITE_DIM, MAX_COMPOSITE_FRAMES,
    MAX_PATTERN_WIDTH, validate_graph,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::image::{linear_to_srgb, srgb_to_linear};
use formora_core::tracking_mask::SplineMaskDoc;
use formora_render::exr_io::{
    ExrChannelData, ExrLayer, MAX_IMAGE_FILE_BYTES, MAX_IMAGE_PIXELS, MultiLayerExr,
    decode_multilayer_exr, decode_png_linear, encode_multilayer_exr,
};
use png::{ColorType, Encoder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Maximum worker threads permitted for `composite.render`.
pub const MAX_RENDER_THREADS: usize = 64;

/// Output container format for `composite.render`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    #[default]
    Png,
    Exr,
}

impl OutputFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Exr => "exr",
        }
    }
}

/// Linear-light premultiplied RGBA `f32` image buffer (row-major top-to-bottom).
#[derive(Debug, Clone)]
pub struct LinearRgba {
    pub width: u32,
    pub height: u32,
    /// Interleaved `[r*a, g*a, b*a, a]`, length `width * height * 4`.
    pub data: Vec<f32>,
}

/// Single-channel linear `f32` mask buffer (row-major top-to-bottom).
#[derive(Debug, Clone)]
pub struct MaskBuffer {
    pub width: u32,
    pub height: u32,
    /// Scalar values in `0.0..=1.0`, length `width * height`.
    pub data: Vec<f32>,
}

#[derive(Debug, Clone)]
enum SocketValue {
    Image(LinearRgba),
    Mask(MaskBuffer),
}

/// Result of sampling a pixel or rectangular region with `image.sample`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ImageSampleResult {
    pub file: PathBuf,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
    pub sample_width: u32,
    pub sample_height: u32,
    pub linear: [f64; 4],
    pub srgb: [f64; 4],
}

/// Summary returned by `composite.render`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RenderFramesResult {
    pub graph: String,
    pub output: PathBuf,
    pub format: String,
    pub start: u64,
    pub end: u64,
    pub frames: u64,
    pub threads: usize,
    pub width: u32,
    pub height: u32,
}

fn check_dims(w: u32, h: u32, path: &str) -> Result<(), Error> {
    if w == 0 || h == 0 {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            path,
            format!("image dimensions must be >= 1, got {w}x{h}"),
        ));
    }
    if w > MAX_COMPOSITE_DIM || h > MAX_COMPOSITE_DIM {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!(
                "image dimensions {w}x{h} exceed maximum {MAX_COMPOSITE_DIM}x{MAX_COMPOSITE_DIM}"
            ),
        ));
    }
    Ok(())
}

fn read_bytes_bounded(path: &Path, json_path: &str) -> Result<Vec<u8>, Error> {
    let meta = fs::metadata(path).map_err(|e| {
        Error::new(
            Code::ImageInvalid,
            json_path,
            format!("cannot read {}: {e}", quoted(&path.to_string_lossy())),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::ImageInvalid,
            json_path,
            format!("{} is not a regular file", quoted(&path.to_string_lossy())),
        ));
    }
    let file = File::open(path).map_err(|e| {
        Error::new(
            Code::ImageInvalid,
            json_path,
            format!("cannot open {}: {e}", quoted(&path.to_string_lossy())),
        )
    })?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_IMAGE_FILE_BYTES) as usize);
    file.take(MAX_IMAGE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            Error::new(
                Code::ImageInvalid,
                json_path,
                format!("cannot read {}: {e}", quoted(&path.to_string_lossy())),
            )
        })?;
    if bytes.len() as u64 > MAX_IMAGE_FILE_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            json_path,
            format!(
                "{} exceeds the {MAX_IMAGE_FILE_BYTES}-byte limit",
                quoted(&path.to_string_lossy())
            ),
        ));
    }
    Ok(bytes)
}

fn is_exr_file(path: &Path, bytes: &[u8]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exr"))
        || bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01])
}

fn extract_exr_layer_rgba(
    exr: &MultiLayerExr,
    pass: Option<&str>,
    json_path: &str,
    file_path: &Path,
) -> Result<(u32, u32, Vec<f32>), Error> {
    let target_name = pass.unwrap_or("color");
    let layer = exr
        .layers
        .iter()
        .find(|l| l.name == target_name)
        .or_else(|| {
            if pass.is_none() && exr.layers.len() == 1 {
                exr.layers.first()
            } else {
                None
            }
        })
        .ok_or_else(|| {
            let names: Vec<&str> = exr.layers.iter().map(|l| l.name.as_str()).collect();
            Error::new(
                Code::CompositeInvalidParameter,
                json_path,
                format!(
                    "EXR {} does not contain pass/layer {} (available: {})",
                    quoted(&file_path.to_string_lossy()),
                    quoted(target_name),
                    names.join(", ")
                ),
            )
        })?;

    let find_ch = |name: &str| layer.channels.iter().find(|c| c.name == name);
    let pixels = (exr.width as usize) * (exr.height as usize);
    let mut out = vec![0.0f32; pixels * 4];

    if let (Some(r), Some(g), Some(b)) = (find_ch("R"), find_ch("G"), find_ch("B")) {
        let a = find_ch("A");
        for i in 0..pixels {
            out[i * 4] = r.data[i];
            out[i * 4 + 1] = g.data[i];
            out[i * 4 + 2] = b.data[i];
            out[i * 4 + 3] = a.map_or(1.0, |ch| ch.data[i]);
        }
    } else if let (Some(x), Some(y), Some(z)) = (find_ch("X"), find_ch("Y"), find_ch("Z")) {
        for i in 0..pixels {
            out[i * 4] = x.data[i];
            out[i * 4 + 1] = y.data[i];
            out[i * 4 + 2] = z.data[i];
            out[i * 4 + 3] = 1.0;
        }
    } else if let Some(ch) = find_ch("ID")
        .or_else(|| find_ch("Z"))
        .or_else(|| find_ch("V"))
        .or_else(|| layer.channels.first())
    {
        for i in 0..pixels {
            let v = ch.data[i];
            out[i * 4] = v;
            out[i * 4 + 1] = v;
            out[i * 4 + 2] = v;
            out[i * 4 + 3] = 1.0;
        }
    } else {
        return Err(Error::new(
            Code::ImageInvalid,
            json_path,
            format!("EXR layer {} has no channels", quoted(&layer.name)),
        ));
    }

    Ok((exr.width, exr.height, out))
}

fn load_image_buffer(
    path: &Path,
    pass: Option<&str>,
    colorspace: &str,
    premultiplied: Option<bool>,
    json_path: &str,
) -> Result<LinearRgba, Error> {
    let bytes = read_bytes_bounded(path, json_path)?;
    let exr_mode = is_exr_file(path, &bytes);
    let (w, h, mut data) = if exr_mode {
        let exr = decode_multilayer_exr(&bytes, path, json_path, MAX_IMAGE_PIXELS)?;
        extract_exr_layer_rgba(&exr, pass, json_path, path)?
    } else {
        let img = decode_png_linear(&bytes, path, json_path, MAX_IMAGE_PIXELS)?;
        (img.width, img.height, img.data)
    };
    check_dims(w, h, json_path)?;

    let decode_srgb = match colorspace {
        "srgb" => true,
        "linear" => false,
        _ => !exr_mode,
    };
    let is_premul = premultiplied.unwrap_or(exr_mode);

    if decode_srgb || !is_premul {
        for px in data.chunks_exact_mut(4) {
            if decode_srgb {
                px[0] = srgb_to_linear(f64::from(px[0])) as f32;
                px[1] = srgb_to_linear(f64::from(px[1])) as f32;
                px[2] = srgb_to_linear(f64::from(px[2])) as f32;
            }
            if !is_premul {
                let a = px[3];
                px[0] *= a;
                px[1] *= a;
                px[2] *= a;
            }
        }
    }

    Ok(LinearRgba {
        width: w,
        height: h,
        data,
    })
}

/// Samples a pixel or rectangular region average from a PNG or EXR image file.
pub fn sample_image_region(
    path: &Path,
    pass: Option<&str>,
    x: u32,
    y: u32,
    sample_width: u32,
    sample_height: u32,
) -> Result<ImageSampleResult, Error> {
    if sample_width == 0 || sample_height == 0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/width",
            "sample width and height must both be >= 1",
        ));
    }
    let bytes = read_bytes_bounded(path, "/file")?;
    let exr_mode = is_exr_file(path, &bytes);
    let (w, h, data) = if exr_mode {
        let exr = decode_multilayer_exr(&bytes, path, "/file", MAX_IMAGE_PIXELS)?;
        extract_exr_layer_rgba(&exr, pass, "/file", path)?
    } else {
        let img = decode_png_linear(&bytes, path, "/file", MAX_IMAGE_PIXELS)?;
        (img.width, img.height, img.data)
    };

    let x_end = x
        .checked_add(sample_width)
        .ok_or_else(|| Error::new(Code::InputInvalid, "/x", "sample x range overflows u32"))?;
    let y_end = y
        .checked_add(sample_height)
        .ok_or_else(|| Error::new(Code::InputInvalid, "/y", "sample y range overflows u32"))?;
    if x_end > w || y_end > h {
        return Err(Error::new(
            Code::InputInvalid,
            "/x",
            format!("sample region {x}..{x_end} x {y}..{y_end} exceeds image bounds {w}x{h}"),
        ));
    }

    let mut sum_lin = [0.0f64; 4];
    let mut sum_srgb = [0.0f64; 4];
    for sy in y..y_end {
        for sx in x..x_end {
            let idx = ((sy * w + sx) * 4) as usize;
            let raw = [
                f64::from(data[idx]),
                f64::from(data[idx + 1]),
                f64::from(data[idx + 2]),
                f64::from(data[idx + 3]),
            ];
            if exr_mode {
                sum_lin[0] += raw[0];
                sum_lin[1] += raw[1];
                sum_lin[2] += raw[2];
                sum_lin[3] += raw[3];
                sum_srgb[0] += linear_to_srgb(raw[0]);
                sum_srgb[1] += linear_to_srgb(raw[1]);
                sum_srgb[2] += linear_to_srgb(raw[2]);
                sum_srgb[3] += raw[3];
            } else {
                sum_srgb[0] += raw[0];
                sum_srgb[1] += raw[1];
                sum_srgb[2] += raw[2];
                sum_srgb[3] += raw[3];
                sum_lin[0] += srgb_to_linear(raw[0]);
                sum_lin[1] += srgb_to_linear(raw[1]);
                sum_lin[2] += srgb_to_linear(raw[2]);
                sum_lin[3] += raw[3];
            }
        }
    }
    let count = f64::from(sample_width) * f64::from(sample_height);
    let linear = [
        sum_lin[0] / count,
        sum_lin[1] / count,
        sum_lin[2] / count,
        sum_lin[3] / count,
    ];
    let srgb = [
        sum_srgb[0] / count,
        sum_srgb[1] / count,
        sum_srgb[2] / count,
        sum_srgb[3] / count,
    ];
    Ok(ImageSampleResult {
        file: path.to_path_buf(),
        format: if exr_mode { "exr" } else { "png" }.to_owned(),
        width: w,
        height: h,
        x,
        y,
        sample_width,
        sample_height,
        linear,
        srgb,
    })
}

fn format_frame_pattern(pattern: &str, frame: u64) -> String {
    // Support `{frame:0N}`, `{frame}`, `<frame:0N>`, `<frame>`, and `####`.
    for (open, close) in [("{frame", '}'), ("<frame", '>')] {
        if let Some(start) = pattern.find(open) {
            let after = &pattern[start + open.len()..];
            if let Some(end_rel) = after.find(close) {
                let spec = &after[..end_rel];
                let width = spec
                    .strip_prefix(':')
                    .and_then(|s| s.strip_prefix('0').or(Some(s)))
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(0)
                    .min(MAX_PATTERN_WIDTH);
                let formatted = if width > 0 {
                    format!("{frame:0width$}")
                } else {
                    frame.to_string()
                };
                let mut out = String::with_capacity(pattern.len() + 8);
                out.push_str(&pattern[..start]);
                out.push_str(&formatted);
                out.push_str(&after[end_rel + 1..]);
                return out;
            }
        }
    }
    if let Some(start) = pattern.find('#') {
        let count = pattern[start..]
            .bytes()
            .take_while(|&b| b == b'#')
            .count()
            .min(MAX_PATTERN_WIDTH);
        let raw_len = pattern[start..].bytes().take_while(|&b| b == b'#').count();
        let mut out = String::with_capacity(pattern.len() + 8);
        out.push_str(&pattern[..start]);
        out.push_str(&format!("{frame:0count$}"));
        out.push_str(&pattern[start + raw_len..]);
        return out;
    }
    pattern.to_owned()
}

/// Resolves the image path for `frame` from a `sequence_input` node's parameters.
pub fn resolve_sequence_path(
    params: &BTreeMap<String, Value>,
    frame: u64,
    node_id: &str,
) -> Result<PathBuf, Error> {
    let offset = params
        .get("frame_offset")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let resolved = i128::from(frame) + i128::from(offset);
    if resolved < 0 || resolved > i128::from(u64::MAX) {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            format!("/nodes/{node_id}/params/frame_offset"),
            format!("frame {frame} with offset {offset} is out of range"),
        ));
    }
    let idx = resolved as u64;
    if let Some(pattern) = params.get("pattern").and_then(Value::as_str) {
        return Ok(PathBuf::from(format_frame_pattern(pattern, idx)));
    }
    if let Some(dir) = params.get("dir").and_then(Value::as_str) {
        let base = Path::new(dir);
        let exr = base.join(format!("{idx:06}.exr"));
        if exr.is_file() {
            return Ok(exr);
        }
        let png = base.join(format!("{idx:06}.png"));
        if png.is_file() {
            return Ok(png);
        }
        return Ok(exr);
    }
    Err(Error::new(
        Code::CompositeInvalidParameter,
        format!("/nodes/{node_id}/params"),
        "sequence_input requires either \"dir\" or \"pattern\"",
    ))
}

/// Checks file existence for `image_input` and `sequence_input` nodes on disk.
pub fn validate_graph_files(
    graph: &CompositeGraphDoc,
    frame_range: Option<(u64, u64)>,
) -> Vec<CompositeIssue> {
    let mut issues = Vec::new();
    for (id, node) in &graph.nodes {
        match node.node_type.as_str() {
            "image_input" => {
                if let Some(p) = node.params.get("path").and_then(Value::as_str) {
                    if !Path::new(p).is_file() {
                        issues.push(CompositeIssue {
                            code: Code::ImageInvalid.as_str().to_owned(),
                            path: format!("/nodes/{id}/params/path"),
                            message: format!("input image file {} does not exist", quoted(p)),
                            node: Some(id.clone()),
                        });
                    }
                }
            }
            "sequence_input" => {
                let missing_mode = node
                    .params
                    .get("missing")
                    .and_then(Value::as_str)
                    .unwrap_or("error");
                if missing_mode == "black" {
                    continue;
                }
                if let Some((start, end)) = frame_range {
                    let count = end.checked_sub(start).and_then(|d| d.checked_add(1));
                    if count.is_none_or(|c| c > MAX_COMPOSITE_FRAMES) {
                        issues.push(CompositeIssue {
                            code: Code::LimitExceeded.as_str().to_owned(),
                            path: "/end".to_owned(),
                            message: format!(
                                "frame range {start}..={end} exceeds maximum {MAX_COMPOSITE_FRAMES} frames"
                            ),
                            node: Some(id.clone()),
                        });
                        continue;
                    }
                    for f in start..=end {
                        match resolve_sequence_path(&node.params, f, id) {
                            Ok(path) if !path.is_file() => {
                                issues.push(CompositeIssue {
                                    code: Code::ImageInvalid.as_str().to_owned(),
                                    path: format!("/nodes/{id}/params"),
                                    message: format!(
                                        "sequence frame {f} file {} does not exist",
                                        quoted(&path.to_string_lossy())
                                    ),
                                    node: Some(id.clone()),
                                });
                                break;
                            }
                            Err(err) => {
                                issues.push(CompositeIssue {
                                    code: err.code.as_str().to_owned(),
                                    path: err.path,
                                    message: err.message,
                                    node: Some(id.clone()),
                                });
                                break;
                            }
                            _ => {}
                        }
                    }
                } else if let Some(dir) = node.params.get("dir").and_then(Value::as_str) {
                    let dir_path = Path::new(dir);
                    if !dir_path.is_dir() {
                        issues.push(CompositeIssue {
                            code: Code::ImageInvalid.as_str().to_owned(),
                            path: format!("/nodes/{id}/params/dir"),
                            message: format!("sequence directory {} does not exist", quoted(dir)),
                            node: Some(id.clone()),
                        });
                    }
                } else if let Ok(path) = resolve_sequence_path(&node.params, 0, id) {
                    if !path.is_file() {
                        issues.push(CompositeIssue {
                            code: Code::ImageInvalid.as_str().to_owned(),
                            path: format!("/nodes/{id}/params/pattern"),
                            message: format!(
                                "sequence frame 0 file {} does not exist",
                                quoted(&path.to_string_lossy())
                            ),
                            node: Some(id.clone()),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    issues
}

fn param_f64(node: &CompositeNode, key: &str, default: f64) -> f64 {
    node.params
        .get(key)
        .and_then(Value::as_f64)
        .unwrap_or(default)
}

fn param_u32(node: &CompositeNode, key: &str) -> Option<u32> {
    node.params
        .get(key)
        .and_then(Value::as_u64)
        .map(|v| v as u32)
}

fn param_bool(node: &CompositeNode, key: &str, default: bool) -> bool {
    node.params
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn param_str<'a>(node: &'a CompositeNode, key: &str, default: &'a str) -> &'a str {
    node.params
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
}

fn param_rgb(node: &CompositeNode, key: &str, default: [f64; 3]) -> [f64; 3] {
    let Some(arr) = node.params.get(key).and_then(Value::as_array) else {
        return default;
    };
    if arr.len() != 3 {
        return default;
    }
    [
        arr[0].as_f64().unwrap_or(default[0]),
        arr[1].as_f64().unwrap_or(default[1]),
        arr[2].as_f64().unwrap_or(default[2]),
    ]
}

fn param_rgba(node: &CompositeNode, key: &str, default: [f64; 4]) -> [f64; 4] {
    let Some(arr) = node.params.get(key).and_then(Value::as_array) else {
        return default;
    };
    if arr.len() != 4 {
        return default;
    }
    [
        arr[0].as_f64().unwrap_or(default[0]),
        arr[1].as_f64().unwrap_or(default[1]),
        arr[2].as_f64().unwrap_or(default[2]),
        arr[3].as_f64().unwrap_or(default[3]),
    ]
}

fn ensure_same_size(
    a: (u32, u32),
    b: (u32, u32),
    node_id: &str,
    node_type: &str,
) -> Result<(), Error> {
    if a != b {
        return Err(Error::new(
            Code::CompositeSizeMismatch,
            format!("/nodes/{node_id}"),
            format!(
                "node {} ({node_type}) received mismatched image dimensions {}x{} and {}x{}",
                quoted(node_id),
                a.0,
                a.1,
                b.0,
                b.1
            ),
        )
        .hint("insert a transform node to resize inputs to matching dimensions"));
    }
    Ok(())
}

fn unpremul(px: [f32; 4]) -> ([f64; 3], f64) {
    let a = f64::from(px[3]);
    if a > 1e-12 {
        (
            [
                f64::from(px[0]) / a,
                f64::from(px[1]) / a,
                f64::from(px[2]) / a,
            ],
            a,
        )
    } else {
        ([0.0, 0.0, 0.0], 0.0)
    }
}

fn smoothstep(low: f64, high: f64, x: f64) -> f64 {
    if x <= low {
        0.0
    } else if x >= high || (high - low).abs() <= 1e-12 {
        1.0
    } else {
        let u = (x - low) / (high - low);
        u * u * (3.0 - 2.0 * u)
    }
}

fn rgb_to_hsv(rgb: [f64; 3]) -> [f64; 3] {
    let (r, g, b) = (rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let h = if delta <= 1e-12 {
        0.0
    } else if (max - r).abs() <= 1e-12 {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if (max - g).abs() <= 1e-12 {
        (((b - r) / delta) + 2.0) / 6.0
    } else {
        (((r - g) / delta) + 4.0) / 6.0
    };
    let s = if max <= 1e-12 { 0.0 } else { delta / max };
    [h, s, max]
}

fn hsv_to_rgb(hsv: [f64; 3]) -> [f64; 3] {
    let h = hsv[0].rem_euclid(1.0) * 6.0;
    let s = hsv[1].clamp(0.0, 1.0);
    let v = hsv[2].max(0.0);
    let sector = libm::floor(h) as i32;
    let f = h - libm::floor(h);
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match sector {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

fn eval_gaussian_blur(src: &LinearRgba, radius: f64) -> LinearRgba {
    if radius <= 0.0 {
        return src.clone();
    }
    let sigma = (radius / 3.0).max(0.35);
    let half = libm::ceil(radius) as isize;
    let mut weights_f64 = Vec::with_capacity((half as usize) * 2 + 1);
    let inv_two_sigma_sq = 1.0 / (2.0 * sigma * sigma);
    let mut sum = 0.0f64;
    for k in -half..=half {
        let kf = k as f64;
        let w = libm::exp(-(kf * kf) * inv_two_sigma_sq);
        weights_f64.push(w);
        sum += w;
    }
    let weights: Vec<f64> = weights_f64.into_iter().map(|w| w / sum).collect();

    let w = src.width as usize;
    let h = src.height as usize;
    let w_max = (w - 1) as isize;
    let h_max = (h - 1) as isize;

    // Horizontal pass (accumulate in f64 for energy conservation).
    let mut temp = vec![0.0f32; w * h * 4];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f64; 4];
            let xi = x as isize;
            for (ki, &wt) in weights.iter().enumerate() {
                let sx = (xi + ki as isize - half).clamp(0, w_max) as usize;
                let idx = (row + sx) * 4;
                acc[0] += f64::from(src.data[idx]) * wt;
                acc[1] += f64::from(src.data[idx + 1]) * wt;
                acc[2] += f64::from(src.data[idx + 2]) * wt;
                acc[3] += f64::from(src.data[idx + 3]) * wt;
            }
            let out_idx = (row + x) * 4;
            temp[out_idx] = acc[0] as f32;
            temp[out_idx + 1] = acc[1] as f32;
            temp[out_idx + 2] = acc[2] as f32;
            temp[out_idx + 3] = acc[3] as f32;
        }
    }

    // Vertical pass.
    let mut out = vec![0.0f32; w * h * 4];
    for y in 0..h {
        let yi = y as isize;
        for x in 0..w {
            let mut acc = [0.0f64; 4];
            for (ki, &wt) in weights.iter().enumerate() {
                let sy = (yi + ki as isize - half).clamp(0, h_max) as usize;
                let idx = (sy * w + x) * 4;
                acc[0] += f64::from(temp[idx]) * wt;
                acc[1] += f64::from(temp[idx + 1]) * wt;
                acc[2] += f64::from(temp[idx + 2]) * wt;
                acc[3] += f64::from(temp[idx + 3]) * wt;
            }
            let out_idx = (y * w + x) * 4;
            out[out_idx] = acc[0] as f32;
            out[out_idx + 1] = acc[1] as f32;
            out[out_idx + 2] = acc[2] as f32;
            out[out_idx + 3] = acc[3] as f32;
        }
    }

    LinearRgba {
        width: src.width,
        height: src.height,
        data: out,
    }
}

fn eval_transform(src: &LinearRgba, node: &CompositeNode) -> LinearRgba {
    let ow = param_u32(node, "width").unwrap_or(src.width);
    let oh = param_u32(node, "height").unwrap_or(src.height);
    let tx = param_f64(node, "translate_x", 0.0);
    let ty = param_f64(node, "translate_y", 0.0);
    let rot_rad = param_f64(node, "rotate_degrees", 0.0) * std::f64::consts::PI / 180.0;
    let sx = param_f64(node, "scale_x", 1.0);
    let sy = param_f64(node, "scale_y", 1.0);
    let cos_r = libm::cos(rot_rad);
    let sin_r = libm::sin(rot_rad);

    let cx_out = f64::from(ow) * 0.5 + tx;
    let cy_out = f64::from(oh) * 0.5 + ty;
    let cx_in = f64::from(src.width) * 0.5;
    let cy_in = f64::from(src.height) * 0.5;

    let sw = src.width as i32;
    let sh = src.height as i32;
    let sample_clamped = |ix: i32, iy: i32| -> [f64; 4] {
        if ix < 0 || iy < 0 || ix >= sw || iy >= sh {
            [0.0; 4]
        } else {
            let idx = ((iy as usize) * (src.width as usize) + (ix as usize)) * 4;
            [
                f64::from(src.data[idx]),
                f64::from(src.data[idx + 1]),
                f64::from(src.data[idx + 2]),
                f64::from(src.data[idx + 3]),
            ]
        }
    };

    let mut out = vec![0.0f32; (ow as usize) * (oh as usize) * 4];
    for dy in 0..oh {
        let py = f64::from(dy) + 0.5 - cy_out;
        for dx in 0..ow {
            let px = f64::from(dx) + 0.5 - cx_out;
            // Inverse rotate then inverse scale.
            let rx = px * cos_r + py * sin_r;
            let ry = -px * sin_r + py * cos_r;
            let src_x = rx / sx + cx_in - 0.5;
            let src_y = ry / sy + cy_in - 0.5;

            if !src_x.is_finite()
                || !src_y.is_finite()
                || src_x < -1.0
                || src_x >= f64::from(sw)
                || src_y < -1.0
                || src_y >= f64::from(sh)
            {
                continue;
            }

            let x0 = libm::floor(src_x) as i32;
            let y0 = libm::floor(src_y) as i32;
            let fx = src_x - f64::from(x0);
            let fy = src_y - f64::from(y0);

            let p00 = sample_clamped(x0, y0);
            let p10 = sample_clamped(x0 + 1, y0);
            let p01 = sample_clamped(x0, y0 + 1);
            let p11 = sample_clamped(x0 + 1, y0 + 1);

            let out_idx = ((dy as usize) * (ow as usize) + (dx as usize)) * 4;
            for c in 0..4 {
                let top = p00[c] * (1.0 - fx) + p10[c] * fx;
                let bot = p01[c] * (1.0 - fx) + p11[c] * fx;
                out[out_idx + c] = (top * (1.0 - fy) + bot * fy) as f32;
            }
        }
    }

    LinearRgba {
        width: ow,
        height: oh,
        data: out,
    }
}

/// Evaluates a validated composite graph for a single frame index with no external spline masks.
pub fn evaluate_frame(
    graph: &CompositeGraphDoc,
    order: &[String],
    frame: u64,
) -> Result<LinearRgba, Error> {
    let empty = BTreeMap::new();
    evaluate_frame_with_masks(graph, order, frame, &empty)
}

/// Evaluates a validated composite graph for a single frame index with access to `scene.masks`.
pub fn evaluate_frame_with_masks(
    graph: &CompositeGraphDoc,
    order: &[String],
    frame: u64,
    masks: &BTreeMap<String, SplineMaskDoc>,
) -> Result<LinearRgba, Error> {
    let mut incoming: BTreeMap<(&str, &str), (&str, &str)> = BTreeMap::new();
    for link in &graph.links {
        incoming.insert(
            (link.to_node.as_str(), link.to_socket.as_str()),
            (link.from_node.as_str(), link.from_socket.as_str()),
        );
    }

    let mut outputs: BTreeMap<(&str, &str), SocketValue> = BTreeMap::new();
    let mut output_node_id: Option<&str> = None;

    for id in order {
        let id_s = id.as_str();
        let node = &graph.nodes[id_s];
        let get_img = |sock: &str| -> Result<&LinearRgba, Error> {
            let &(src_n, src_s) = incoming.get(&(id_s, sock)).ok_or_else(|| {
                Error::new(
                    Code::CompositeMissingInput,
                    format!("/nodes/{id_s}"),
                    format!(
                        "node {} missing required input {}",
                        quoted(id_s),
                        quoted(sock)
                    ),
                )
            })?;
            match outputs.get(&(src_n, src_s)) {
                Some(SocketValue::Image(img)) => Ok(img),
                _ => Err(Error::new(
                    Code::CompositeTypeMismatch,
                    format!("/nodes/{id_s}"),
                    format!("expected image input for {id_s}.{sock}"),
                )),
            }
        };
        let get_mask = |sock: &str| -> Option<&MaskBuffer> {
            let &(src_n, src_s) = incoming.get(&(id_s, sock))?;
            match outputs.get(&(src_n, src_s)) {
                Some(SocketValue::Mask(m)) => Some(m),
                _ => None,
            }
        };

        match node.node_type.as_str() {
            "image_input" => {
                let path = Path::new(param_str(node, "path", ""));
                let pass = node.params.get("pass").and_then(Value::as_str);
                let cs = param_str(node, "colorspace", "auto");
                let premul = node.params.get("premultiplied").and_then(Value::as_bool);
                let img = load_image_buffer(path, pass, cs, premul, &format!("/nodes/{id_s}"))?;
                outputs.insert((id_s, "image"), SocketValue::Image(img));
            }
            "sequence_input" => {
                let path = resolve_sequence_path(&node.params, frame, id_s)?;
                let missing = param_str(node, "missing", "error");
                let img = if !path.is_file() && missing == "black" {
                    LinearRgba {
                        width: 1,
                        height: 1,
                        data: vec![0.0, 0.0, 0.0, 1.0],
                    }
                } else {
                    let pass = node.params.get("pass").and_then(Value::as_str);
                    let cs = param_str(node, "colorspace", "auto");
                    let premul = node.params.get("premultiplied").and_then(Value::as_bool);
                    load_image_buffer(&path, pass, cs, premul, &format!("/nodes/{id_s}"))?
                };
                outputs.insert((id_s, "image"), SocketValue::Image(img));
            }
            "solid_color" => {
                let w = param_u32(node, "width").unwrap_or(1);
                let h = param_u32(node, "height").unwrap_or(1);
                check_dims(w, h, &format!("/nodes/{id_s}"))?;
                let c = param_rgba(node, "color", [0.0, 0.0, 0.0, 1.0]);
                let a = c[3] as f32;
                let px = [(c[0] as f32) * a, (c[1] as f32) * a, (c[2] as f32) * a, a];
                let n = (w as usize) * (h as usize);
                let mut data = Vec::with_capacity(n * 4);
                for _ in 0..n {
                    data.extend_from_slice(&px);
                }
                outputs.insert(
                    (id_s, "image"),
                    SocketValue::Image(LinearRgba {
                        width: w,
                        height: h,
                        data,
                    }),
                );
            }
            "alpha_over" => {
                let fg = get_img("fg")?;
                let bg = get_img("bg")?;
                ensure_same_size(
                    (fg.width, fg.height),
                    (bg.width, bg.height),
                    id_s,
                    "alpha_over",
                )?;
                let mask = get_mask("mask");
                if let Some(m) = mask {
                    ensure_same_size(
                        (fg.width, fg.height),
                        (m.width, m.height),
                        id_s,
                        "alpha_over",
                    )?;
                }
                let factor = param_f64(node, "factor", 1.0) as f32;
                let pixels = (fg.width as usize) * (fg.height as usize);
                let mut data = vec![0.0f32; pixels * 4];
                for i in 0..pixels {
                    let t = factor * mask.map_or(1.0, |m| m.data[i].clamp(0.0, 1.0));
                    let o = i * 4;
                    let fr = fg.data[o] * t;
                    let fg_g = fg.data[o + 1] * t;
                    let fb = fg.data[o + 2] * t;
                    let fa = fg.data[o + 3] * t;
                    let inv = 1.0 - fa;
                    data[o] = fr + bg.data[o] * inv;
                    data[o + 1] = fg_g + bg.data[o + 1] * inv;
                    data[o + 2] = fb + bg.data[o + 2] * inv;
                    data[o + 3] = fa + bg.data[o + 3] * inv;
                }
                outputs.insert(
                    (id_s, "image"),
                    SocketValue::Image(LinearRgba {
                        width: fg.width,
                        height: fg.height,
                        data,
                    }),
                );
            }
            "mix" => {
                let a = get_img("a")?;
                let b = get_img("b")?;
                ensure_same_size((a.width, a.height), (b.width, b.height), id_s, "mix")?;
                let mask = get_mask("mask");
                if let Some(m) = mask {
                    ensure_same_size((a.width, a.height), (m.width, m.height), id_s, "mix")?;
                }
                let mode = param_str(node, "mode", "mix");
                let factor = param_f64(node, "factor", 1.0);
                let pixels = (a.width as usize) * (a.height as usize);
                let mut data = vec![0.0f32; pixels * 4];
                for i in 0..pixels {
                    let t = (factor * f64::from(mask.map_or(1.0, |m| m.data[i]))).clamp(0.0, 1.0);
                    let o = i * 4;
                    let pa = [a.data[o], a.data[o + 1], a.data[o + 2], a.data[o + 3]];
                    let pb = [b.data[o], b.data[o + 1], b.data[o + 2], b.data[o + 3]];
                    match mode {
                        "add" => {
                            data[o] = (f64::from(pa[0]) + f64::from(pb[0]) * t) as f32;
                            data[o + 1] = (f64::from(pa[1]) + f64::from(pb[1]) * t) as f32;
                            data[o + 2] = (f64::from(pa[2]) + f64::from(pb[2]) * t) as f32;
                            data[o + 3] = pa[3];
                        }
                        "multiply" => {
                            let (ca, aa) = unpremul(pa);
                            let (cb, _) = unpremul(pb);
                            for c in 0..3 {
                                let res = ca[c] * cb[c];
                                data[o + c] = ((ca[c] * (1.0 - t) + res * t) * aa) as f32;
                            }
                            data[o + 3] = pa[3];
                        }
                        "screen" => {
                            let (ca, aa) = unpremul(pa);
                            let (cb, _) = unpremul(pb);
                            for c in 0..3 {
                                let res = ca[c] + cb[c] - ca[c] * cb[c];
                                data[o + c] = ((ca[c] * (1.0 - t) + res * t) * aa) as f32;
                            }
                            data[o + 3] = pa[3];
                        }
                        _ => {
                            let inv = 1.0 - t;
                            for c in 0..4 {
                                data[o + c] =
                                    (f64::from(pa[c]) * inv + f64::from(pb[c]) * t) as f32;
                            }
                        }
                    }
                }
                outputs.insert(
                    (id_s, "image"),
                    SocketValue::Image(LinearRgba {
                        width: a.width,
                        height: a.height,
                        data,
                    }),
                );
            }
            "exposure" => {
                let src = get_img("image")?;
                let mask = get_mask("mask");
                if let Some(m) = mask {
                    ensure_same_size(
                        (src.width, src.height),
                        (m.width, m.height),
                        id_s,
                        "exposure",
                    )?;
                }
                let gain = libm::exp2(param_f64(node, "stops", 0.0));
                let pixels = (src.width as usize) * (src.height as usize);
                let mut data = vec![0.0f32; pixels * 4];
                for i in 0..pixels {
                    let o = i * 4;
                    let t = f64::from(mask.map_or(1.0, |m| m.data[i].clamp(0.0, 1.0)));
                    let eff = 1.0 + (gain - 1.0) * t;
                    data[o] = (f64::from(src.data[o]) * eff) as f32;
                    data[o + 1] = (f64::from(src.data[o + 1]) * eff) as f32;
                    data[o + 2] = (f64::from(src.data[o + 2]) * eff) as f32;
                    data[o + 3] = src.data[o + 3];
                }
                outputs.insert(
                    (id_s, "image"),
                    SocketValue::Image(LinearRgba {
                        width: src.width,
                        height: src.height,
                        data,
                    }),
                );
            }
            "color_balance" => {
                let src = get_img("image")?;
                let mask = get_mask("mask");
                if let Some(m) = mask {
                    ensure_same_size(
                        (src.width, src.height),
                        (m.width, m.height),
                        id_s,
                        "color_balance",
                    )?;
                }
                let lift = param_rgb(node, "lift", [0.0, 0.0, 0.0]);
                let gamma = param_rgb(node, "gamma", [1.0, 1.0, 1.0]);
                let gain = param_rgb(node, "gain", [1.0, 1.0, 1.0]);
                let is_identity =
                    lift == [0.0, 0.0, 0.0] && gamma == [1.0, 1.0, 1.0] && gain == [1.0, 1.0, 1.0];
                let out = if is_identity {
                    src.clone()
                } else {
                    let pixels = (src.width as usize) * (src.height as usize);
                    let mut data = vec![0.0f32; pixels * 4];
                    for i in 0..pixels {
                        let o = i * 4;
                        let px = [
                            src.data[o],
                            src.data[o + 1],
                            src.data[o + 2],
                            src.data[o + 3],
                        ];
                        let (rgb, a) = unpremul(px);
                        let t = f64::from(mask.map_or(1.0, |m| m.data[i].clamp(0.0, 1.0)));
                        for c in 0..3 {
                            let sloped = (rgb[c] * gain[c] + lift[c] * (1.0 - rgb[c])).max(0.0);
                            let graded = if (gamma[c] - 1.0).abs() <= 1e-12 {
                                sloped
                            } else {
                                libm::pow(sloped, 1.0 / gamma[c])
                            };
                            let blended = rgb[c] * (1.0 - t) + graded * t;
                            data[o + c] = (blended * a) as f32;
                        }
                        data[o + 3] = px[3];
                    }
                    LinearRgba {
                        width: src.width,
                        height: src.height,
                        data,
                    }
                };
                outputs.insert((id_s, "image"), SocketValue::Image(out));
            }
            "hue_saturation" => {
                let src = get_img("image")?;
                let mask = get_mask("mask");
                if let Some(m) = mask {
                    ensure_same_size(
                        (src.width, src.height),
                        (m.width, m.height),
                        id_s,
                        "hue_saturation",
                    )?;
                }
                let h_shift = param_f64(node, "hue_degrees", 0.0) / 360.0;
                let s_mul = param_f64(node, "saturation", 1.0);
                let v_mul = param_f64(node, "value", 1.0);
                let is_identity = h_shift == 0.0 && s_mul == 1.0 && v_mul == 1.0;
                let out = if is_identity {
                    src.clone()
                } else {
                    let pixels = (src.width as usize) * (src.height as usize);
                    let mut data = vec![0.0f32; pixels * 4];
                    for i in 0..pixels {
                        let o = i * 4;
                        let px = [
                            src.data[o],
                            src.data[o + 1],
                            src.data[o + 2],
                            src.data[o + 3],
                        ];
                        let (rgb, a) = unpremul(px);
                        let mut hsv = rgb_to_hsv(rgb);
                        hsv[0] = (hsv[0] + h_shift).rem_euclid(1.0);
                        hsv[1] = (hsv[1] * s_mul).clamp(0.0, 1.0);
                        hsv[2] = (hsv[2] * v_mul).max(0.0);
                        let adj = hsv_to_rgb(hsv);
                        let t = f64::from(mask.map_or(1.0, |m| m.data[i].clamp(0.0, 1.0)));
                        for c in 0..3 {
                            data[o + c] = ((rgb[c] * (1.0 - t) + adj[c] * t) * a) as f32;
                        }
                        data[o + 3] = px[3];
                    }
                    LinearRgba {
                        width: src.width,
                        height: src.height,
                        data,
                    }
                };
                outputs.insert((id_s, "image"), SocketValue::Image(out));
            }
            "gaussian_blur" => {
                let src = get_img("image")?;
                let radius = param_f64(node, "radius", 0.0);
                let out = eval_gaussian_blur(src, radius);
                outputs.insert((id_s, "image"), SocketValue::Image(out));
            }
            "transform" => {
                let src = get_img("image")?;
                let out = eval_transform(src, node);
                outputs.insert((id_s, "image"), SocketValue::Image(out));
            }
            "chroma_key" => {
                let src = get_img("image")?;
                let key = param_rgb(node, "key_color", [0.0, 1.0, 0.0]);
                let (low, high) = if node.params.contains_key("tolerance") {
                    let tol = param_f64(node, "tolerance", 0.3);
                    (tol * 0.5, tol)
                } else {
                    (param_f64(node, "low", 0.15), param_f64(node, "high", 0.45))
                };
                let pixels = (src.width as usize) * (src.height as usize);
                let mut img_data = vec![0.0f32; pixels * 4];
                let mut mask_data = vec![0.0f32; pixels];
                for (i, mask_px) in mask_data.iter_mut().enumerate() {
                    let o = i * 4;
                    let px = [
                        src.data[o],
                        src.data[o + 1],
                        src.data[o + 2],
                        src.data[o + 3],
                    ];
                    let (rgb, a) = unpremul(px);
                    let dr = rgb[0] - key[0];
                    let dg = rgb[1] - key[1];
                    let db = rgb[2] - key[2];
                    let dist = libm::sqrt(dr * dr + dg * dg + db * db);
                    let matte = smoothstep(low, high, dist);
                    let new_a = a * matte;
                    img_data[o] = (rgb[0] * new_a) as f32;
                    img_data[o + 1] = (rgb[1] * new_a) as f32;
                    img_data[o + 2] = (rgb[2] * new_a) as f32;
                    img_data[o + 3] = new_a as f32;
                    *mask_px = new_a as f32;
                }
                let (sw, sh) = (src.width, src.height);
                outputs.insert(
                    (id_s, "image"),
                    SocketValue::Image(LinearRgba {
                        width: sw,
                        height: sh,
                        data: img_data,
                    }),
                );
                outputs.insert(
                    (id_s, "mask"),
                    SocketValue::Mask(MaskBuffer {
                        width: sw,
                        height: sh,
                        data: mask_data,
                    }),
                );
            }
            "color_spill" => {
                let src = get_img("image")?;
                let mask = get_mask("mask");
                if let Some(m) = mask {
                    ensure_same_size(
                        (src.width, src.height),
                        (m.width, m.height),
                        id_s,
                        "color_spill",
                    )?;
                }
                let channel = param_str(node, "channel", "green");
                let strength = param_f64(node, "strength", 1.0);
                let pixels = (src.width as usize) * (src.height as usize);
                let mut data = vec![0.0f32; pixels * 4];
                for i in 0..pixels {
                    let o = i * 4;
                    let px = [
                        src.data[o],
                        src.data[o + 1],
                        src.data[o + 2],
                        src.data[o + 3],
                    ];
                    let (mut rgb, a) = unpremul(px);
                    let t = strength * f64::from(mask.map_or(1.0, |m| m.data[i].clamp(0.0, 1.0)));
                    match channel {
                        "blue" => {
                            let limit = (rgb[0] + rgb[1]) * 0.5;
                            if rgb[2] > limit {
                                rgb[2] -= (rgb[2] - limit) * t;
                            }
                        }
                        "red" => {
                            let limit = (rgb[1] + rgb[2]) * 0.5;
                            if rgb[0] > limit {
                                rgb[0] -= (rgb[0] - limit) * t;
                            }
                        }
                        _ => {
                            let limit = (rgb[0] + rgb[2]) * 0.5;
                            if rgb[1] > limit {
                                rgb[1] -= (rgb[1] - limit) * t;
                            }
                        }
                    }
                    data[o] = (rgb[0] * a) as f32;
                    data[o + 1] = (rgb[1] * a) as f32;
                    data[o + 2] = (rgb[2] * a) as f32;
                    data[o + 3] = px[3];
                }
                outputs.insert(
                    (id_s, "image"),
                    SocketValue::Image(LinearRgba {
                        width: src.width,
                        height: src.height,
                        data,
                    }),
                );
            }
            "box_mask" => {
                let w = param_u32(node, "width").unwrap_or(1);
                let h = param_u32(node, "height").unwrap_or(1);
                check_dims(w, h, &format!("/nodes/{id_s}"))?;
                let cx = param_f64(node, "center_x", f64::from(w) * 0.5);
                let cy = param_f64(node, "center_y", f64::from(h) * 0.5);
                let hx = param_f64(node, "size_x", f64::from(w) * 0.5) * 0.5;
                let hy = param_f64(node, "size_y", f64::from(h) * 0.5) * 0.5;
                let feather = param_f64(node, "feather", 0.0);
                let invert = param_bool(node, "invert", false);
                let mut data = vec![0.0f32; (w as usize) * (h as usize)];
                for y in 0..h {
                    let dy = (f64::from(y) + 0.5 - cy).abs() - hy;
                    for x in 0..w {
                        let dx = (f64::from(x) + 0.5 - cx).abs() - hx;
                        let sdf = dx.max(dy);
                        let mut m = if feather <= 0.0 {
                            if sdf <= 0.0 { 1.0 } else { 0.0 }
                        } else {
                            1.0 - smoothstep(-feather, feather, sdf)
                        };
                        if invert {
                            m = 1.0 - m;
                        }
                        data[(y as usize) * (w as usize) + (x as usize)] = m as f32;
                    }
                }
                outputs.insert(
                    (id_s, "mask"),
                    SocketValue::Mask(MaskBuffer {
                        width: w,
                        height: h,
                        data,
                    }),
                );
            }
            "ellipse_mask" => {
                let w = param_u32(node, "width").unwrap_or(1);
                let h = param_u32(node, "height").unwrap_or(1);
                check_dims(w, h, &format!("/nodes/{id_s}"))?;
                let cx = param_f64(node, "center_x", f64::from(w) * 0.5);
                let cy = param_f64(node, "center_y", f64::from(h) * 0.5);
                let rx = param_f64(node, "radius_x", f64::from(w) * 0.25);
                let ry = param_f64(node, "radius_y", f64::from(h) * 0.25);
                let feather = param_f64(node, "feather", 0.0);
                let invert = param_bool(node, "invert", false);
                let norm_f = feather / rx.min(ry).max(1e-6);
                let mut data = vec![0.0f32; (w as usize) * (h as usize)];
                for y in 0..h {
                    let ny = (f64::from(y) + 0.5 - cy) / ry;
                    for x in 0..w {
                        let nx = (f64::from(x) + 0.5 - cx) / rx;
                        let dist = libm::sqrt(nx * nx + ny * ny);
                        let mut m = if norm_f <= 0.0 {
                            if dist <= 1.0 { 1.0 } else { 0.0 }
                        } else {
                            1.0 - smoothstep(1.0 - norm_f, 1.0 + norm_f, dist)
                        };
                        if invert {
                            m = 1.0 - m;
                        }
                        data[(y as usize) * (w as usize) + (x as usize)] = m as f32;
                    }
                }
                outputs.insert(
                    (id_s, "mask"),
                    SocketValue::Mask(MaskBuffer {
                        width: w,
                        height: h,
                        data,
                    }),
                );
            }
            "id_mask" => {
                let src = get_img("image")?;
                let pixels = (src.width as usize) * (src.height as usize);
                let mut data = vec![0.0f32; pixels];
                if let Some(target_id) = node.params.get("object_id").and_then(Value::as_u64) {
                    let target = target_id as f64;
                    let tol = param_f64(node, "tolerance", 0.25);
                    for (i, dst) in data.iter_mut().enumerate() {
                        let v = f64::from(src.data[i * 4]);
                        *dst = if (v - target).abs() <= tol { 1.0 } else { 0.0 };
                    }
                } else {
                    let target = param_rgb(node, "color", [0.0, 0.0, 0.0]);
                    let tol = param_f64(node, "tolerance", 0.01);
                    for (i, dst) in data.iter_mut().enumerate() {
                        let o = i * 4;
                        let px = [
                            src.data[o],
                            src.data[o + 1],
                            src.data[o + 2],
                            src.data[o + 3],
                        ];
                        let (rgb, _) = unpremul(px);
                        let dr = rgb[0] - target[0];
                        let dg = rgb[1] - target[1];
                        let db = rgb[2] - target[2];
                        let dist = libm::sqrt(dr * dr + dg * dg + db * db);
                        *dst = if dist <= tol { 1.0 } else { 0.0 };
                    }
                }
                outputs.insert(
                    (id_s, "mask"),
                    SocketValue::Mask(MaskBuffer {
                        width: src.width,
                        height: src.height,
                        data,
                    }),
                );
            }
            "spline_mask" => {
                let mask_id = param_str(node, "mask", "");
                let doc = masks.get(mask_id).ok_or_else(|| {
                    Error::new(
                        Code::MaskNotFound,
                        format!("/nodes/{id_s}/params/mask"),
                        format!("spline mask {} does not exist", quoted(mask_id)),
                    )
                    .hint("create it with mask.set")
                })?;
                let buf = crate::mask::rasterize_mask(doc, frame)?;
                outputs.insert((id_s, "mask"), SocketValue::Mask(buf));
            }
            "output" => {
                output_node_id = Some(id_s);
            }
            other => {
                return Err(Error::new(
                    Code::CompositeUnknownNode,
                    format!("/nodes/{id_s}/type"),
                    format!("unknown composite node type {}", quoted(other)),
                ));
            }
        }
    }

    let out_id = output_node_id.ok_or_else(|| {
        Error::new(
            Code::CompositeMissingInput,
            "/nodes",
            "composite graph requires an \"output\" node",
        )
    })?;
    let &(src_n, src_s) = incoming.get(&(out_id, "image")).ok_or_else(|| {
        Error::new(
            Code::CompositeMissingInput,
            format!("/nodes/{out_id}"),
            "output node is missing required input \"image\"",
        )
    })?;
    match outputs.remove(&(src_n, src_s)) {
        Some(SocketValue::Image(img)) => Ok(img),
        _ => Err(Error::new(
            Code::CompositeTypeMismatch,
            format!("/nodes/{out_id}"),
            "output node input \"image\" must be an image socket",
        )),
    }
}

fn encode_png_from_linear_premul(img: &LinearRgba) -> Result<Vec<u8>, Error> {
    let pixels = (img.width as usize) * (img.height as usize);
    let mut rgba8 = vec![0u8; pixels * 4];
    for i in 0..pixels {
        let o = i * 4;
        let (rgb, a) = unpremul([
            img.data[o],
            img.data[o + 1],
            img.data[o + 2],
            img.data[o + 3],
        ]);
        rgba8[o] = libm::round(linear_to_srgb(rgb[0]).clamp(0.0, 1.0) * 255.0) as u8;
        rgba8[o + 1] = libm::round(linear_to_srgb(rgb[1]).clamp(0.0, 1.0) * 255.0) as u8;
        rgba8[o + 2] = libm::round(linear_to_srgb(rgb[2]).clamp(0.0, 1.0) * 255.0) as u8;
        rgba8[o + 3] = libm::round(a.clamp(0.0, 1.0) * 255.0) as u8;
    }
    let mut out = Vec::new();
    {
        let mut encoder = Encoder::new(&mut out, img.width, img.height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("PNG header failed: {e}"),
            )
        })?;
        writer.write_image_data(&rgba8).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("PNG write failed: {e}"),
            )
        })?;
    }
    Ok(out)
}

fn encode_exr_from_linear_premul(img: &LinearRgba) -> Result<Vec<u8>, Error> {
    let pixels = (img.width as usize) * (img.height as usize);
    let mut r = Vec::with_capacity(pixels);
    let mut g = Vec::with_capacity(pixels);
    let mut b = Vec::with_capacity(pixels);
    let mut a = Vec::with_capacity(pixels);
    for px in img.data.chunks_exact(4) {
        r.push(px[0]);
        g.push(px[1]);
        b.push(px[2]);
        a.push(px[3]);
    }
    let exr = MultiLayerExr {
        width: img.width,
        height: img.height,
        layers: vec![ExrLayer {
            name: "color".into(),
            channels: vec![
                ExrChannelData {
                    name: "R".into(),
                    data: r,
                },
                ExrChannelData {
                    name: "G".into(),
                    data: g,
                },
                ExrChannelData {
                    name: "B".into(),
                    data: b,
                },
                ExrChannelData {
                    name: "A".into(),
                    data: a,
                },
            ],
        }],
    };
    encode_multilayer_exr(&exr)
}

fn write_atomic(path: &Path, bytes: &[u8], frame: u64) -> Result<(), Error> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".formora-comp-{}-{frame}.tmp", std::process::id()));
    let mut file = File::create(&tmp).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot create temp frame {}: {e}", tmp.display()),
        )
    })?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("cannot write temp frame {}: {e}", tmp.display()),
            )
        })?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot rename frame to {}: {e}", path.display()),
        )
    })
}

/// Renders an inclusive frame range `[start, end]` deterministically using `threads` workers.
pub fn render_graph_frames(
    graph_id: &str,
    graph: &CompositeGraphDoc,
    start: u64,
    end: u64,
    output_dir: &Path,
    format: OutputFormat,
    threads: usize,
) -> Result<RenderFramesResult, Error> {
    let empty = BTreeMap::new();
    render_graph_frames_with_masks(
        graph_id, graph, &empty, start, end, output_dir, format, threads,
    )
}

/// Renders an inclusive frame range `[start, end]` with access to `scene.masks`.
#[allow(clippy::too_many_arguments)]
pub fn render_graph_frames_with_masks(
    graph_id: &str,
    graph: &CompositeGraphDoc,
    masks: &BTreeMap<String, SplineMaskDoc>,
    start: u64,
    end: u64,
    output_dir: &Path,
    format: OutputFormat,
    threads: usize,
) -> Result<RenderFramesResult, Error> {
    if end < start {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            "/end",
            format!("end frame {end} must be >= start frame {start}"),
        ));
    }
    if threads == 0 || threads > MAX_RENDER_THREADS {
        return Err(Error::new(
            Code::CompositeInvalidParameter,
            "/threads",
            format!("threads must be in 1..={MAX_RENDER_THREADS}, got {threads}"),
        ));
    }
    let frame_count = end
        .checked_sub(start)
        .and_then(|d| d.checked_add(1))
        .ok_or_else(|| Error::new(Code::LimitExceeded, "/end", "frame range overflows u64"))?;
    if frame_count > MAX_COMPOSITE_FRAMES {
        return Err(Error::new(
            Code::LimitExceeded,
            "/end",
            format!(
                "frame range {start}..={end} ({frame_count} frames) exceeds maximum {MAX_COMPOSITE_FRAMES}"
            ),
        ));
    }

    let order = validate_graph(graph)?;
    fs::create_dir_all(output_dir).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!(
                "cannot create output directory {}: {e}",
                output_dir.display()
            ),
        )
    })?;

    let total_frames = frame_count as usize;
    let worker_count = threads.min(total_frames);
    let next_idx = AtomicUsize::new(0);
    let first_err: Mutex<Option<Error>> = Mutex::new(None);
    let dims: Mutex<Option<(u32, u32)>> = Mutex::new(None);

    let run_worker = || loop {
        if first_err.lock().map(|g| g.is_some()).unwrap_or(true) {
            return;
        }
        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
        if idx >= total_frames {
            return;
        }
        let frame = start + idx as u64;
        let res = (|| -> Result<(u32, u32), Error> {
            let img = evaluate_frame_with_masks(graph, &order, frame, masks)?;
            let bytes = match format {
                OutputFormat::Png => encode_png_from_linear_premul(&img)?,
                OutputFormat::Exr => encode_exr_from_linear_premul(&img)?,
            };
            let out_path = output_dir.join(format!("{frame:06}.{}", format.extension()));
            write_atomic(&out_path, &bytes, frame)?;
            Ok((img.width, img.height))
        })();
        match res {
            Ok(d) => {
                if let Ok(mut guard) = dims.lock() {
                    if guard.is_none() {
                        *guard = Some(d);
                    }
                }
            }
            Err(e) => {
                if let Ok(mut guard) = first_err.lock() {
                    if guard.is_none() {
                        *guard = Some(e);
                    }
                }
                return;
            }
        }
    };

    if worker_count == 1 {
        run_worker();
    } else {
        std::thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(run_worker);
            }
        });
    }

    if let Ok(mut guard) = first_err.lock() {
        if let Some(err) = guard.take() {
            return Err(err);
        }
    }
    let (width, height) = dims.lock().ok().and_then(|g| *g).unwrap_or((0, 0));

    Ok(RenderFramesResult {
        graph: graph_id.to_owned(),
        output: output_dir.to_path_buf(),
        format: format.extension().to_owned(),
        start,
        end,
        frames: frame_count,
        threads: worker_count,
        width,
        height,
    })
}

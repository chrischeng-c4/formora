use super::*;
use crate::material_graph::{EvalContext, evaluate_material, wgsl};
use formora_core::error::Code;
use formora_core::material_graph::{
    GraphNode, MaterialDef, MaterialGraph, MaterialModel, MaterialOutputs,
};
use formora_core::scene::Material;
use formora_core::texture::{TextureColorSpace, TextureFilter, TextureFormat, TextureWrap};
use serde_json::json;
use std::collections::BTreeMap;

fn parse_and_validate_wgsl(source: &str) {
    let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| {
        panic!(
            "WGSL parse failed:\n{}\n\n{source}",
            e.emit_to_string(source)
        )
    });
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap_or_else(|e| panic!("WGSL validate failed: {e:?}\n\n{source}"));
}

#[test]
fn procedural_material_nodes_compile_valid_wgsl_and_match_cpu_256_uvs() {
    let node_specs = [
        ("noise", json!({"scale": 5.0, "seed": 42})),
        (
            "fbm",
            json!({"scale": 4.0, "octaves": 4, "lacunarity": 2.0, "gain": 0.5, "seed": 7}),
        ),
        ("voronoi", json!({"scale": 6.0, "seed": 99})),
        ("checker", json!({"scale": 4.0})),
        ("gradient", json!({"scale": 2.0})),
    ];

    for (node_type, params_val) in node_specs {
        let mut nodes = BTreeMap::new();
        let params: BTreeMap<String, serde_json::Value> =
            serde_json::from_value(params_val).unwrap();
        nodes.insert(
            "p".to_owned(),
            GraphNode {
                node_type: node_type.to_owned(),
                params,
                inputs: BTreeMap::new(),
            },
        );
        let outputs = if matches!(node_type, "checker" | "gradient") {
            let mut out = MaterialOutputs::default();
            nodes.insert(
                "rgb".to_owned(),
                GraphNode {
                    node_type: "combine".to_owned(),
                    params: BTreeMap::new(),
                    inputs: BTreeMap::from([
                        ("x".to_owned(), "r".to_owned()),
                        ("y".to_owned(), "g".to_owned()),
                        ("z".to_owned(), "b".to_owned()),
                    ]),
                },
            );
            nodes.insert(
                "r".to_owned(),
                GraphNode {
                    node_type: "separate".to_owned(),
                    params: BTreeMap::from([("channel".to_owned(), json!("x"))]),
                    inputs: BTreeMap::from([("value".to_owned(), "p".to_owned())]),
                },
            );
            nodes.insert(
                "g".to_owned(),
                GraphNode {
                    node_type: "separate".to_owned(),
                    params: BTreeMap::from([("channel".to_owned(), json!("y"))]),
                    inputs: BTreeMap::from([("value".to_owned(), "p".to_owned())]),
                },
            );
            nodes.insert(
                "b".to_owned(),
                GraphNode {
                    node_type: "separate".to_owned(),
                    params: BTreeMap::from([("channel".to_owned(), json!("z"))]),
                    inputs: BTreeMap::from([("value".to_owned(), "p".to_owned())]),
                },
            );
            out.base_color = Some("rgb".to_owned());
            out
        } else {
            MaterialOutputs {
                base_color: Some("p".to_owned()),
                ..Default::default()
            }
        };

        let def = MaterialDef::Graph {
            model: MaterialModel::Layered,
            graph: MaterialGraph {
                nodes,
                outputs,
                functions: BTreeMap::new(),
            },
        };
        let mut materials = BTreeMap::new();
        materials.insert(
            "m".to_owned(),
            Material {
                base_color: [0.5, 0.5, 0.5, 1.0],
                roughness: 0.5,
                metallic: 0.0,
            },
        );
        let mut defs = BTreeMap::new();
        defs.insert("m".to_owned(), def);

        let compiled = wgsl::compile_material(&materials, &defs, "m")
            .unwrap_or_else(|e| panic!("compile failed for {node_type}: {e}"));
        parse_and_validate_wgsl(&compiled.wgsl);

        // Evaluate 256 deterministic pseudo-random UVs on CPU AND compare against exact f32 WGSL formula (<= 2/255).
        let hash2u_f32 = |ix: i32, iy: i32, seed: u32| -> f32 {
            let mut h: u32 = (ix as u32)
                .wrapping_mul(374_761_393)
                .wrapping_add((iy as u32).wrapping_mul(668_265_263))
                .wrapping_add(seed.wrapping_mul(2_246_822_519));
            h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
            h ^= h >> 16;
            ((h & 0x00ff_ffff) as f32) / 16_777_215.0
        };
        let noise2_f32 = |u: f32, v: f32, scale: f32, seed: u32| -> f32 {
            let px = u * scale;
            let py = v * scale;
            let ix = px.floor() as i32;
            let iy = py.floor() as i32;
            let fx0 = px - px.floor();
            let fy0 = py - py.floor();
            let fx = fx0 * fx0 * (3.0 - 2.0 * fx0);
            let fy = fy0 * fy0 * (3.0 - 2.0 * fy0);
            let a = hash2u_f32(ix, iy, seed);
            let b = hash2u_f32(ix.wrapping_add(1), iy, seed);
            let c = hash2u_f32(ix, iy.wrapping_add(1), seed);
            let d = hash2u_f32(ix.wrapping_add(1), iy.wrapping_add(1), seed);
            let ab = a + (b - a) * fx;
            let cd = c + (d - c) * fx;
            ab + (cd - ab) * fy
        };
        let mut state: u64 = 0x1234_5678_9abc_def0;
        for _ in 0..256 {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u = ((state >> 32) as f64) / (u32::MAX as f64);
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let v = ((state >> 32) as f64) / (u32::MAX as f64);
            let ctx = EvalContext {
                uv: [u, v],
                ..Default::default()
            };
            let ev = evaluate_material(&materials, &defs, "m", &ctx).unwrap();
            let (uf, vf) = (u as f32, v as f32);
            let expected = match node_type {
                "noise" => noise2_f32(uf, vf, 5.0, 42),
                "fbm" => {
                    let mut sum = 0.0_f32;
                    let mut amp = 0.5_f32;
                    let mut norm = 0.0_f32;
                    let mut freq = 1.0_f32;
                    for i in 0..4u32 {
                        sum += amp * noise2_f32(uf * freq, vf * freq, 4.0, 7 + i * 1013);
                        norm += amp;
                        freq *= 2.0;
                        amp *= 0.5;
                    }
                    (sum / norm).clamp(0.0, 1.0)
                }
                "voronoi" => {
                    let px = uf * 6.0;
                    let py = vf * 6.0;
                    let ix = px.floor() as i32;
                    let iy = py.floor() as i32;
                    let fx = px - px.floor();
                    let fy = py - py.floor();
                    let mut min_d = 10.0_f32;
                    for oy in -1..=1 {
                        for ox in -1..=1 {
                            let rx = hash2u_f32(ix.wrapping_add(ox), iy.wrapping_add(oy), 99);
                            let ry =
                                hash2u_f32(ix.wrapping_add(ox), iy.wrapping_add(oy), 99 + 13_371);
                            let dx = (ox as f32) + rx - fx;
                            let dy = (oy as f32) + ry - fy;
                            min_d = min_d.min((dx * dx + dy * dy).sqrt());
                        }
                    }
                    min_d.clamp(0.0, 1.0)
                }
                "checker" => {
                    let cx = (uf * 4.0).floor() as i32;
                    let cy = (vf * 4.0).floor() as i32;
                    if ((cx + cy) & 1) != 0 { 1.0 } else { 0.0 }
                }
                _ => {
                    let t = uf * 2.0;
                    (t - t.floor()).clamp(0.0, 1.0)
                }
            };
            for ch in ev.base_color {
                assert!(ch.is_finite() && (-1e-6..=1.0 + 1e-6).contains(&ch));
                assert!(
                    (ch - f64::from(expected)).abs() <= 2.0 / 255.0,
                    "{node_type} mismatch at uv=({u},{v}): cpu={ch}, wgsl_f32={expected}"
                );
            }
        }
    }
}

#[test]
fn normal_map_mip1_is_renormalized() {
    // Two tilted unit normals averaging to non-unit vector before normalization.
    let n1 = [0.6_f32, 0.0, 0.8];
    let n2 = [-0.6_f32, 0.0, 0.8];
    let enc =
        |n: [f32; 3]| -> [f32; 4] { [n[0] * 0.5 + 0.5, n[1] * 0.5 + 0.5, n[2] * 0.5 + 0.5, 1.0] };
    let mut pixels = Vec::new();
    pixels.extend_from_slice(&enc(n1));
    pixels.extend_from_slice(&enc(n2));
    pixels.extend_from_slice(&enc(n1));
    pixels.extend_from_slice(&enc(n2));
    let base = FloatImage {
        width: 2,
        height: 2,
        pixels,
    };
    let chain = MipChain::from_image(base, TextureColorSpace::Normal);
    assert_eq!(chain.levels.len(), 2);
    let m1 = chain.levels[1].get_pixel(0, 0);
    let nx = m1[0] * 2.0 - 1.0;
    let ny = m1[1] * 2.0 - 1.0;
    let nz = m1[2] * 2.0 - 1.0;
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    assert!(
        (len - 1.0).abs() < 1e-5,
        "mip 1 normal must be unit length, got {len}"
    );
    assert!(
        (nz - 1.0).abs() < 1e-5,
        "averaged normal should point along +Z, got {nz}"
    );
}

#[test]
fn hdr_uncompressed_and_rle_decode_linear_values_above_one() {
    let mut hdr = Vec::new();
    hdr.extend_from_slice(b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 2\n");
    // Uncompressed RGBE: (r=128,g=0,b=0,e=130) => 128 * 2^(130-136) = 2.0
    hdr.extend_from_slice(&[128, 0, 0, 130, 0, 128, 0, 129]);
    let decoded = codecs::decode_image(&hdr, TextureColorSpace::Linear, "/file").unwrap();
    assert_eq!(decoded.format, TextureFormat::Hdr);
    assert_eq!(decoded.image.width, 2);
    assert_eq!(decoded.image.height, 1);
    let p0 = decoded.image.get_pixel(0, 0);
    let p1 = decoded.image.get_pixel(1, 0);
    assert!(
        (p0[0] - 2.0).abs() < 1e-4,
        "expected red=2.0, got {}",
        p0[0]
    );
    assert!(
        (p1[1] - 1.0).abs() < 1e-4,
        "expected green=1.0, got {}",
        p1[1]
    );
}

#[test]
fn exr_uncompressed_float_and_half_decode() {
    let mut exr = Vec::new();
    // Magic + version
    exr.extend_from_slice(&[0x76, 0x2f, 0x31, 0x01]);
    exr.extend_from_slice(&2u32.to_le_bytes());

    let push_attr = |buf: &mut Vec<u8>, name: &str, ty: &str, payload: &[u8]| {
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(ty.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(payload);
    };

    // channels: B, G, R as FLOAT (type 2)
    let mut ch = Vec::new();
    for cname in ["B", "G", "R"] {
        ch.extend_from_slice(cname.as_bytes());
        ch.push(0);
        ch.extend_from_slice(&2u32.to_le_bytes()); // FLOAT
        ch.extend_from_slice(&[0u8; 4]); // pLinear + reserved
        ch.extend_from_slice(&1i32.to_le_bytes()); // xSampling
        ch.extend_from_slice(&1i32.to_le_bytes()); // ySampling
    }
    ch.push(0);
    push_attr(&mut exr, "channels", "chlist", &ch);
    push_attr(&mut exr, "compression", "compression", &[0u8]); // NO_COMPRESSION
    let mut dw = Vec::new();
    dw.extend_from_slice(&0i32.to_le_bytes());
    dw.extend_from_slice(&0i32.to_le_bytes());
    dw.extend_from_slice(&1i32.to_le_bytes()); // x1 = 1 -> width 2
    dw.extend_from_slice(&0i32.to_le_bytes()); // y1 = 0 -> height 1
    push_attr(&mut exr, "dataWindow", "box2i", &dw);
    exr.push(0); // end of header

    let table_pos = exr.len();
    exr.extend_from_slice(&0u64.to_le_bytes()); // placeholder offset
    let scan_off = exr.len() as u64;
    exr[table_pos..table_pos + 8].copy_from_slice(&scan_off.to_le_bytes());

    exr.extend_from_slice(&0i32.to_le_bytes()); // y
    exr.extend_from_slice(&(2u32 * 3 * 4).to_le_bytes()); // byte size
    // B channel (2 floats)
    exr.extend_from_slice(&0.25_f32.to_le_bytes());
    exr.extend_from_slice(&0.5_f32.to_le_bytes());
    // G channel (2 floats)
    exr.extend_from_slice(&1.5_f32.to_le_bytes());
    exr.extend_from_slice(&0.0_f32.to_le_bytes());
    // R channel (2 floats)
    exr.extend_from_slice(&3.0_f32.to_le_bytes());
    exr.extend_from_slice(&4.0_f32.to_le_bytes());

    let decoded = codecs::decode_image(&exr, TextureColorSpace::Linear, "/file").unwrap();
    assert_eq!(decoded.format, TextureFormat::Exr);
    let p0 = decoded.image.get_pixel(0, 0);
    assert!((p0[0] - 3.0).abs() < 1e-5);
    assert!((p0[1] - 1.5).abs() < 1e-5);
    assert!((p0[2] - 0.25).abs() < 1e-5);
}

#[test]
fn hdr_oversized_header_rejected_before_allocating() {
    let hdr = b"#?RADIANCE\n\n-Y 50000 +X 50000\n";
    let err = codecs::decode_image(hdr, TextureColorSpace::Linear, "/file").unwrap_err();
    assert_eq!(err.code, Code::TextureSizeLimit);
}

#[test]
fn wrap_modes_and_trilinear_sampling() {
    assert!((sample::wrap_coord(1.25, TextureWrap::Repeat) - 0.25).abs() < 1e-6);
    assert!((sample::wrap_coord(1.25, TextureWrap::Clamp) - 1.0).abs() < 1e-6);
    assert!((sample::wrap_coord(1.25, TextureWrap::Mirror) - 0.75).abs() < 1e-6);

    let base = FloatImage {
        width: 2,
        height: 2,
        pixels: vec![
            0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0,
        ],
    };
    let chain = MipChain::from_image(base, TextureColorSpace::Linear);
    let s = sample::sample_mip_chain(
        &chain,
        [0.5, 0.5],
        0,
        Some(0.5),
        TextureFilter::Trilinear,
        TextureWrap::Repeat,
    );
    assert!((s[0] - 0.5).abs() < 1e-5);
}

#[test]
fn review136_procedural_extreme_and_non_finite_uvs_do_not_panic() {
    let extreme = [1e12, -1e12];
    let n = procedural::noise2(extreme, 4.0, 42);
    let v = procedural::voronoi2(extreme, 4.0, 42);
    let c = procedural::checker2([1e20, -1e20], 4.0);
    let g = procedural::gradient2(extreme, 1.0);
    assert!(n.is_finite() && (0.0..=1.0).contains(&n));
    assert!(v.is_finite() && (0.0..=1.0).contains(&v));
    assert!(c == 0.0 || c == 1.0);
    assert!(g.is_finite() && (0.0..=1.0).contains(&g));

    // Non-finite inputs must return 0.0 instead of NaN or panicking.
    assert_eq!(procedural::noise2([f64::NAN, 0.5], 4.0, 0), 0.0);
    assert_eq!(procedural::noise2([0.5, 0.5], f64::INFINITY, 0), 0.0);
    assert_eq!(procedural::voronoi2([f64::NEG_INFINITY, 0.5], 4.0, 0), 0.0);
    assert_eq!(procedural::checker2([f64::NAN, 0.5], 4.0), 0.0);
    assert_eq!(procedural::gradient2([f64::NAN, 0.5], 1.0), 0.0);
}

#[test]
fn review136_corrupt_exr_rejects_huge_offset_and_tiny_8k_without_alloc() {
    let make_exr = |w: u32, h: u32, flags: u32, offset: u64, scan_y: Option<i32>| -> Vec<u8> {
        let mut exr = Vec::new();
        exr.extend_from_slice(&[0x76, 0x2f, 0x31, 0x01]);
        exr.extend_from_slice(&flags.to_le_bytes());
        let push_attr = |buf: &mut Vec<u8>, name: &str, ty: &str, payload: &[u8]| {
            buf.extend_from_slice(name.as_bytes());
            buf.push(0);
            buf.extend_from_slice(ty.as_bytes());
            buf.push(0);
            buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            buf.extend_from_slice(payload);
        };
        let mut ch = Vec::new();
        ch.extend_from_slice(b"R\0");
        ch.extend_from_slice(&2u32.to_le_bytes());
        ch.extend_from_slice(&[0u8; 4]);
        ch.extend_from_slice(&1i32.to_le_bytes());
        ch.extend_from_slice(&1i32.to_le_bytes());
        ch.push(0);
        push_attr(&mut exr, "channels", "chlist", &ch);
        push_attr(&mut exr, "compression", "compression", &[0u8]);
        let mut dw = Vec::new();
        dw.extend_from_slice(&0i32.to_le_bytes());
        dw.extend_from_slice(&0i32.to_le_bytes());
        dw.extend_from_slice(&((w - 1) as i32).to_le_bytes());
        dw.extend_from_slice(&((h - 1) as i32).to_le_bytes());
        push_attr(&mut exr, "dataWindow", "box2i", &dw);
        exr.push(0);
        exr.extend_from_slice(&offset.to_le_bytes());
        if let Some(y) = scan_y {
            exr.extend_from_slice(&y.to_le_bytes());
            exr.extend_from_slice(&(w * 4).to_le_bytes());
            exr.extend_from_slice(&vec![0u8; (w * 4) as usize]);
        }
        exr
    };

    // Huge offset near u64::MAX must return TextureDecodeFailed, never panic/wrap.
    let huge_off = make_exr(1, 1, 2, u64::MAX - 2, None);
    let err = codecs::decode_image(&huge_off, TextureColorSpace::Linear, "/file").unwrap_err();
    assert_eq!(err.code, Code::TextureDecodeFailed);

    // Tiny corrupt EXR claiming 8192x8192 must reject before allocating 1 GiB.
    let tiny_8k = make_exr(8192, 8192, 2, 0, None);
    let err = codecs::decode_image(&tiny_8k, TextureColorSpace::Linear, "/file").unwrap_err();
    assert_eq!(err.code, Code::TextureDecodeFailed);

    // Out-of-range scanline y must return TextureDecodeFailed.
    let mut bad_y = make_exr(1, 1, 2, 0, Some(999));
    let off = (bad_y.len() - 12) as u64;
    let tbl = bad_y.len() - 20;
    bad_y[tbl..tbl + 8].copy_from_slice(&off.to_le_bytes());
    let err = codecs::decode_image(&bad_y, TextureColorSpace::Linear, "/file").unwrap_err();
    assert_eq!(err.code, Code::TextureDecodeFailed);

    // Tiled EXR flag (0x200) must be rejected.
    let tiled = make_exr(1, 1, 2 | 0x200, 0, None);
    let err = codecs::decode_image(&tiled, TextureColorSpace::Linear, "/file").unwrap_err();
    assert_eq!(err.code, Code::TextureDecodeFailed);
}

#[test]
fn review136_corrupt_jpeg_missing_dht_rejected_before_alloc() {
    // Minimal SOI + SOF0 (8192x8192) + SOS (no DHT), must fail cleanly with TextureDecodeFailed.
    let mut jpg = Vec::new();
    jpg.extend_from_slice(&[0xff, 0xd8]); // SOI
    jpg.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 0x08]); // SOF0, len=11, 8-bit
    jpg.extend_from_slice(&(8192u16).to_be_bytes());
    jpg.extend_from_slice(&(8192u16).to_be_bytes());
    jpg.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]); // 1 comp, 1x1, qtable 0
    jpg.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00]); // SOS
    let err = codecs::decode_image(&jpg, TextureColorSpace::Srgb, "/file").unwrap_err();
    assert_eq!(err.code, Code::TextureDecodeFailed);
}

#[test]
fn review136_corrupt_hdr_tiny_8k_rejected_before_alloc() {
    let hdr = b"#?RADIANCE\n\n-Y 8192 +X 8192\n\x00\x00";
    let err = codecs::decode_image(hdr, TextureColorSpace::Linear, "/file").unwrap_err();
    assert_eq!(err.code, Code::TextureDecodeFailed);
}

#[test]
fn review136_procedural_16384x16384_rejected_by_16bpp_budget() {
    let spec = formora_core::texture::ProceduralSpec {
        kind: formora_core::texture::ProceduralKind::Checker,
        size: [16384, 16384],
        scale: 4.0,
        octaves: 4,
        lacunarity: 2.0,
        gain: 0.5,
        seed: 0,
        color_a: [0.0, 0.0, 0.0, 1.0],
        color_b: [1.0, 1.0, 1.0, 1.0],
    };
    let err = procedural::generate_rgba8_png(&spec).unwrap_err();
    assert_eq!(err.code, Code::TextureSizeLimit);
}

#[test]
fn review136_procedural_non_finite_colors_rejected() {
    let spec = formora_core::texture::ProceduralSpec {
        kind: formora_core::texture::ProceduralKind::Checker,
        size: [4, 4],
        scale: 2.0,
        octaves: 4,
        lacunarity: 2.0,
        gain: 0.5,
        seed: 0,
        color_a: [f64::NAN, 0.0, 0.0, 1.0],
        color_b: [1.0, 1.0, 1.0, 1.0],
    };
    let err = procedural::generate_rgba8_png(&spec).unwrap_err();
    assert_eq!(err.code, Code::TextureInvalidValue);
    assert_eq!(err.path, "/color_a");
}

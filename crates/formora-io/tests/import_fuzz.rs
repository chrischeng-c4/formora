//! Deterministic fuzzing and adversarial header tests for all `formora-io` import parsers (#207).
use formora_core::call::Options;
use formora_core::error::Code;
use formora_core::operation::Registry;
use formora_core::project;
use formora_core::scene::Scene;
use formora_io::{FormatArg, UpAxisArg, import_into_scene, inspect_file, usd};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn seed_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fuzz")
}

fn read_seed(name: &str) -> Vec<u8> {
    let p = seed_dir().join(name);
    let data = fs::read(&p).unwrap_or_else(|e| panic!("failed to read seed {}: {e}", p.display()));
    assert!(
        data.len() < 4096,
        "seed {name} exceeds 4 KiB ({} bytes)",
        data.len()
    );
    data
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("formora-io-fuzz-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    fn mutate(&mut self, seed: &[u8], corpus: &[Vec<u8>]) -> Vec<u8> {
        let mut buf = seed.to_vec();
        let rounds = 1 + self.next_usize(3);
        for _ in 0..rounds {
            match self.next_usize(6) {
                // Bit flip
                0 if !buf.is_empty() => {
                    let i = self.next_usize(buf.len());
                    let b = self.next_usize(8);
                    buf[i] ^= 1u8 << b;
                }
                // Byte overwrite with interesting values
                1 if !buf.is_empty() => {
                    const INTERESTING: [u8; 8] = [0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF, b'\n', b'"'];
                    let i = self.next_usize(buf.len());
                    buf[i] = if self.next_usize(2) == 0 {
                        INTERESTING[self.next_usize(INTERESTING.len())]
                    } else {
                        self.next_u64() as u8
                    };
                }
                // Truncation
                2 => {
                    let new_len = self.next_usize(buf.len().saturating_add(1));
                    buf.truncate(new_len);
                }
                // Extension / splice (capped at 16 KiB)
                3 => {
                    if !corpus.is_empty() && self.next_usize(2) == 0 {
                        let donor = &corpus[self.next_usize(corpus.len())];
                        if !donor.is_empty() {
                            let start = self.next_usize(donor.len());
                            let len = (1 + self.next_usize(donor.len() - start)).min(256);
                            if buf.len() + len <= 16 * 1024 {
                                buf.extend_from_slice(&donor[start..start + len]);
                            }
                        }
                    } else {
                        let extra = 1 + self.next_usize(32);
                        for _ in 0..extra {
                            if buf.len() < 16 * 1024 {
                                buf.push(self.next_u64() as u8);
                            }
                        }
                    }
                }
                // Boundary integer injection (u32 / u64 / i32 / i64)
                4 if buf.len() >= 4 => {
                    const INTS32: [u32; 6] =
                        [0, 1, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFE, 0xFFFF_FFFF];
                    const INTS64: [u64; 6] = [
                        0,
                        u64::MAX,
                        i64::MIN as u64,
                        i64::MAX as u64,
                        u32::MAX as u64,
                        1u64 << 40,
                    ];
                    if buf.len() >= 8 && self.next_usize(2) == 0 {
                        let off = self.next_usize(buf.len() - 7);
                        let v = INTS64[self.next_usize(INTS64.len())].to_le_bytes();
                        buf[off..off + 8].copy_from_slice(&v);
                    } else {
                        let off = self.next_usize(buf.len() - 3);
                        let v = INTS32[self.next_usize(INTS32.len())].to_le_bytes();
                        buf[off..off + 4].copy_from_slice(&v);
                    }
                }
                // Non-finite float injection
                5 if buf.len() >= 4 => {
                    const FLOATS32: [f32; 4] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0];
                    const FLOATS64: [f64; 4] = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0];
                    if buf.len() >= 8 && self.next_usize(2) == 0 {
                        let off = self.next_usize(buf.len() - 7);
                        let v = FLOATS64[self.next_usize(FLOATS64.len())].to_le_bytes();
                        buf[off..off + 8].copy_from_slice(&v);
                    } else {
                        let off = self.next_usize(buf.len() - 3);
                        let v = FLOATS32[self.next_usize(FLOATS32.len())].to_le_bytes();
                        buf[off..off + 4].copy_from_slice(&v);
                    }
                }
                _ => {}
            }
        }
        buf
    }
}

fn make_io_registry() -> Registry {
    let mut reg = Registry::new();
    formora_core::operations::register(&mut reg).unwrap();
    formora_io::fbx::register(&mut reg).unwrap();
    formora_io::alembic::register(&mut reg).unwrap();
    reg
}

fn make_temp_project(dir: &TempDir, name: &str) -> PathBuf {
    let reg = make_io_registry();
    let p = dir.0.join(name);
    let _ = project::call(
        &reg,
        "project.init",
        json!({}),
        Some(&p),
        Options::default(),
    )
    .unwrap();
    p
}

#[test]
fn seed_corpus_covers_every_format_and_stays_compact() {
    let seeds = [
        "cube.gltf",
        "triangle.glb",
        "triangle.obj",
        "simple.mtl",
        "triangle_ascii.stl",
        "triangle_bin.stl",
        "triangle_ascii.ply",
        "triangle_bin.ply",
        "model_package.json",
        "cube.usda",
        "cube.usdz",
        "mini_74.fbx",
        "mini_75.fbx",
        "mini.abc",
        "pixel.png",
        "mini_plugin.wasm",
    ];
    for name in seeds {
        let bytes = read_seed(name);
        assert!(!bytes.is_empty(), "seed {name} is empty");
    }

    // Verify valid interchange seeds inspect cleanly.
    for (name, fmt) in [
        ("cube.gltf", FormatArg::Gltf),
        ("triangle.glb", FormatArg::Glb),
        ("triangle.obj", FormatArg::Obj),
        ("triangle_ascii.stl", FormatArg::Stl),
        ("triangle_bin.stl", FormatArg::Stl),
        ("triangle_ascii.ply", FormatArg::Ply),
        ("triangle_bin.ply", FormatArg::Ply),
    ] {
        let p = seed_dir().join(name);
        let res = inspect_file(&p, fmt, UpAxisArg::Auto, 1.0);
        assert!(res.is_ok(), "seed {name} failed inspect: {res:?}");
    }

    // Verify USD seeds inspect cleanly.
    for name in ["cube.usda", "cube.usdz"] {
        let p = seed_dir().join(name);
        let res = usd::inspect_file(&p);
        assert!(res.is_ok(), "seed {name} failed USD inspect: {res:?}");
    }

    // Verify FBX 7.4 and 7.5 seeds import cleanly via operation registry (dry run).
    let dir = TempDir::new("seed-check");
    let proj = make_temp_project(&dir, "p.formora");
    let reg = make_io_registry();
    for name in ["mini_74.fbx", "mini_75.fbx"] {
        let p = seed_dir().join(name);
        let res = project::call(
            &reg,
            "fbx.import",
            json!({"file": p.to_str().unwrap()}),
            Some(&proj),
            Options {
                dry_run: true,
                ..Options::default()
            },
        );
        assert!(res.is_ok(), "seed {name} failed FBX import: {res:?}");
    }
    let real_abc =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/alembic/blender_cube.abc");
    let res = project::call(
        &reg,
        "alembic.import",
        json!({"file": real_abc.to_str().unwrap()}),
        Some(&proj),
        Options {
            dry_run: true,
            ..Options::default()
        },
    );
    assert!(res.is_ok(), "real alembic fixture failed import: {res:?}");
}

#[test]
fn fuzz_interchange_gltf_glb_obj_stl_ply() {
    let start = Instant::now();
    let dir = TempDir::new("interchange");
    let _mtl = dir.write("simple.mtl", &read_seed("simple.mtl"));

    let targets: Vec<(&str, &str, FormatArg, Vec<u8>)> = vec![
        ("gltf", "in.gltf", FormatArg::Gltf, read_seed("cube.gltf")),
        ("glb", "in.glb", FormatArg::Glb, read_seed("triangle.glb")),
        ("obj", "in.obj", FormatArg::Obj, read_seed("triangle.obj")),
        (
            "stl_ascii",
            "in_a.stl",
            FormatArg::Stl,
            read_seed("triangle_ascii.stl"),
        ),
        (
            "stl_bin",
            "in_b.stl",
            FormatArg::Stl,
            read_seed("triangle_bin.stl"),
        ),
        (
            "ply_ascii",
            "in_a.ply",
            FormatArg::Ply,
            read_seed("triangle_ascii.ply"),
        ),
        (
            "ply_bin",
            "in_b.ply",
            FormatArg::Ply,
            read_seed("triangle_bin.ply"),
        ),
    ];
    let corpus: Vec<Vec<u8>> = targets.iter().map(|t| t.3.clone()).collect();
    let mut rng = SplitMix64(0x00C0_FFEE_0207_0001);

    for (label, fname, fmt, seed) in &targets {
        for iter in 0..600usize {
            let data = if iter == 0 {
                Vec::new()
            } else {
                rng.mutate(seed, &corpus)
            };
            let path = dir.write(fname, &data);
            let _ = inspect_file(&path, *fmt, UpAxisArg::Auto, 1.0);
            let mut scene = Scene::default();
            let _ = import_into_scene(&mut scene, &path, *fmt, UpAxisArg::Auto, 1.0, Some("fz"));
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "interchange fuzz timeout on {label} iter {iter}"
            );
        }
    }
}

#[test]
fn fuzz_usd_fbx_alembic() {
    let start = Instant::now();
    let dir = TempDir::new("usd-fbx-abc");
    let reg = make_io_registry();
    let proj = make_temp_project(&dir, "proj.formora");

    let usda = read_seed("cube.usda");
    let usdz = read_seed("cube.usdz");
    let fbx74 = read_seed("mini_74.fbx");
    let fbx75 = read_seed("mini_75.fbx");
    let abc_mini = read_seed("mini.abc");
    let abc_real = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/alembic/blender_cube.abc"),
    )
    .unwrap();
    let corpus = vec![
        usda.clone(),
        usdz.clone(),
        fbx74.clone(),
        fbx75.clone(),
        abc_mini.clone(),
        abc_real.clone(),
    ];
    let mut rng = SplitMix64(0x00FA_CE00_0207_0002);

    // USDA & USDZ mutations
    for iter in 0..600usize {
        let m_usda = if iter == 0 {
            Vec::new()
        } else {
            rng.mutate(&usda, &corpus)
        };
        let _ = usd::usda::parse_usda_bytes(&m_usda, "/file");
        let p_usda = dir.write("m.usda", &m_usda);
        let _ = usd::inspect_file(&p_usda);
        let mut s = Scene::default();
        let _ = usd::import_into_scene(&mut s, &p_usda, false);

        let m_usdz = if iter == 0 {
            Vec::new()
        } else {
            rng.mutate(&usdz, &corpus)
        };
        let _ = usd::usdz::read_usdz(&m_usdz, "/file");
        let p_usdz = dir.write("m.usdz", &m_usdz);
        let _ = usd::inspect_file(&p_usdz);
        let mut s2 = Scene::default();
        let _ = usd::import_into_scene(&mut s2, &p_usdz, false);
    }

    // FBX 7.4 & 7.5 mutations
    for (seed, fname) in [(&fbx74, "m74.fbx"), (&fbx75, "m75.fbx")] {
        for iter in 0..500usize {
            let m = if iter == 0 {
                Vec::new()
            } else {
                rng.mutate(seed, &corpus)
            };
            let p = dir.write(fname, &m);
            let res = project::call(
                &reg,
                "fbx.import",
                json!({"file": p.to_str().unwrap()}),
                Some(&proj),
                Options {
                    dry_run: true,
                    ..Options::default()
                },
            );
            if let Err(err) = res {
                assert!(
                    !matches!(err.code, Code::OpNotFound | Code::InputUnknownField),
                    "fuzz call bug on fbx.import: {err:?}"
                );
            }
        }
    }

    // Ogawa Alembic mutations (both minimal container and real cube fixture)
    for (seed, fname) in [(&abc_mini, "mm.abc"), (&abc_real, "mr.abc")] {
        for iter in 0..500usize {
            let m = if iter == 0 {
                Vec::new()
            } else {
                rng.mutate(seed, &corpus)
            };
            let p = dir.write(fname, &m);
            let res = project::call(
                &reg,
                "alembic.import",
                json!({"file": p.to_str().unwrap()}),
                Some(&proj),
                Options {
                    dry_run: true,
                    ..Options::default()
                },
            );
            if let Err(err) = res {
                assert!(
                    !matches!(err.code, Code::OpNotFound | Code::InputUnknownField),
                    "fuzz call bug on alembic.import: {err:?}"
                );
            }
        }
    }

    assert!(
        start.elapsed() < Duration::from_secs(120),
        "usd/fbx/alembic fuzz exceeded budget: {:?}",
        start.elapsed()
    );
}

#[test]
fn oversized_header_bombs_fail_before_allocating() {
    let dir = TempDir::new("bombs");
    let reg = make_io_registry();

    // 1. GLB declaring huge total/chunk length (u32::MAX / 1 GiB+)
    let mut glb_bomb = Vec::new();
    glb_bomb.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
    glb_bomb.extend_from_slice(&2u32.to_le_bytes());
    glb_bomb.extend_from_slice(&u32::MAX.to_le_bytes());
    glb_bomb.extend_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    glb_bomb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    let p = dir.write("bomb.glb", &glb_bomb);
    let err = inspect_file(&p, FormatArg::Glb, UpAxisArg::Auto, 1.0).unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    // 2. Binary STL declaring u32::MAX triangles in an 84-byte file
    let mut stl_bomb = vec![0u8; 80];
    stl_bomb.extend_from_slice(&u32::MAX.to_le_bytes());
    let p = dir.write("bomb.stl", &stl_bomb);
    let err = inspect_file(&p, FormatArg::Stl, UpAxisArg::Auto, 1.0).unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    // 3. PLY ASCII declaring 999,999,999 vertices
    let ply_ascii_bomb = b"ply\nformat ascii 1.0\nelement vertex 999999999\nproperty float x\nproperty float y\nproperty float z\nend_header\n";
    let p = dir.write("bomb_ascii.ply", ply_ascii_bomb);
    let err = inspect_file(&p, FormatArg::Ply, UpAxisArg::Auto, 1.0).unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    // 4. PLY binary declaring u32::MAX vertices
    let ply_bin_bomb = b"ply\nformat binary_little_endian 1.0\nelement vertex 4294967295\nproperty float x\nproperty float y\nproperty float z\nend_header\n";
    let p = dir.write("bomb_bin.ply", ply_bin_bomb);
    let err = inspect_file(&p, FormatArg::Ply, UpAxisArg::Auto, 1.0).unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    // 5. USDZ central directory claiming uncompressed size u32::MAX
    let mut usdz_bomb = read_seed("cube.usdz");
    if let Some(pos) = usdz_bomb
        .windows(4)
        .position(|w| w == [0x50, 0x4B, 0x01, 0x02])
    {
        // uncompressed_size is at offset +24 in CDH
        usdz_bomb[pos + 24..pos + 28].copy_from_slice(&u32::MAX.to_le_bytes());
    }
    let err = usd::usdz::read_usdz(&usdz_bomb, "/file").unwrap_err();
    assert!(
        matches!(err.code, Code::UsdParseError | Code::LimitExceeded),
        "unexpected USDZ error code: {:?}",
        err.code
    );

    // 6. FBX 7.4 array node declaring array_len = u32::MAX, compressed_len = u32::MAX
    let mut fbx_bomb = Vec::from(&b"Kaydara FBX Binary  \x00\x1a\x00"[..]);
    fbx_bomb.extend_from_slice(&7400u32.to_le_bytes());
    let name = b"Vertices";
    let prop = {
        let mut v = Vec::new();
        v.push(b'd');
        v.extend_from_slice(&u32::MAX.to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&u32::MAX.to_le_bytes());
        v
    };
    let end_off = (fbx_bomb.len() + 13 + name.len() + prop.len()) as u32;
    fbx_bomb.extend_from_slice(&end_off.to_le_bytes());
    fbx_bomb.extend_from_slice(&1u32.to_le_bytes());
    fbx_bomb.extend_from_slice(&(prop.len() as u32).to_le_bytes());
    fbx_bomb.push(name.len() as u8);
    fbx_bomb.extend_from_slice(name);
    fbx_bomb.extend_from_slice(&prop);
    fbx_bomb.extend_from_slice(&[0u8; 13]);
    let p = dir.write("bomb.fbx", &fbx_bomb);
    let proj = make_temp_project(&dir, "bomb.formora");
    let err = project::call(
        &reg,
        "fbx.import",
        json!({"file": p.to_str().unwrap()}),
        Some(&proj),
        Options {
            dry_run: true,
            ..Options::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err.code, Code::FbxParseError | Code::LimitExceeded),
        "unexpected FBX error code: {:?}",
        err.code
    );

    // 7. Ogawa Alembic declaring u64::MAX stream length and self-referencing group cycle
    let mut abc_len_bomb = Vec::from(&b"Ogawa\xff\x00\x01"[..]);
    abc_len_bomb.extend_from_slice(&16u64.to_le_bytes());
    abc_len_bomb.extend_from_slice(&1u64.to_le_bytes());
    abc_len_bomb.extend_from_slice(&((1u64 << 63) | 32).to_le_bytes());
    abc_len_bomb.extend_from_slice(&u64::MAX.to_le_bytes());
    let p = dir.write("bomb_len.abc", &abc_len_bomb);
    let err = project::call(
        &reg,
        "alembic.import",
        json!({"file": p.to_str().unwrap()}),
        Some(&proj),
        Options {
            dry_run: true,
            ..Options::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err.code, Code::AlembicParseError | Code::LimitExceeded),
        "unexpected ABC error code: {:?}",
        err.code
    );

    let mut abc_cycle_bomb = Vec::from(&b"Ogawa\xff\x00\x01"[..]);
    abc_cycle_bomb.extend_from_slice(&16u64.to_le_bytes());
    abc_cycle_bomb.extend_from_slice(&1u64.to_le_bytes());
    abc_cycle_bomb.extend_from_slice(&16u64.to_le_bytes()); // points to itself!
    let p = dir.write("bomb_cycle.abc", &abc_cycle_bomb);
    let err = project::call(
        &reg,
        "alembic.import",
        json!({"file": p.to_str().unwrap()}),
        Some(&proj),
        Options {
            dry_run: true,
            ..Options::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(err.code, Code::AlembicParseError | Code::LimitExceeded),
        "unexpected ABC cycle error code: {:?}",
        err.code
    );
}

#[test]
fn deeply_nested_gltf_and_usda_fail_cleanly_without_stack_overflow() {
    let dir = TempDir::new("deep");
    for depth in [200usize, 1000, 5000] {
        // Deep glTF JSON array & object
        let mut arr = String::with_capacity(depth * 2 + 1);
        for _ in 0..depth {
            arr.push('[');
        }
        arr.push('0');
        for _ in 0..depth {
            arr.push(']');
        }
        let p = dir.write("deep_arr.gltf", arr.as_bytes());
        let err = inspect_file(&p, FormatArg::Gltf, UpAxisArg::Auto, 1.0).unwrap_err();
        assert_eq!(err.code, Code::IoInvalidFile);

        let mut obj = String::with_capacity(depth * 7 + 1);
        for _ in 0..depth {
            obj.push_str("{\"a\":");
        }
        obj.push('0');
        for _ in 0..depth {
            obj.push('}');
        }
        let p = dir.write("deep_obj.gltf", obj.as_bytes());
        let err = inspect_file(&p, FormatArg::Gltf, UpAxisArg::Auto, 1.0).unwrap_err();
        assert_eq!(err.code, Code::IoInvalidFile);

        // Deep USDA nested `def Xform` blocks
        let mut usda = String::from("#usda 1.0\n");
        for i in 0..depth {
            usda.push_str(&format!("def Xform \"N{i}\" {{\n"));
        }
        for _ in 0..depth {
            usda.push_str("}\n");
        }
        let err = usd::usda::parse_usda(&usda, "/file").unwrap_err();
        assert!(
            matches!(err.code, Code::UsdParseError | Code::LimitExceeded),
            "unexpected USDA deep block error: {:?}",
            err.code
        );

        // Deep USDA nested value arrays
        let mut usda_val = String::from("#usda 1.0\ndef Mesh \"M\" { int[] x = ");
        for _ in 0..depth {
            usda_val.push('[');
        }
        usda_val.push('1');
        for _ in 0..depth {
            usda_val.push(']');
        }
        usda_val.push_str(" }\n");
        let err = usd::usda::parse_usda(&usda_val, "/file").unwrap_err();
        assert!(
            matches!(err.code, Code::UsdParseError | Code::LimitExceeded),
            "unexpected USDA deep value error: {:?}",
            err.code
        );
    }
}

#[test]
fn regression_usdz_eocd_entry_count_exceeds_cd_size() {
    // Minimal 22-byte EOCD declaring 65,535 entries with cd_size = 0 and cd_offset = 0.
    // Must fail before calling Vec::with_capacity(65_535).
    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(&0x0605_4b50u32.to_le_bytes()); // EOCD signature
    eocd.extend_from_slice(&0u16.to_le_bytes()); // disk_num
    eocd.extend_from_slice(&0u16.to_le_bytes()); // cd_disk
    eocd.extend_from_slice(&u16::MAX.to_le_bytes()); // disk_entries
    eocd.extend_from_slice(&u16::MAX.to_le_bytes()); // total_entries
    eocd.extend_from_slice(&0u32.to_le_bytes()); // cd_size
    eocd.extend_from_slice(&0u32.to_le_bytes()); // cd_offset
    eocd.extend_from_slice(&0u16.to_le_bytes()); // comment_len
    let err = usd::usdz::read_usdz(&eocd, "/file").unwrap_err();
    assert_eq!(err.code, Code::UsdParseError);
    assert!(
        err.message.contains("too small for declared entry count"),
        "expected pre-allocation central directory size check, got: {}",
        err.message
    );
}

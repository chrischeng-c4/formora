//! Integration tests for #186: sky, atmosphere, clouds, time, weather, and EXR baking.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-sky-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "expected exit 0 for {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn err(&self, args: &[&str], expected_code: &str, expected_path: &str) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected exit 1 for {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["ok"], false, "{val}");
        assert_eq!(val["error"]["code"], expected_code, "{val}");
        assert_eq!(val["error"]["path"], expected_path, "{val}");
        val
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let p = self.path(name);
        self.ok(&["project", "init", "--project", p.to_str().unwrap()]);
        p
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Minimal uncompressed scanline OpenEXR reader for verifying `sky.bake` outputs.
fn read_exr_float_rgb(path: &Path) -> (usize, usize, Vec<[f32; 3]>) {
    let bytes = fs::read(path).unwrap();
    assert!(bytes.len() > 16, "EXR file too small");
    assert_eq!(&bytes[0..4], &[0x76, 0x2f, 0x31, 0x01], "bad EXR magic");
    let mut pos = 8;
    let mut width = 0usize;
    let mut height = 0usize;
    let mut channel_order: Vec<String> = Vec::new();
    loop {
        let name_end = bytes[pos..].iter().position(|&b| b == 0).unwrap() + pos;
        let name = std::str::from_utf8(&bytes[pos..name_end]).unwrap();
        pos = name_end + 1;
        if name.is_empty() {
            break;
        }
        let type_end = bytes[pos..].iter().position(|&b| b == 0).unwrap() + pos;
        let ty = std::str::from_utf8(&bytes[pos..type_end]).unwrap();
        pos = type_end + 1;
        let size = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        let val = &bytes[pos..pos + size];
        pos += size;
        match (name, ty) {
            ("dataWindow", "box2i") => {
                let x_min = i32::from_le_bytes(val[0..4].try_into().unwrap());
                let y_min = i32::from_le_bytes(val[4..8].try_into().unwrap());
                let x_max = i32::from_le_bytes(val[8..12].try_into().unwrap());
                let y_max = i32::from_le_bytes(val[12..16].try_into().unwrap());
                width = (x_max - x_min + 1) as usize;
                height = (y_max - y_min + 1) as usize;
            }
            ("chlist", _) | ("channels", "chlist") => {
                let mut cpos = 0;
                while cpos < val.len() && val[cpos] != 0 {
                    let cend = val[cpos..].iter().position(|&b| b == 0).unwrap() + cpos;
                    let cname = std::str::from_utf8(&val[cpos..cend]).unwrap();
                    let pixel_type =
                        i32::from_le_bytes(val[cend + 1..cend + 5].try_into().unwrap());
                    assert_eq!(pixel_type, 2, "expected FLOAT channel for {cname}");
                    channel_order.push(cname.to_owned());
                    cpos = cend + 1 + 16;
                }
            }
            _ => {}
        }
    }
    assert!(width > 0 && height > 0, "missing EXR dataWindow");
    assert_eq!(
        channel_order,
        vec!["B".to_string(), "G".to_string(), "R".to_string()],
        "expected alphabetical B,G,R FLOAT channels"
    );
    let mut pixels = vec![[0.0_f32; 3]; width * height];
    for row in 0..height {
        let offset = u64::from_le_bytes(
            bytes[pos + row * 8..pos + (row + 1) * 8]
                .try_into()
                .unwrap(),
        ) as usize;
        let y = i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let chunk_size =
            u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        assert_eq!(chunk_size, width * 3 * 4);
        let data = &bytes[offset + 8..offset + 8 + chunk_size];
        for x in 0..width {
            let b = f32::from_le_bytes(data[x * 4..x * 4 + 4].try_into().unwrap());
            let g = f32::from_le_bytes(
                data[(width + x) * 4..(width + x) * 4 + 4]
                    .try_into()
                    .unwrap(),
            );
            let r = f32::from_le_bytes(
                data[(2 * width + x) * 4..(2 * width + x) * 4 + 4]
                    .try_into()
                    .unwrap(),
            );
            pixels[y * width + x] = [r, g, b];
        }
    }
    (width, height, pixels)
}

#[test]
fn ac1_solar_elevation_greenwich_summer_solstice_transit() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    ws.ok(&[
        "sky",
        "time",
        "--project",
        p,
        "--latitude-degrees",
        "51.4778",
        "--longitude-degrees",
        "0",
        "--utc",
        "2026-06-21T12:01:45Z",
    ]);
    let res = ws.ok(&["sky", "sample", "--project", p, "--direction", "0,0,1"]);
    let elev = res["result"]["solar"]["elevation_degrees"]
        .as_f64()
        .unwrap();
    assert!(
        (elev - 61.96).abs() <= 0.1,
        "expected solar elevation 61.96 ± 0.1°, got {elev}"
    );
    let az = res["result"]["solar"]["azimuth_degrees"].as_f64().unwrap();
    assert!((0.0..360.0).contains(&az), "azimuth out of 0..360: {az}");
    // At solar transit in Northern Hemisphere, sun is roughly due South (180°).
    assert!(
        (az - 180.0).abs() < 2.0,
        "expected near-South azimuth at transit, got {az}"
    );
}

#[test]
fn ac2_rayleigh_only_sea_level_zenith_transmittance() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    let input = json!({
        "mie": 0.0,
        "ozone": [0.0, 0.0, 0.0],
        "cloud_coverage": 0.0,
        "fog_density": 0.0,
        "rayleigh": [5.802e-6, 13.558e-6, 33.1e-6],
        "rayleigh_scale_height_m": 8000.0
    });
    ws.ok(&[
        "ops",
        "run",
        "sky.set",
        "--project",
        p,
        "--input",
        &input.to_string(),
    ]);
    let res = ws.ok(&["sky", "sample", "--project", p, "--direction", "0,0,1"]);
    let t = res["result"]["atmosphere_transmittance"]
        .as_array()
        .unwrap();
    let (r, g, b) = (
        t[0].as_f64().unwrap(),
        t[1].as_f64().unwrap(),
        t[2].as_f64().unwrap(),
    );
    assert!(
        (r - 0.955).abs() <= 0.003,
        "R expected 0.955 ± 0.003, got {r}"
    );
    assert!(
        (g - 0.897).abs() <= 0.003,
        "G expected 0.897 ± 0.003, got {g}"
    );
    assert!(
        (b - 0.767).abs() <= 0.003,
        "B expected 0.767 ± 0.003, got {b}"
    );
}

#[test]
fn ac3_uniform_fog_transmittance_matches_exp_minus_one() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    ws.ok(&[
        "sky",
        "set",
        "--project",
        p,
        "--fog-density",
        "0.002",
        "--cloud-coverage",
        "0.0",
    ]);
    let res = ws.ok(&[
        "sky",
        "sample",
        "--project",
        p,
        "--direction",
        "1,0,0",
        "--distance-m",
        "500",
    ]);
    let fog_t = res["result"]["fog_transmittance"].as_f64().unwrap();
    let expected = (-1.0_f64).exp();
    assert!(
        (fog_t - expected).abs() <= 1e-4,
        "fog transmittance expected {expected} ± 1e-4, got {fog_t}"
    );
}

#[test]
fn ac4_cloud_transmittance_zero_coverage_and_monotonic_decrease() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    let dirs = [
        "0,0,1",
        "0.5,0,0.8660254",
        "-0.5,0,0.8660254",
        "0,0.5,0.8660254",
        "0,-0.5,0.8660254",
        "0.6,0.4,0.6928203",
        "-0.6,-0.4,0.6928203",
        "0.7,-0.2,0.6855655",
        "-0.3,0.7,0.6480741",
    ];

    ws.ok(&[
        "sky",
        "set",
        "--project",
        p,
        "--cloud-coverage",
        "0.0",
        "--cloud-seed",
        "42",
    ]);
    for d in dirs {
        let res = ws.ok(&["sky", "sample", "--project", p, "--direction", d]);
        let ct = res["result"]["cloud_transmittance"].as_f64().unwrap();
        assert_eq!(ct, 1.0, "coverage=0 must give transmittance 1.0 for {d}");
    }

    let mean_for_coverage = |cov: &str| -> f64 {
        ws.ok(&[
            "sky",
            "set",
            "--project",
            p,
            "--cloud-coverage",
            cov,
            "--cloud-seed",
            "42",
        ]);
        let mut sum = 0.0;
        for d in dirs {
            let res = ws.ok(&["sky", "sample", "--project", p, "--direction", d]);
            sum += res["result"]["cloud_transmittance"].as_f64().unwrap();
        }
        sum / dirs.len() as f64
    };

    let mean_02 = mean_for_coverage("0.2");
    let mean_08 = mean_for_coverage("0.8");
    assert!(
        mean_08 < mean_02,
        "expected upper-hemisphere mean cloud transmittance to strictly decrease: cov 0.2 => {mean_02}, cov 0.8 => {mean_08}"
    );
}

#[test]
fn ac5_weather_clear_to_rain_midpoint_interpolation() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    ws.ok(&["sky", "weather", "--project", p, "--preset", "clear"]);
    let clear =
        ws.ok(&["sky", "sample", "--project", p, "--direction", "0,0,1"])["result"]["weather"]
            .clone();

    ws.ok(&[
        "sky",
        "weather",
        "--project",
        p,
        "--preset",
        "rain",
        "--transition-s",
        "60",
    ]);
    let mid = ws.ok(&[
        "sky",
        "sample",
        "--project",
        p,
        "--direction",
        "0,0,1",
        "--at-s",
        "30",
    ])["result"]["weather"]
        .clone();
    let rain = ws.ok(&[
        "sky",
        "sample",
        "--project",
        p,
        "--direction",
        "0,0,1",
        "--at-s",
        "60",
    ])["result"]["weather"]
        .clone();

    for key in [
        "cloud_coverage",
        "fog_density",
        "precipitation",
        "wetness",
        "sun_visibility",
        "wind_speed_mps",
    ] {
        let a = clear[key].as_f64().unwrap();
        let b = rain[key].as_f64().unwrap();
        let m = mid[key].as_f64().unwrap();
        let expected = 0.5 * (a + b);
        assert!(
            (m - expected).abs() <= 1e-6,
            "weather field {key}: clear={a}, rain={b}, mid={m}, expected={expected}"
        );
    }
    assert_eq!(rain["wetness"].as_f64().unwrap(), 1.0);
}

#[test]
fn ac6_invalid_latitude_and_parameters_return_sky_invalid_parameter() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    ws.err(
        &[
            "sky",
            "time",
            "--project",
            p,
            "--latitude-degrees",
            "91",
            "--longitude-degrees",
            "0",
            "--utc",
            "2026-06-21T12:00:00Z",
        ],
        "sky.invalid_parameter",
        "/latitude_degrees",
    );
    ws.err(
        &[
            "sky",
            "time",
            "--project",
            p,
            "--latitude-degrees",
            "0",
            "--longitude-degrees",
            "181",
            "--utc",
            "2026-06-21T12:00:00Z",
        ],
        "sky.invalid_parameter",
        "/longitude_degrees",
    );
    ws.err(
        &[
            "sky",
            "time",
            "--project",
            p,
            "--latitude-degrees",
            "0",
            "--longitude-degrees",
            "0",
            "--utc",
            "1899-06-21T12:00:00Z",
        ],
        "sky.invalid_parameter",
        "/utc",
    );
    ws.err(
        &["sky", "set", "--project", p, "--cloud-coverage", "1.5"],
        "sky.invalid_parameter",
        "/cloud_coverage",
    );
    ws.err(
        &["sky", "set", "--project", p, "--fog-density", "-0.1"],
        "sky.invalid_parameter",
        "/fog_density",
    );
}

#[test]
fn epic_07_step8_taipei_summer_solstice_and_clear_weather() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    ws.ok(&[
        "sky",
        "time",
        "--project",
        p,
        "--latitude-degrees",
        "25.03",
        "--longitude-degrees",
        "121.56",
        "--utc",
        "2026-06-21T04:00:00Z",
    ]);
    ws.ok(&["sky", "weather", "--project", p, "--preset", "clear"]);
    let res = ws.ok(&["sky", "sample", "--project", p, "--direction", "0,0,1"]);
    let elev = res["result"]["solar"]["elevation_degrees"]
        .as_f64()
        .unwrap();
    // Taipei near local solar noon (UTC+8 = 12:00) on summer solstice -> nearly overhead (> 80°).
    assert!(
        elev > 80.0 && elev <= 90.0,
        "unexpected Taipei noon elev: {elev}"
    );
}

#[test]
fn ac7_gpu_sky_bake_noon_blue_and_low_sun_reddening() {
    let ws = Workspace::new();
    let project = ws.init_project("w.formora");
    let p = project.to_str().unwrap();

    // Probe whether a GPU adapter is available in this build/machine.
    let info = ws.ok(&["render", "info"]);
    let has_adapter = info["result"]["adapters"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    if !has_adapter {
        eprintln!("skipping GPU sky.bake test: no GPU adapter available in this environment");
        return;
    }

    // Clear sky with no clouds/fog so Rayleigh scattering dominates.
    ws.ok(&[
        "sky",
        "set",
        "--project",
        p,
        "--cloud-coverage",
        "0.0",
        "--fog-density",
        "0.0",
    ]);

    // 1. Noon: lat 51.4778, lon 0, 2026-06-21T12:00:00Z (elevation ~62°).
    ws.ok(&[
        "sky",
        "time",
        "--project",
        p,
        "--latitude-degrees",
        "51.4778",
        "--longitude-degrees",
        "0",
        "--utc",
        "2026-06-21T12:00:00Z",
    ]);
    let noon_sample = ws.ok(&["sky", "sample", "--project", p, "--direction", "0,0,1"]);
    let noon_az = noon_sample["result"]["solar"]["azimuth_degrees"]
        .as_f64()
        .unwrap();
    let noon_exr = ws.path("noon.exr");
    let noon_bake = ws.ok(&[
        "sky",
        "bake",
        "--project",
        p,
        "--width",
        "256",
        "--engine",
        "gpu",
        "--output",
        noon_exr.to_str().unwrap(),
    ]);
    assert_eq!(noon_bake["result"]["engine"], "gpu");
    let (nw, nh, noon_px) = read_exr_float_rgb(&noon_exr);
    assert_eq!((nw, nh), (256, 128));
    let zenith_noon = noon_px[nw / 2];
    assert!(
        zenith_noon[2] > zenith_noon[0],
        "expected noon zenith B > R, got RGB={zenith_noon:?}"
    );
    let noon_sun_col = ((noon_az / 360.0) * nw as f64) as usize % nw;
    // Horizon row just above horizon (theta ~ 88°).
    let horizon_row = ((88.0 / 180.0) * nh as f64) as usize;
    let noon_horizon = noon_px[horizon_row * nw + noon_sun_col];
    let noon_rb = noon_horizon[0] / noon_horizon[2].max(1e-6);

    // 2. Low sun (~2° elevation) at equator equinox near sunrise: 2026-03-20T06:16:00Z.
    ws.ok(&[
        "sky",
        "time",
        "--project",
        p,
        "--latitude-degrees",
        "0",
        "--longitude-degrees",
        "0",
        "--utc",
        "2026-03-20T06:16:00Z",
    ]);
    let low_sample = ws.ok(&["sky", "sample", "--project", p, "--direction", "0,0,1"]);
    let low_elev = low_sample["result"]["solar"]["elevation_degrees"]
        .as_f64()
        .unwrap();
    let low_az = low_sample["result"]["solar"]["azimuth_degrees"]
        .as_f64()
        .unwrap();
    assert!(
        (low_elev - 2.0).abs() <= 1.0,
        "expected low solar elevation near 2°, got {low_elev}"
    );
    let low_exr = ws.path("low.exr");
    let low_bake = ws.ok(&[
        "sky",
        "bake",
        "--project",
        p,
        "--width",
        "256",
        "--engine",
        "gpu",
        "--output",
        low_exr.to_str().unwrap(),
    ]);
    assert_eq!(low_bake["result"]["engine"], "gpu");
    let (lw, lh, low_px) = read_exr_float_rgb(&low_exr);
    assert_eq!((lw, lh), (256, 128));
    let low_sun_col = ((low_az / 360.0) * lw as f64) as usize % lw;
    let low_horizon = low_px[horizon_row * lw + low_sun_col];
    let low_rb = low_horizon[0] / low_horizon[2].max(1e-6);
    assert!(
        low_rb > noon_rb,
        "expected low-sun horizon R/B ({low_rb}, RGB={low_horizon:?}) > noon horizon R/B ({noon_rb}, RGB={noon_horizon:?})"
    );
}

#[test]
fn weather_wetness_flows_into_evaluated_scene_and_surface() {
    use formora::operations::registry;
    use formora::runtime::surface::{Finish, Surface};
    use formora::scene::Scene;
    use formora::sky::{SkyData, WeatherPreset};

    let reg = registry().unwrap();
    let mut scene = Scene::default();
    let sky = SkyData {
        weather: formora::sky::WeatherState {
            preset: WeatherPreset::Rain,
            from: WeatherPreset::Rain.values(),
            to: WeatherPreset::Rain.values(),
            transition_s: 0.0,
            active: true,
        },
        ..Default::default()
    };
    scene.sky = Some(sky);

    let evaluated = reg.evaluate(&scene).unwrap();
    assert_eq!(evaluated.wetness, 1.0);
    let dry = Surface {
        color: [0.6, 0.6, 0.6],
        roughness: 0.8,
        metallic: 0.0,
    };
    let wet = dry
        .weathered(Finish::Asphalt, evaluated.wetness as f32)
        .unwrap();
    assert!(wet.color[0] < dry.color[0]);
    assert!(wet.roughness < dry.roughness);
}

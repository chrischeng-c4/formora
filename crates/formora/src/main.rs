mod command_line;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const GLB_OPTIONS: &str = "[--width N] [--height N] [--azimuth DEG] [--elevation DEG] \
    [--dist-scale F] [--lens MM] [--sun-azim DEG] [--sun-elev DEG] [--sun-intensity F] \
    [--sky-strength F] [--exposure EV] [--ocean-horizon] [--focus-core] [--no-ssao] \
    [--backdrop sky|studio]";

/// The commands that are not operations, and the old forms of some that are.
fn commands() -> String {
    let aliases = command_line::alias_usage();
    format!(
        "\
Usage:
  formora ops list [--domain D] [--search TEXT]
  formora ops describe NAME
  formora ops run NAME [--project FOLDER] [--input JSON|FILE|-]
  formora ops reference
  formora DOMAIN ACTION --help
{aliases}
  formora scene init --scene PATH [--demo-room]
  formora scene serve --scene PATH
  formora mcp --project FOLDER | --scene PATH [--preview] [--capture PNG]
  formora preview --scene PATH [--capture PNG]
  formora preview-glb --glb PATH {GLB_OPTIONS}
  formora baseline check [--root PATH] [--strict]
  formora parity check [--root PATH]
  formora parity list [--root PATH] [--version V] [--domain D] [--status done|partial|missing]
Old commands, see docs/operations.md:
  formora scene inspect --scene PATH [--entity ID [--world] | --mesh-asset ID [--tessellate]]
  formora scene diagnose --scene PATH [--geometry] [--world] [--width N] [--height N]
  formora scene apply --scene PATH --request FILE|-
  formora scene schema
  formora material inspect|sample|import --request FILE|-
  formora usd export --scene PATH --output FILE.usda [--ids a,b] [--overwrite true]
  formora render --scene PATH --output PNG [--width N] [--height N]
  formora render-glb --glb PATH --output PNG {GLB_OPTIONS}"
    )
}

fn usage(message: &str) -> std::process::ExitCode {
    eprintln!("{message}\n{}", commands());
    std::process::ExitCode::from(64)
}

/// A command that does not exist. It can be an operation that the caller guessed, so this
/// answers as an operation does.
fn unknown(message: &str) -> std::process::ExitCode {
    command_line::wrong_command_line(None, message, "See: formora --help", &commands())
}

fn options(
    args: impl Iterator<Item = String>,
    allowed: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    options_with_flags(
        args,
        allowed,
        &[
            "--demo-room",
            "--preview",
            "--world",
            "--tessellate",
            "--geometry",
        ],
    )
}

fn options_with_flags(
    mut args: impl Iterator<Item = String>,
    allowed: &[&str],
    flags: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    while let Some(key) = args.next() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown option: {key}"));
        }
        if values.contains_key(&key) {
            return Err(format!("duplicate option: {key}"));
        }
        let value = if flags.contains(&key.as_str()) {
            String::new()
        } else {
            args.next()
                .filter(|s| !s.starts_with("--"))
                .ok_or_else(|| format!("{key} requires a value"))?
        };
        values.insert(key, value);
    }
    Ok(values)
}

fn scene_cli(action: &str, args: impl Iterator<Item = String>) -> std::process::ExitCode {
    let allowed: &[&str] = match action {
        "init" => &["--scene", "--demo-room"],
        "inspect" => &[
            "--scene",
            "--entity",
            "--mesh-asset",
            "--world",
            "--tessellate",
        ],
        "diagnose" => &["--scene", "--geometry", "--world", "--width", "--height"],
        "apply" => &["--scene", "--request"],
        "serve" => &["--scene"],
        "mcp" => &["--project", "--scene", "--preview", "--capture"],
        "preview" => &["--scene", "--capture"],
        "render" => &["--scene", "--output", "--width", "--height"],
        "schema" => &[],
        _ => return usage("unknown scene action"),
    };
    let options = match options(args, allowed) {
        Ok(options) => options,
        Err(error) => return usage(&error),
    };
    if action == "schema" {
        println!(
            "{}",
            serde_json::to_string_pretty(&formora::agent::tools()).expect("schemas serialize")
        );
        return std::process::ExitCode::SUCCESS;
    }
    if action == "mcp" {
        let has_project = options.contains_key("--project");
        let has_scene = options.contains_key("--scene");
        if has_project == has_scene {
            return usage("give either --project or --scene");
        }
        if has_project && (options.contains_key("--preview") || options.contains_key("--capture")) {
            return usage("--preview and --capture require --scene");
        }
        if options.contains_key("--capture") && !options.contains_key("--preview") {
            return usage("--capture requires --preview");
        }
        if let Some(project_path) = options.get("--project") {
            let path = Path::new(project_path);
            let result = formora::project::read(path, |_| Ok(()))
                .map_err(|e| e.message)
                .and_then(|_| {
                    let stdin = std::io::stdin();
                    let stdout = std::io::stdout();
                    formora::agent::mcp_serve_project(path, stdin.lock(), stdout.lock())
                        .map_err(|e| e.to_string())
                });
            return match result {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    std::process::ExitCode::from(1)
                }
            };
        }
    }
    let Some(path) = options.get("--scene") else {
        return usage("--scene is required");
    };
    if action == "apply" && !options.contains_key("--request") {
        return usage("--request is required");
    }
    if action == "render" && !options.contains_key("--output") {
        return usage("--output is required");
    }
    if action == "diagnose" {
        return diagnose_cli(Path::new(path), &options);
    }
    let result = (|| -> Result<Option<serde_json::Value>, String> {
        let map_err = |e: formora::scene::SceneError| e.to_string();
        match action {
            "preview" | "render" => {
                #[cfg(feature = "preview")]
                {
                    if action == "preview" {
                        let session =
                            formora::session::Session::open(Path::new(path)).map_err(map_err)?;
                        formora::preview::run(
                            session,
                            false,
                            options.get("--capture").map(PathBuf::from),
                        )
                        .map_err(map_err)?;
                        Ok(None)
                    } else {
                        let dimension = |key: &str, default| -> Result<u32, String> {
                            options
                                .get(key)
                                .map(|v| {
                                    v.parse::<u32>()
                                        .map_err(|_| format!("{key} must be a positive integer"))
                                })
                                .unwrap_or(Ok(default))
                        };
                        let width = dimension("--width", 1280)?;
                        let height = dimension("--height", 800)?;
                        let scene =
                            formora::scene::Scene::load(Path::new(path)).map_err(map_err)?;
                        let adapter = formora::preview::render_png(
                            &scene,
                            Path::new(&options["--output"]),
                            width,
                            height,
                        )
                        .map_err(map_err)?;
                        Ok(Some(
                            serde_json::json!({"output":options["--output"],"width":width,"height":height,"gpu":adapter}),
                        ))
                    }
                }
                #[cfg(not(feature = "preview"))]
                {
                    Err("preview support is not enabled; build with --features preview".into())
                }
            }
            "init" => {
                let scene = if options.contains_key("--demo-room") {
                    formora::scene::room_demo().map_err(map_err)?
                } else {
                    formora::scene::Scene::default()
                };
                let session =
                    formora::session::Session::create(Path::new(path), scene).map_err(map_err)?;
                Ok(Some(
                    serde_json::json!({"revision":session.scene().revision}),
                ))
            }
            "inspect" => {
                let scene = formora::scene::Scene::load(Path::new(path)).map_err(map_err)?;
                let value = formora::session::InspectRequest {
                    entity: options.get("--entity").cloned(),
                    mesh_asset: options.get("--mesh-asset").cloned(),
                    world: options.contains_key("--world"),
                    tessellate: options.contains_key("--tessellate"),
                }
                .inspect(&scene)
                .map_err(map_err)?;
                Ok(Some(value))
            }
            "apply" => {
                let request_path = &options["--request"];
                let mut bytes = Vec::new();
                let mut input: Box<dyn Read> = if request_path == "-" {
                    Box::new(std::io::stdin())
                } else {
                    Box::new(std::fs::File::open(request_path).map_err(|e| e.to_string())?)
                };
                input
                    .by_ref()
                    .take(16 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                if bytes.len() > 16 * 1024 * 1024 {
                    return Err("request exceeds 16 MiB".into());
                }
                let request = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                let mut session =
                    formora::session::Session::open(Path::new(path)).map_err(map_err)?;
                let reply = session.apply_reply(request).map_err(map_err)?;
                Ok(Some(serde_json::json!(reply)))
            }
            "serve" | "mcp" => {
                let mut session =
                    formora::session::Session::open(Path::new(path)).map_err(map_err)?;
                if options.contains_key("--preview") {
                    #[cfg(feature = "preview")]
                    {
                        formora::preview::run(
                            session,
                            true,
                            options.get("--capture").map(PathBuf::from),
                        )
                        .map_err(map_err)?;
                        return Ok(None);
                    }
                    #[cfg(not(feature = "preview"))]
                    {
                        return Err(
                            "preview support is not enabled; build with --features preview".into(),
                        );
                    }
                }
                let stdin = std::io::stdin();
                let stdout = std::io::stdout();
                if action == "mcp" {
                    formora::agent::mcp_serve(&mut session, stdin.lock(), stdout.lock())
                } else {
                    formora::agent::native_serve(&mut session, stdin.lock(), stdout.lock())
                }
                .map_err(|e| e.to_string())?;
                Ok(None)
            }
            _ => unreachable!(),
        }
    })();
    match result {
        Ok(Some(value)) => {
            println!("{value}");
            std::process::ExitCode::SUCCESS
        }
        Ok(None) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if action == "mcp" {
                eprintln!("{error}");
            } else {
                println!("{}", serde_json::json!({"error":error}));
            }
            std::process::ExitCode::from(1)
        }
    }
}

/// Reads without validation and without a lock, so that a broken scene can be examined.
fn diagnose_cli(path: &Path, options: &BTreeMap<String, String>) -> std::process::ExitCode {
    let mut request = formora::headless::DiagnoseRequest {
        geometry: options.contains_key("--geometry"),
        world: options.contains_key("--world"),
        ..Default::default()
    };
    for (key, field) in [
        ("--width", &mut request.width),
        ("--height", &mut request.height),
    ] {
        if let Some(value) = options.get(key) {
            match value.parse() {
                Ok(value) => *field = value,
                Err(_) => return usage(&format!("{key} must be a whole number of pixels")),
            }
        }
    }
    let scene = std::fs::read(path)
        .map_err(|e| e.to_string())
        .and_then(|bytes| {
            serde_json::from_slice::<formora::scene::Scene>(&bytes).map_err(|e| e.to_string())
        });
    let (document, exit) = match scene {
        Ok(scene) => {
            let report = formora::headless::diagnose(&scene, &request);
            let exit = if report["passed"] == true { 0 } else { 2 };
            (report, exit)
        }
        Err(error) => (serde_json::json!({"error":error}), 1),
    };
    // A report with world matrices can be longer than a pipe holds.
    if let Err(error) = writeln!(std::io::stdout(), "{document}") {
        eprintln!("cannot write the result: {error}");
        return std::process::ExitCode::from(1);
    }
    std::process::ExitCode::from(exit)
}

fn material_cli(action: &str, args: impl Iterator<Item = String>) -> std::process::ExitCode {
    if !["inspect", "sample", "import"].contains(&action) {
        return usage("expected material schema, inspect, sample or import");
    }
    let options = match options(args, &["--request"]) {
        Ok(o) => o,
        Err(e) => return usage(&e),
    };
    let Some(path) = options.get("--request") else {
        return usage("material operations require --request FILE|-");
    };
    let bytes = if path == "-" {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin().lock(), &mut bytes).map(|_| bytes)
    } else {
        std::fs::read(path)
    };
    let receipt = match bytes {
        Ok(bytes) => formora::material_project::request_json(action, &bytes),
        Err(e) => formora::material_project::invalid_request(e),
    };
    println!(
        "{}",
        serde_json::to_string(&receipt).expect("material receipt serializes")
    );
    if receipt.is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::from(1)
    }
}

fn parity_cli(action: &str, args: impl Iterator<Item = String>) -> std::process::ExitCode {
    let allowed: &[&str] = match action {
        "check" => &["--root"],
        "list" => &["--root", "--version", "--domain", "--status"],
        _ => return usage("expected parity check or parity list"),
    };
    let mut options = match options(args, allowed) {
        Ok(options) => options,
        Err(error) => return usage(&error),
    };
    let status = options.remove("--status");
    if let Some(status) = &status {
        if !formora::parity::STATUSES.contains(&status.as_str()) {
            return usage(&format!("unknown parity status: {status}"));
        }
    }
    let root = PathBuf::from(options.remove("--root").unwrap_or_else(|| ".".into()));
    let operation = format!("parity.{action}");
    let outcome = if action == "check" {
        formora::parity::check(&root).map(|report| {
            let exit = if report.passed { 0 } else { 2 };
            (serde_json::json!(report), exit)
        })
    } else {
        let filter = formora::parity::Filter {
            version: options.remove("--version"),
            domain: options.remove("--domain"),
            status,
        };
        formora::parity::list(&root, &filter).map(|rows| {
            (
                serde_json::json!({"total":rows.len(),"capabilities":rows}),
                0,
            )
        })
    };
    let (document, exit) = match outcome {
        Ok((result, exit)) => (
            serde_json::json!({"ok":true,"operation":operation,"result":result,"warnings":[]}),
            exit,
        ),
        Err(error) => (
            serde_json::json!({"ok":false,"operation":operation,"error":error}),
            1,
        ),
    };
    // A list can be longer than a pipe holds, and its reader can stop early.
    if let Err(error) = writeln!(std::io::stdout(), "{document}") {
        eprintln!("cannot write the result: {error}");
        return std::process::ExitCode::from(1);
    }
    std::process::ExitCode::from(exit)
}

fn usd_cli(action: &str, args: impl Iterator<Item = String>) -> std::process::ExitCode {
    if action != "export" {
        return usage("expected usd export");
    }
    let mut options = match options(args, &["--scene", "--output", "--ids", "--overwrite"]) {
        Ok(options) => options,
        Err(error) => return usage(&error),
    };
    let (Some(scene), Some(output)) = (options.remove("--scene"), options.remove("--output"))
    else {
        return usage("usd export requires --scene and --output");
    };
    let ids = options
        .remove("--ids")
        .map(|ids| ids.split(',').map(str::to_owned).collect::<Vec<_>>());
    if ids.iter().flatten().any(String::is_empty) {
        return usage("usd export: --ids has an empty item");
    }
    let overwrite = match options.remove("--overwrite").as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return usage("usd export: --overwrite is true or false"),
    };
    let document = formora::usd::export_file(
        Path::new(&scene),
        &formora::usd::ExportRequest {
            output,
            ids,
            overwrite,
        },
    );
    // A list of warnings can be longer than a pipe holds.
    if let Err(error) = writeln!(std::io::stdout(), "{document}") {
        eprintln!("cannot write the result: {error}");
        return std::process::ExitCode::from(1);
    }
    std::process::ExitCode::from(u8::from(document["ok"] != true))
}

fn glb_cli(render_mode: bool, args: impl Iterator<Item = String>) -> std::process::ExitCode {
    let mut allowed = vec![
        "--glb",
        "--width",
        "--height",
        "--azimuth",
        "--elevation",
        "--dist-scale",
        "--lens",
        "--sun-azim",
        "--sun-elev",
        "--sun-intensity",
        "--sky-strength",
        "--exposure",
        "--ocean-horizon",
        "--focus-core",
        "--no-ssao",
        "--backdrop",
    ];
    if render_mode {
        allowed.push("--output");
    }
    let parsed = match options_with_flags(
        args,
        &allowed,
        &["--ocean-horizon", "--focus-core", "--no-ssao"],
    ) {
        Ok(v) => v,
        Err(e) => return usage(&e),
    };
    #[cfg(feature = "preview")]
    {
        use formora::pbr_renderer::{BackdropMode, RenderGlbOptions, preview_glb, render_glb_png};
        let Some(glb_path) = parsed.get("--glb") else {
            return usage("--glb is required");
        };
        if render_mode && !parsed.contains_key("--output") {
            return usage("--output is required for render-glb");
        }
        let parse_u32 = |key: &str, def: u32| -> Result<u32, String> {
            parsed
                .get(key)
                .map(|v| {
                    v.parse::<u32>()
                        .map_err(|_| format!("{key} must be a positive integer"))
                })
                .unwrap_or(Ok(def))
        };
        let parse_f32 = |key: &str, def: f32| -> Result<f32, String> {
            parsed
                .get(key)
                .map(|v| {
                    v.parse::<f32>()
                        .map_err(|_| format!("{key} must be numeric"))
                })
                .unwrap_or(Ok(def))
        };
        let opts = (|| -> Result<RenderGlbOptions, String> {
            let backdrop = parsed
                .get("--backdrop")
                .map(|v| BackdropMode::parse(v))
                .transpose()?
                .unwrap_or_default();
            let opts = RenderGlbOptions {
                width: parse_u32("--width", if render_mode { 1920 } else { 1440 })?,
                height: parse_u32("--height", if render_mode { 1080 } else { 900 })?,
                azimuth_deg: parse_f32("--azimuth", -132.0)?,
                elevation_deg: parse_f32("--elevation", 32.0)?,
                dist_scale: parse_f32("--dist-scale", 1.0)?,
                lens_mm: parse_f32("--lens", 42.0)?,
                sun_azim_deg: parse_f32("--sun-azim", 135.0)?,
                sun_elev_deg: parse_f32("--sun-elev", 24.0)?,
                sun_intensity: parse_f32("--sun-intensity", 1.0)?,
                sky_strength: parse_f32("--sky-strength", 1.0)?,
                exposure: parse_f32("--exposure", -0.25)?,
                ocean_horizon: parsed.contains_key("--ocean-horizon"),
                focus_core: parsed.contains_key("--focus-core"),
                ssao: !parsed.contains_key("--no-ssao"),
                backdrop,
                ..Default::default()
            };
            opts.validate()?;
            Ok(opts)
        })();
        let opts = match opts {
            Ok(v) => v,
            Err(e) => return usage(&e),
        };
        let run = (|| -> Result<Option<serde_json::Value>, String> {
            if render_mode {
                let report =
                    render_glb_png(Path::new(glb_path), Path::new(&parsed["--output"]), &opts)?;
                Ok(Some(
                    serde_json::to_value(report).map_err(|e| e.to_string())?,
                ))
            } else {
                preview_glb(Path::new(glb_path), &opts)?;
                Ok(None)
            }
        })();
        match run {
            Ok(Some(v)) => {
                println!("{v}");
                std::process::ExitCode::SUCCESS
            }
            Ok(None) => std::process::ExitCode::SUCCESS,
            Err(e) => {
                println!("{}", serde_json::json!({ "error": e }));
                std::process::ExitCode::from(1)
            }
        }
    }
    #[cfg(not(feature = "preview"))]
    {
        let _ = parsed;
        println!(
            "{}",
            serde_json::json!({"error": "preview support is not enabled; build with --features preview"})
        );
        std::process::ExitCode::from(1)
    }
}

fn main() -> std::process::ExitCode {
    let arguments: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|argument| argument.into_string())
        .collect();
    let arguments = match arguments {
        Ok(arguments) => arguments,
        Err(argument) => return unknown(&format!("{argument:?} is not UTF-8")),
    };
    if arguments
        .first()
        .is_some_and(|a| a == "--help" || a == "help")
    {
        return command_line::print(&format!("{}\n", commands()));
    }
    if let Some(exit) = command_line::run(&arguments) {
        return exit;
    }
    let mut args = arguments.into_iter();
    match args.next().as_deref() {
        Some("material") => {
            return match args.next() {
                Some(action) => material_cli(&action, args),
                None => usage("material action is required"),
            };
        }
        Some("scene") => {
            return match args.next() {
                Some(action) => scene_cli(&action, args),
                None => usage("scene action is required"),
            };
        }
        Some("parity") => {
            return match args.next() {
                Some(action) => parity_cli(&action, args),
                None => usage("parity action is required"),
            };
        }
        Some("usd") => {
            return match args.next() {
                Some(action) => usd_cli(&action, args),
                None => usage("usd export: the action is missing"),
            };
        }
        Some("mcp") => return scene_cli("mcp", args),
        Some("preview") => return scene_cli("preview", args),
        Some("render") => return scene_cli("render", args),
        Some("render-glb") => return glb_cli(true, args),
        Some("preview-glb") => return glb_cli(false, args),
        Some("baseline") if args.next().as_deref() == Some("check") => {}
        Some(command @ "baseline") => return usage(&format!("unknown command: {command}")),
        Some(command) => return unknown(&format!("unknown command: {command}")),
        None => return unknown("command is required"),
    }
    let mut root = PathBuf::from(".");
    let mut strict = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => match args.next() {
                Some(path) => root = path.into(),
                None => {
                    eprintln!("--root requires a path");
                    return std::process::ExitCode::from(64);
                }
            },
            "--strict" => strict = true,
            _ => {
                eprintln!("Unknown argument: {arg}");
                return std::process::ExitCode::from(64);
            }
        }
    }
    match formora::baseline::check(&root) {
        Ok(report) => {
            let exit = if !report.structurally_valid {
                1
            } else if strict && !report.baseline_ready {
                2
            } else {
                0
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&report).expect("report is serializable")
            );
            std::process::ExitCode::from(exit)
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({"structurally_valid":false,"baseline_ready":false,"product_acceptance":"unrun","error":error})
            );
            std::process::ExitCode::from(1)
        }
    }
}

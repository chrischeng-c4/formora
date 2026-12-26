//! Native legacy JSON commands (`scene serve`) and the registry-driven MCP stdio server.
use crate::call::{Completed, Options};
use crate::error::{Code, Error, did_you_mean, quoted};
use crate::operation::{Project, Registry};
use crate::project;
use crate::scene::Scene;
use crate::session::{ApplyRequest, InspectRequest, Session, UndoRequest};
use formora_render::operations::{
    ContactSheetBytesRequest, ImageBytesRequest, RenderedBytes, render_contact_sheet_bytes,
    render_image_bytes,
};
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, Read, Write};
use std::path::Path;

const MAX_MESSAGE: usize = 16 * 1024 * 1024;
const DEFAULT_MCP_RENDER_SIDE: u32 = 768;
const MAX_MCP_RENDER_SIDE: u32 = 2048;
const MAX_MCP_PNG_BYTES: usize = 8 * 1024 * 1024;

const TOOL_NAMES: [&str; 6] = [
    "ops_search",
    "ops_describe",
    "ops_run",
    "ops_batch",
    "project_query",
    "render",
];

// ---- Legacy `scene serve` dispatch ----

pub fn dispatch(session: &mut Session, name: &str, arguments: Value) -> Result<Value, String> {
    fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
        serde_json::from_value(value).map_err(|e| e.to_string())
    }
    match name {
        "material_project_schema" => {
            parse::<crate::model_package::SchemaRequest>(arguments)?;
            Ok(crate::material_project::schemas())
        }
        "material_inspect" => {
            serde_json::to_value(crate::material_project::inspect(parse::<
                crate::material_project::InspectRequest,
            >(arguments)?))
            .map_err(|e| e.to_string())
        }
        "material_sample" => {
            serde_json::to_value(crate::material_project::sample(parse::<
                crate::material_project::SampleRequest,
            >(arguments)?))
            .map_err(|e| e.to_string())
        }
        "material_import" => {
            serde_json::to_value(crate::material_project::import(parse::<
                crate::material_project::ImportRequest,
            >(arguments)?))
            .map_err(|e| e.to_string())
        }
        "model_package_schema" => {
            parse::<crate::model_package::SchemaRequest>(arguments)?;
            Ok(crate::model_package::schemas())
        }
        "model_import" => serde_json::to_value(crate::model_package::import(parse::<
            crate::model_package::ImportRequest,
        >(arguments)?))
        .map_err(|e| e.to_string()),
        "usd_export" => Ok(crate::usd::export(
            session.scene(),
            session.path(),
            &parse::<crate::usd::ExportRequest>(arguments)?,
        )),
        "scene_diagnose" => Ok(crate::headless::diagnose(
            session.scene(),
            &parse::<crate::headless::DiagnoseRequest>(arguments)?,
        )),
        "scene_inspect" => session
            .inspect(parse::<InspectRequest>(arguments)?)
            .map_err(|e| e.to_string()),
        "scene_apply" => session
            .apply_reply(parse::<ApplyRequest>(arguments)?)
            .map(|reply| json!(reply))
            .map_err(|e| e.to_string()),
        "scene_undo" => session
            .undo(parse::<UndoRequest>(arguments)?)
            .map(|revision| json!({"revision":revision}))
            .map_err(|e| e.to_string()),
        _ => Err(format!("unknown tool: {name}")),
    }
}

// ---- Registry-generated 6 fixed MCP tools ----

fn strip_unused_meta(mut schema: Value) -> Value {
    let has_ref = contains_ref(&schema);
    if let Some(obj) = schema.as_object_mut() {
        obj.remove("$schema");
        obj.remove("title");
        if obj.contains_key("$defs") && !has_ref {
            obj.remove("$defs");
        }
    }
    schema
}

fn contains_ref(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.contains_key("$ref") || map.values().any(contains_ref),
        Value::Array(items) => items.iter().any(contains_ref),
        _ => false,
    }
}

fn add_call_options(mut schema: Value, with_dry_run: bool) -> Value {
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        if with_dry_run {
            props.insert(
                "dry_run".into(),
                json!({"type":"boolean","default":false,"description":"Report changes without saving."}),
            );
        }
        props.insert(
            "expect_revision".into(),
            json!({"type":"integer","minimum":0,"description":"Fail with revision.conflict if revision differs."}),
        );
    }
    schema
}

fn build_render_schema(registry: &Registry) -> Value {
    let sheet = registry
        .find("render.contact_sheet")
        .expect("render.contact_sheet is registered")
        .input_schema();
    let image = registry
        .find("render.image")
        .expect("render.image is registered")
        .input_schema();
    let mut props = Map::new();
    for key in ["views", "passes", "engine"] {
        if let Some(val) = sheet["properties"].get(key) {
            props.insert(key.into(), val.clone());
        }
    }
    if let Some(view) = image["properties"].get("view") {
        props.insert("view".into(), view.clone());
    }
    for key in ["width", "height"] {
        let mut p = image["properties"][key].clone();
        if let Some(obj) = p.as_object_mut() {
            obj.insert("minimum".into(), json!(16));
            obj.insert("maximum".into(), json!(MAX_MCP_RENDER_SIDE));
            obj.insert("default".into(), json!(DEFAULT_MCP_RENDER_SIDE));
            obj.insert(
                "description".into(),
                json!("Pixels, 16..=2048 (default 768)."),
            );
        }
        props.insert(key.into(), p);
    }
    let mut cell = sheet["properties"]["cell_size"].clone();
    if let Some(obj) = cell.as_object_mut() {
        obj.insert("minimum".into(), json!(16));
        obj.insert("maximum".into(), json!(MAX_MCP_RENDER_SIDE));
        obj.remove("default");
        obj.insert(
            "description".into(),
            json!("Cell size in pixels, 16..=2048; total width/height <= 2048."),
        );
    }
    props.insert("cell_size".into(), cell);
    // Keep any shared definitions referenced by passes/engine.
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": props,
    });
    if let Some(defs) = sheet.get("$defs") {
        let mut merged = defs.as_object().cloned().unwrap_or_default();
        if let Some(img_defs) = image.get("$defs").and_then(Value::as_object) {
            for (k, v) in img_defs {
                merged.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        schema["$defs"] = Value::Object(merged);
    }
    strip_unused_meta(schema)
}

/// Generates the 6 fixed MCP tools from the operation registry.
pub fn tools() -> Value {
    let registry = crate::operations::registry().expect("registry is valid");
    let ops_list = registry.find("ops.list").expect("ops.list is registered");
    let ops_describe = registry
        .find("ops.describe")
        .expect("ops.describe is registered");
    let batch_run = registry.find("batch.run").expect("batch.run is registered");
    let scene_query = registry
        .find("scene.query")
        .expect("scene.query is registered");
    let render_sheet = registry
        .find("render.contact_sheet")
        .expect("render.contact_sheet is registered");
    json!([
        {
            "name": "ops_search",
            "description": ops_list.summary(),
            "inputSchema": strip_unused_meta(ops_list.input_schema()),
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "ops_describe",
            "description": ops_describe.summary(),
            "inputSchema": strip_unused_meta(ops_describe.input_schema()),
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "ops_run",
            "description": "Run any registered operation with optional dry_run and expect_revision",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["operation"],
                "properties": {
                    "operation": {"type": "string", "description": "Operation name from ops_search."},
                    "input": {"type": "object", "default": {}, "description": "Operation input matching ops_describe."},
                    "dry_run": {"type": "boolean", "default": false, "description": "Report changes without saving."},
                    "expect_revision": {"type": "integer", "minimum": 0, "description": "Fail with revision.conflict if revision differs."}
                }
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true}
        },
        {
            "name": "ops_batch",
            "description": batch_run.summary(),
            "inputSchema": add_call_options(strip_unused_meta(batch_run.input_schema()), true),
            "annotations": {"readOnlyHint": false, "destructiveHint": true}
        },
        {
            "name": "project_query",
            "description": scene_query.summary(),
            "inputSchema": add_call_options(strip_unused_meta(scene_query.input_schema()), false),
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "render",
            "description": format!(
                "{} and return PNG image content (default 768, max 2048/side, max 8 MiB PNG)",
                render_sheet.summary()
            ),
            "inputSchema": build_render_schema(&registry),
            "annotations": {"readOnlyHint": true}
        }
    ])
}

// ---- Tool execution helpers ----

fn envelope(operation: &str, dry_run: bool, outcome: Result<Completed, Error>) -> (Value, bool) {
    match outcome {
        Ok(completed) => {
            let mut document = json!({
                "ok": true,
                "operation": operation,
                "result": completed.result,
                "warnings": completed.warnings
            });
            if let Some(revision) = completed.revision {
                document["revision"] = json!(revision);
            }
            if let Some(changes) = completed.changes {
                document["changes"] = changes;
            }
            if dry_run {
                document["dry_run"] = json!(true);
            }
            // Check ops returning ok: true with result.passed == false are NOT MCP errors.
            (document, false)
        }
        Err(error) => (
            json!({"ok": false, "operation": operation, "error": error}),
            true,
        ),
    }
}

fn tool_json_reply(doc: Value, is_error: bool) -> Value {
    json!({
        "content": [{"type": "text", "text": doc.to_string()}],
        "structuredContent": doc,
        "isError": is_error
    })
}

fn tool_err(operation: &str, error: Error) -> Value {
    let (doc, _) = envelope(operation, false, Err(error));
    tool_json_reply(doc, true)
}

fn extract_options(map: &mut Map<String, Value>, allow_dry_run: bool) -> Result<Options, Error> {
    let dry_run = if allow_dry_run {
        match map.remove("dry_run") {
            None => false,
            Some(Value::Bool(b)) => b,
            Some(_) => {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/dry_run",
                    "dry_run must be a boolean",
                ));
            }
        }
    } else {
        false
    };
    let expect_revision = match map.remove("expect_revision") {
        None => None,
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) => Some(v),
            None => {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/expect_revision",
                    "expect_revision must be a non-negative integer",
                ));
            }
        },
        Some(_) => {
            return Err(Error::new(
                Code::InputInvalid,
                "/expect_revision",
                "expect_revision must be a non-negative integer",
            ));
        }
    };
    Ok(Options {
        dry_run,
        expect_revision,
    })
}

fn run_ops_run(
    arguments: Value,
    execute: impl FnOnce(&str, Value, Options) -> Result<Completed, Error>,
) -> Value {
    let Value::Object(mut map) = arguments else {
        return tool_err(
            "ops_run",
            Error::new(Code::InputInvalid, "", "arguments must be an object"),
        );
    };
    for key in map.keys() {
        if !["operation", "input", "dry_run", "expect_revision"].contains(&key.as_str()) {
            let hint = did_you_mean(key, ["operation", "input", "dry_run", "expect_revision"]);
            return tool_err(
                "ops_run",
                Error::new(
                    Code::InputUnknownField,
                    format!("/{key}"),
                    format!("unknown field {}", quoted(key)),
                )
                .hint(hint),
            );
        }
    }
    let Some(Value::String(op_name)) = map.remove("operation") else {
        return tool_err(
            "ops_run",
            Error::new(
                Code::InputInvalid,
                "/operation",
                "operation must be a string",
            ),
        );
    };
    let input = map.remove("input").unwrap_or_else(|| json!({}));
    let options = match extract_options(&mut map, true) {
        Ok(o) => o,
        Err(e) => return tool_err(&op_name, e),
    };
    let outcome = execute(&op_name, input, options);
    let (doc, is_error) = envelope(&op_name, options.dry_run, outcome);
    tool_json_reply(doc, is_error)
}

fn run_with_options(
    op_name: &str,
    arguments: Value,
    allow_dry_run: bool,
    execute: impl FnOnce(Value, Options) -> Result<Completed, Error>,
) -> Value {
    let Value::Object(mut map) = arguments else {
        return tool_err(
            op_name,
            Error::new(Code::InputInvalid, "", "arguments must be an object"),
        );
    };
    let options = match extract_options(&mut map, allow_dry_run) {
        Ok(o) => o,
        Err(e) => return tool_err(op_name, e),
    };
    let outcome = execute(Value::Object(map), options);
    let (doc, is_error) = envelope(op_name, options.dry_run, outcome);
    tool_json_reply(doc, is_error)
}

enum RenderPlan {
    Image(ImageBytesRequest),
    Sheet(ContactSheetBytesRequest),
}

fn plan_render(arguments: Value) -> Result<(&'static str, RenderPlan), (&'static str, Error)> {
    const ALLOWED: [&str; 7] = [
        "view",
        "views",
        "passes",
        "engine",
        "width",
        "height",
        "cell_size",
    ];
    let Value::Object(map) = arguments else {
        return Err((
            "render.contact_sheet",
            Error::new(Code::InputInvalid, "", "arguments must be an object"),
        ));
    };
    for key in map.keys() {
        if !ALLOWED.contains(&key.as_str()) {
            let hint = did_you_mean(key, ALLOWED);
            return Err((
                "render.contact_sheet",
                Error::new(
                    Code::InputUnknownField,
                    format!("/{key}"),
                    format!("unknown field {}", quoted(key)),
                )
                .hint(hint),
            ));
        }
    }
    let has_view = map.contains_key("view");
    let has_views = map.contains_key("views");
    if has_view && has_views {
        return Err((
            "render.contact_sheet",
            Error::new(
                Code::InputInvalid,
                "/view",
                "give either view or views, not both",
            ),
        ));
    }
    if map.contains_key("cell_size") && (map.contains_key("width") || map.contains_key("height")) {
        return Err((
            "render.contact_sheet",
            Error::new(
                Code::InputInvalid,
                "/cell_size",
                "give either cell_size or width/height, not both",
            ),
        ));
    }
    if has_view {
        let req: ImageBytesRequest = serde_json::from_value(Value::Object(map)).map_err(|e| {
            (
                "render.image",
                Error::new(Code::InputInvalid, "", e.to_string()),
            )
        })?;
        return Ok(("render.image", RenderPlan::Image(req)));
    }
    // Contact sheet path (default when neither view nor views is provided).
    let mut sheet_map = map;
    let width = sheet_map.remove("width");
    let height = sheet_map.remove("height");
    if width.is_some() || height.is_some() {
        let parse_side = |val: Option<Value>,
                          path: &'static str|
         -> Result<Option<u32>, (&'static str, Error)> {
            match val {
                None => Ok(None),
                Some(v) => v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .map(Some)
                    .ok_or_else(|| {
                        (
                            "render.contact_sheet",
                            Error::new(
                                Code::InputInvalid,
                                path,
                                format!("{} must be a non-negative integer", &path[1..]),
                            ),
                        )
                    }),
            }
        };
        let w = parse_side(width, "/width")?;
        let h = parse_side(height, "/height")?;
        let views_len = sheet_map
            .get("views")
            .and_then(Value::as_array)
            .map_or(4, Vec::len);
        if views_len == 1 {
            let mut img_map = Map::new();
            if let Some(first) = sheet_map
                .get("views")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .cloned()
            {
                img_map.insert("view".into(), first);
            }
            if let Some(p) = sheet_map.remove("passes") {
                img_map.insert("passes".into(), p);
            }
            if let Some(e) = sheet_map.remove("engine") {
                img_map.insert("engine".into(), e);
            }
            if let Some(wv) = w {
                img_map.insert("width".into(), json!(wv));
            }
            if let Some(hv) = h {
                img_map.insert("height".into(), json!(hv));
            }
            let req: ImageBytesRequest =
                serde_json::from_value(Value::Object(img_map)).map_err(|e| {
                    (
                        "render.image",
                        Error::new(Code::InputInvalid, "", e.to_string()),
                    )
                })?;
            return Ok(("render.image", RenderPlan::Image(req)));
        }
        let side = match (w, h) {
            (Some(wv), Some(hv)) if wv == hv => wv,
            (Some(wv), None) => wv,
            (None, Some(hv)) => hv,
            _ => {
                return Err((
                    "render.contact_sheet",
                    Error::new(
                        Code::InputInvalid,
                        "/width",
                        "contact sheet width and height must be equal integers",
                    ),
                ));
            }
        };
        let mut cols = 1u32;
        while cols * cols < (views_len.max(1) as u32) {
            cols += 1;
        }
        let rows = (views_len.max(1) as u32).div_ceil(cols);
        let grid = cols.max(rows);
        if side % grid != 0 {
            return Err((
                "render.contact_sheet",
                Error::new(
                    Code::InputInvalid,
                    "/width",
                    format!("width {side} must be divisible by grid size {grid}"),
                ),
            ));
        }
        sheet_map.insert("cell_size".into(), json!(side / grid));
    }
    let req: ContactSheetBytesRequest =
        serde_json::from_value(Value::Object(sheet_map)).map_err(|e| {
            (
                "render.contact_sheet",
                Error::new(Code::InputInvalid, "", e.to_string()),
            )
        })?;
    Ok(("render.contact_sheet", RenderPlan::Sheet(req)))
}

fn render_with_scene(
    registry: &Registry,
    scene: &Scene,
    plan: &RenderPlan,
) -> Result<RenderedBytes, Error> {
    match plan {
        RenderPlan::Image(req) => render_image_bytes(
            registry,
            scene,
            req,
            DEFAULT_MCP_RENDER_SIDE,
            MAX_MCP_RENDER_SIDE,
        ),
        RenderPlan::Sheet(req) => render_contact_sheet_bytes(
            registry,
            scene,
            req,
            DEFAULT_MCP_RENDER_SIDE,
            MAX_MCP_RENDER_SIDE,
        ),
    }
}

fn finish_render(
    op_name: &str,
    revision: u64,
    rendered: RenderedBytes,
    max_png_bytes: usize,
) -> Value {
    if rendered.png.len() > max_png_bytes {
        return tool_err(
            op_name,
            Error::new(
                Code::LimitExceeded,
                "",
                format!(
                    "encoded PNG is {} bytes and the MCP limit is {max_png_bytes} bytes",
                    rendered.png.len()
                ),
            )
            .hint("reduce width, height, or cell_size"),
        );
    }
    let data = encode_base64(&rendered.png);
    let doc = json!({
        "ok": true,
        "operation": op_name,
        "revision": revision,
        "changes": {},
        "result": rendered.summary,
        "warnings": []
    });
    json!({
        "content": [
            {"type": "image", "data": data, "mimeType": "image/png"},
            {"type": "text", "text": doc.to_string()}
        ],
        "structuredContent": doc,
        "isError": false
    })
}

/// Renders a project folder to MCP image content with a configurable PNG byte limit.
pub fn render_mcp_with_limit(
    registry: &Registry,
    project_path: &Path,
    arguments: Value,
    max_png_bytes: usize,
) -> Value {
    let (op_name, plan) = match plan_render(arguments) {
        Ok(p) => p,
        Err((op, err)) => return tool_err(op, err),
    };
    match project::read(project_path, |scene| {
        render_with_scene(registry, scene, &plan)
    }) {
        Ok((revision, rendered)) => finish_render(op_name, revision, rendered, max_png_bytes),
        Err(err) => tool_err(op_name, err),
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

// ---- Wire framing ----

fn read_message(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let count = Read::by_ref(reader)
        .take((MAX_MESSAGE + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if count == 0 {
        return Ok(None);
    }
    if count > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message exceeds 16 MiB",
        ));
    }
    Ok(Some(bytes))
}

fn write_message(writer: &mut impl Write, message: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, message)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

pub fn native_serve(
    session: &mut Session,
    mut reader: impl BufRead,
    mut writer: impl Write,
) -> io::Result<()> {
    while let Some(bytes) = read_message(&mut reader)? {
        let response = match crate::json::value_from_slice(&bytes) {
            Ok(request) => {
                let id = request.get("id").cloned().unwrap_or(Value::Null);
                let result = match (
                    request.get("name").and_then(Value::as_str),
                    request.get("arguments"),
                ) {
                    (Some(name), Some(arguments)) => dispatch(session, name, arguments.clone()),
                    _ => Err("request needs name and arguments".into()),
                };
                match result {
                    Ok(result) => json!({"id":id,"ok":true,"result":result}),
                    Err(error) => json!({"id":id,"ok":false,"error":error}),
                }
            }
            Err(error) => json!({"id":null,"ok":false,"error":error.to_string()}),
        };
        write_message(&mut writer, &response)?;
    }
    Ok(())
}

// ---- MCP server ----

#[derive(PartialEq, Eq)]
enum Phase {
    New,
    AwaitInitialized,
    Ready,
}

pub struct McpServer {
    phase: Phase,
    registry: Registry,
}

impl Default for McpServer {
    fn default() -> Self {
        Self {
            phase: Phase::New,
            registry: crate::operations::registry().expect("registry is valid"),
        }
    }
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message.into()}})
}

impl McpServer {
    /// Handle one JSON-RPC message against a project folder (no persistent write lock).
    pub fn handle_project(&mut self, project_path: &Path, request: Value) -> Option<Value> {
        self.handle_with(request, |base_registry, name, arguments| {
            let needs_plugins = matches!(
                name,
                "ops_search" | "ops_describe" | "ops_run" | "ops_batch"
            );
            let extended = if needs_plugins {
                let mut reg = crate::operations::registry().expect("registry is valid");
                let _ = project::read(project_path, |scene| {
                    formora_plugin::register_project_plugins(&mut reg, scene)
                        .map(|_| ())
                        .map_err(|e| Error::new(Code::SceneInvalid, "", e.to_string()))
                });
                Some(reg)
            } else {
                None
            };
            let registry = extended.as_ref().unwrap_or(base_registry);
            match name {
                "ops_search" => {
                    let (doc, is_error) = envelope(
                        "ops.list",
                        false,
                        project::call(registry, "ops.list", arguments, None, Options::default()),
                    );
                    tool_json_reply(doc, is_error)
                }
                "ops_describe" => {
                    let (doc, is_error) = envelope(
                        "ops.describe",
                        false,
                        project::call(
                            registry,
                            "ops.describe",
                            arguments,
                            None,
                            Options::default(),
                        ),
                    );
                    tool_json_reply(doc, is_error)
                }
                "ops_run" => run_ops_run(arguments, |op, input, opts| {
                    project::call(registry, op, input, Some(project_path), opts)
                }),
                "ops_batch" => run_with_options("batch.run", arguments, true, |input, opts| {
                    project::call(registry, "batch.run", input, Some(project_path), opts)
                }),
                "project_query" => {
                    run_with_options("scene.query", arguments, false, |input, opts| {
                        project::call(registry, "scene.query", input, Some(project_path), opts)
                    })
                }
                "render" => {
                    render_mcp_with_limit(registry, project_path, arguments, MAX_MCP_PNG_BYTES)
                }
                _ => unreachable!("tool name was validated"),
            }
        })
    }

    /// Handle one JSON-RPC message against a legacy single-file `Session`.
    pub fn handle(&mut self, session: &mut Session, request: Value) -> Option<Value> {
        self.handle_with(request, |registry, name, arguments| {
            let call_session = |op: &str,
                                input: Value,
                                opts: Options|
             -> Result<Completed, Error> {
                let operation = registry.find(op)?;
                if operation.effect() == crate::operation::Effect::Edit {
                    return Err(Error::new(
                        Code::InputUnsupported,
                        "",
                        "edits require --project FOLDER",
                    )
                    .hint("migrate with formora project migrate --file FILE --project FOLDER"));
                }
                registry.call(op, input, Some(Project::of(session.scene())), opts)
            };
            match name {
                "ops_search" => {
                    let (doc, is_error) = envelope(
                        "ops.list",
                        false,
                        registry.call("ops.list", arguments, None, Options::default()),
                    );
                    tool_json_reply(doc, is_error)
                }
                "ops_describe" => {
                    let (doc, is_error) = envelope(
                        "ops.describe",
                        false,
                        registry.call("ops.describe", arguments, None, Options::default()),
                    );
                    tool_json_reply(doc, is_error)
                }
                "ops_run" => run_ops_run(arguments, call_session),
                "ops_batch" => run_with_options("batch.run", arguments, true, |input, opts| {
                    call_session("batch.run", input, opts)
                }),
                "project_query" => {
                    run_with_options("scene.query", arguments, false, |input, opts| {
                        call_session("scene.query", input, opts)
                    })
                }
                "render" => match plan_render(arguments) {
                    Ok((op_name, plan)) => {
                        match render_with_scene(registry, session.scene(), &plan) {
                            Ok(rendered) => finish_render(
                                op_name,
                                session.scene().revision,
                                rendered,
                                MAX_MCP_PNG_BYTES,
                            ),
                            Err(err) => tool_err(op_name, err),
                        }
                    }
                    Err((op_name, err)) => tool_err(op_name, err),
                },
                _ => unreachable!("tool name was validated"),
            }
        })
    }

    fn handle_with(
        &mut self,
        request: Value,
        call_tool: impl FnOnce(&Registry, &str, Value) -> Value,
    ) -> Option<Value> {
        if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || !request.get("method").is_some_and(Value::is_string)
        {
            return Some(rpc_error(Value::Null, -32600, "invalid JSON-RPC request"));
        }
        let method = request["method"].as_str().expect("method was checked");
        let Some(id) = request.get("id").cloned() else {
            if method == "notifications/initialized" && self.phase == Phase::AwaitInitialized {
                self.phase = Phase::Ready;
            }
            // Notifications never execute request-only mutation methods.
            return None;
        };
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Some(rpc_error(
                Value::Null,
                -32600,
                "request ID must be a string or integer",
            ));
        }
        if let Some(params) = request.get("params") {
            if !params.is_object() {
                return Some(rpc_error(id, -32602, "params must be an object"));
            }
        }
        if method == "ping" {
            return Some(json!({"jsonrpc":"2.0","id":id,"result":{}}));
        }
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        if method == "initialize" {
            if self.phase != Phase::New {
                return Some(rpc_error(id, -32600, "connection is already initialized"));
            }
            let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) else {
                return Some(rpc_error(id, -32602, "protocolVersion is required"));
            };
            if !params.get("capabilities").is_some_and(Value::is_object)
                || !params
                    .get("clientInfo")
                    .and_then(|c| c.get("name"))
                    .is_some_and(Value::is_string)
                || !params
                    .get("clientInfo")
                    .and_then(|c| c.get("version"))
                    .is_some_and(Value::is_string)
            {
                return Some(rpc_error(
                    id,
                    -32602,
                    "capabilities and clientInfo are required",
                ));
            }
            let version = match requested {
                "2025-11-25" | "2025-06-18" | "2025-03-26" => requested,
                _ => "2025-11-25",
            };
            self.phase = Phase::AwaitInitialized;
            return Some(
                json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"formora","version":env!("CARGO_PKG_VERSION")},"instructions":"Use ops_search and ops_describe to discover operations, ops_run or ops_batch to execute them, project_query to inspect entities, and render to view images."}}),
            );
        }
        if self.phase != Phase::Ready {
            return Some(rpc_error(
                id,
                -32600,
                "initialize and notifications/initialized are required",
            ));
        }
        let result = match method {
            "tools/list" => {
                if params.get("cursor").is_some() {
                    return Some(rpc_error(id, -32602, "unknown pagination cursor"));
                }
                json!({"tools": tools()})
            }
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(rpc_error(id, -32602, "tool name is required"));
                };
                if !TOOL_NAMES.contains(&name) {
                    return Some(rpc_error(id, -32602, "unknown tool"));
                }
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                call_tool(&self.registry, name, arguments)
            }
            _ => return Some(rpc_error(id, -32601, "method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

/// Serve MCP over stdio against a project folder without holding a persistent lock.
pub fn mcp_serve_project(
    project_path: &Path,
    mut reader: impl BufRead,
    mut writer: impl Write,
) -> io::Result<()> {
    let mut server = McpServer::default();
    mcp_loop(&mut reader, &mut writer, |request| {
        server.handle_project(project_path, request)
    })
}

pub fn mcp_serve(
    session: &mut Session,
    mut reader: impl BufRead,
    mut writer: impl Write,
) -> io::Result<()> {
    let mut server = McpServer::default();
    mcp_loop(&mut reader, &mut writer, |request| {
        server.handle(session, request)
    })
}

pub fn mcp_serve_shared(
    session: std::sync::Arc<std::sync::Mutex<Session>>,
    mut reader: impl BufRead,
    mut writer: impl Write,
) -> io::Result<()> {
    let mut server = McpServer::default();
    mcp_loop(&mut reader, &mut writer, |request| match session.lock() {
        Ok(mut session) => server.handle(&mut session, request),
        Err(_) => Some(rpc_error(
            request.get("id").cloned().unwrap_or(Value::Null),
            -32603,
            "scene session is unavailable",
        )),
    })
}

fn mcp_loop(
    mut reader: impl BufRead,
    mut writer: impl Write,
    mut handle: impl FnMut(Value) -> Option<Value>,
) -> io::Result<()> {
    while let Some(bytes) = read_message(&mut reader)? {
        let response = match crate::json::value_from_slice(&bytes) {
            Ok(request) => handle(request),
            Err(error) => Some(rpc_error(Value::Null, -32700, error.to_string())),
        };
        if let Some(message) = response {
            write_message(&mut writer, &message)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_plan_is_reusable_across_retries() {
        let registry = crate::operations::registry().unwrap();
        let outcome = registry
            .run(
                "scene.create",
                json!({"id": "cube", "kind": "cube"}),
                Some(Project::of(&Scene::default())),
            )
            .unwrap();
        let scene = outcome.scene.unwrap();

        for args in [
            json!({"view": "front", "width": 32, "height": 32, "engine": "cpu"}),
            json!({"views": ["front", "iso"], "cell_size": 32, "engine": "cpu"}),
        ] {
            let (_, plan) = plan_render(args).unwrap();
            let first = render_with_scene(&registry, &scene, &plan).unwrap();
            let second = render_with_scene(&registry, &scene, &plan).unwrap();
            assert_eq!(first.png, second.png);
        }
    }
}

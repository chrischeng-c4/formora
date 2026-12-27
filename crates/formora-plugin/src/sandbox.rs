//! Sandboxed `wasmi` runtime enforcing ABI v1, zero imports, fuel, memory, and output limits.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::plugin::{
    MAX_PLUGIN_FUEL, MAX_PLUGIN_MEMORY_BYTES, MAX_PLUGIN_MEMORY_PAGES, MAX_PLUGIN_OPERATIONS,
    MAX_PLUGIN_OUTPUT_BYTES, MAX_PLUGIN_WASM_BYTES,
};
use formora_core::schema;
use serde::Deserialize;
use serde_json::{Value, json};
use wasmi::core::{LimiterError, ResourceLimiter, TrapCode, ValType};
use wasmi::{Config, Engine, ExternType, Linker, Module, Store};

const WASM_MAGIC: &[u8; 4] = b"\0asm";
const MAX_TABLE_ELEMENTS: usize = 10_000;

/// Metadata reported by validating a plugin `.wasm` binary without executing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleInspection {
    pub size_bytes: usize,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
}

/// One built-in operation emitted by a plugin invocation.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginEmittedOp {
    pub operation: String,
    #[serde(default = "default_object")]
    pub input: Value,
}

/// Envelope returned from the plugin's `run(ptr, len) -> i64` ABI v1 export.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginResponse {
    #[serde(default)]
    pub operations: Vec<PluginEmittedOp>,
    #[serde(default = "default_object")]
    pub result: Value,
}

fn default_object() -> Value {
    json!({})
}

/// Creates a deterministic `wasmi` engine with fuel metering enabled.
pub fn make_engine() -> Engine {
    let mut config = Config::default();
    config.consume_fuel(true);
    Engine::new(&config)
}

#[derive(Default)]
struct SandboxState {
    memory_limit_hit: bool,
}

impl ResourceLimiter for SandboxState {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        if desired > MAX_PLUGIN_MEMORY_BYTES {
            self.memory_limit_hit = true;
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        if desired > MAX_TABLE_ELEMENTS {
            return Err(LimiterError::ResourceLimiterDeniedAllocation);
        }
        Ok(true)
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        1
    }

    fn memories(&self) -> usize {
        1
    }
}

fn validate_module_inner(engine: &Engine, wasm_bytes: &[u8]) -> Result<(Module, ModuleInspection)> {
    if wasm_bytes.len() > MAX_PLUGIN_WASM_BYTES {
        return Err(Error::new(
            Code::PluginTooLarge,
            "/file",
            format!(
                "plugin WASM size {} bytes exceeds limit of {MAX_PLUGIN_WASM_BYTES} bytes (16 MiB)",
                wasm_bytes.len()
            ),
        ));
    }
    if !wasm_bytes.starts_with(WASM_MAGIC) {
        return Err(Error::new(
            Code::PluginInvalidModule,
            "/file",
            "invalid WASM module: missing WebAssembly magic header",
        ));
    }
    let module = Module::new(engine, wasm_bytes).map_err(|e| {
        Error::new(
            Code::PluginInvalidModule,
            "/file",
            format!("malformed WASM module: {e}"),
        )
    })?;

    // Zero imports permitted: no filesystem, network, clock, WASI, or host functions.
    let mut imports = Vec::new();
    for import in module.imports() {
        let full = format!("{}.{}", import.module(), import.name());
        imports.push(full);
    }
    imports.sort();
    if let Some(first) = imports.first() {
        return Err(Error::new(
            Code::PluginForbiddenImport,
            "/file",
            format!(
                "plugin module imports forbidden function {first:?}; plugins must have zero imports"
            ),
        )
        .hint("remove all host, WASI, filesystem, network, and clock imports"));
    }

    let mut has_memory = false;
    let mut has_alloc = false;
    let mut has_run = false;
    let mut exports = Vec::new();

    for export in module.exports() {
        let name = export.name().to_owned();
        match (name.as_str(), export.ty()) {
            ("memory", ExternType::Memory(mem_ty)) => {
                if mem_ty.minimum() > MAX_PLUGIN_MEMORY_PAGES {
                    return Err(Error::new(
                        Code::PluginMemoryLimit,
                        "/file",
                        format!(
                            "exported memory minimum {} pages exceeds limit of {MAX_PLUGIN_MEMORY_PAGES} pages (256 MiB)",
                            mem_ty.minimum()
                        ),
                    ));
                }
                has_memory = true;
            }
            ("memory", _) => {
                return Err(Error::new(
                    Code::PluginInvalidModule,
                    "/file",
                    "export \"memory\" must be a linear memory",
                ));
            }
            ("alloc", ExternType::Func(ft))
                if ft.params() == [ValType::I32] && ft.results() == [ValType::I32] =>
            {
                has_alloc = true;
            }
            ("alloc", _) => {
                return Err(Error::new(
                    Code::PluginInvalidModule,
                    "/file",
                    "export \"alloc\" must have signature (i32) -> (i32)",
                ));
            }
            ("run", ExternType::Func(ft))
                if ft.params() == [ValType::I32, ValType::I32]
                    && ft.results() == [ValType::I64] =>
            {
                has_run = true;
            }
            ("run", _) => {
                return Err(Error::new(
                    Code::PluginInvalidModule,
                    "/file",
                    "export \"run\" must have signature (i32, i32) -> (i64)",
                ));
            }
            (_, ExternType::Memory(mem_ty)) => {
                if mem_ty.minimum() > MAX_PLUGIN_MEMORY_PAGES {
                    return Err(Error::new(
                        Code::PluginMemoryLimit,
                        "/file",
                        format!(
                            "exported memory {name:?} minimum {} pages exceeds limit of {MAX_PLUGIN_MEMORY_PAGES} pages (256 MiB)",
                            mem_ty.minimum()
                        ),
                    ));
                }
            }
            _ => {}
        }
        exports.push(name);
    }
    exports.sort();

    if !has_memory {
        return Err(Error::new(
            Code::PluginInvalidModule,
            "/file",
            "plugin module must export linear memory \"memory\"",
        ));
    }
    if !has_alloc {
        return Err(Error::new(
            Code::PluginInvalidModule,
            "/file",
            "plugin module must export function \"alloc\" (i32) -> (i32)",
        ));
    }
    if !has_run {
        return Err(Error::new(
            Code::PluginInvalidModule,
            "/file",
            "plugin module must export function \"run\" (i32, i32) -> (i64)",
        ));
    }

    // Non-executing instantiation enforces limits on private (unexported) memories and tables too.
    let linker: Linker<SandboxState> = Linker::new(engine);
    let mut store = Store::new(engine, SandboxState::default());
    store.limiter(|s| s);
    let _ = store.set_fuel(0);
    if let Err(err) = linker.instantiate(&mut store, &module) {
        let code = if store.data().memory_limit_hit {
            Code::PluginMemoryLimit
        } else {
            Code::PluginInvalidModule
        };
        return Err(Error::new(
            code,
            "/file",
            format!("plugin module exceeds sandbox resource limits: {err}"),
        ));
    }

    Ok((
        module,
        ModuleInspection {
            size_bytes: wasm_bytes.len(),
            imports,
            exports,
        },
    ))
}

/// Validates a plugin `.wasm` binary without executing it.
pub fn inspect_module_bytes(wasm_bytes: &[u8]) -> Result<ModuleInspection> {
    let engine = make_engine();
    let (_, inspection) = validate_module_inner(&engine, wasm_bytes)?;
    Ok(inspection)
}

fn classify_error(
    plugin_id: &str,
    verb: &str,
    store: &Store<SandboxState>,
    err: &wasmi::Error,
) -> Error {
    if store.data().memory_limit_hit {
        return Error::new(
            Code::PluginMemoryLimit,
            "",
            format!("plugin {plugin_id}.{verb} exceeded 256 MiB memory limit: {err}"),
        );
    }
    if err.as_trap_code() == Some(TrapCode::OutOfFuel) {
        return Error::new(
            Code::PluginFuelExhausted,
            "",
            format!("plugin {plugin_id}.{verb} exhausted fuel limit of {MAX_PLUGIN_FUEL}"),
        );
    }
    Error::new(
        Code::PluginTrap,
        "",
        format!("plugin {plugin_id}.{verb} trapped: {err}"),
    )
}

/// Executes a validated ABI v1 plugin invocation in a fresh isolated `wasmi` store.
pub fn execute(
    plugin_id: &str,
    verb: &str,
    wasm_bytes: &[u8],
    input: &Value,
    seed: u64,
    scene: &Value,
    output_schema: &Value,
) -> Result<PluginResponse> {
    let engine = make_engine();
    let (module, _) = validate_module_inner(&engine, wasm_bytes)?;
    let linker: Linker<SandboxState> = Linker::new(&engine);
    let mut store = Store::new(&engine, SandboxState::default());
    store.limiter(|s| s);
    store
        .set_fuel(MAX_PLUGIN_FUEL)
        .map_err(|e| Error::new(Code::PluginTrap, "", e.to_string()))?;

    let pre = linker
        .instantiate(&mut store, &module)
        .map_err(|e| classify_error(plugin_id, verb, &store, &e))?;
    let instance = pre
        .start(&mut store)
        .map_err(|e| classify_error(plugin_id, verb, &store, &e))?;

    let memory = instance.get_memory(&store, "memory").ok_or_else(|| {
        Error::new(
            Code::PluginInvalidModule,
            "",
            "plugin module missing exported \"memory\"",
        )
    })?;
    let alloc = instance
        .get_typed_func::<i32, i32>(&store, "alloc")
        .map_err(|e| Error::new(Code::PluginInvalidModule, "", e.to_string()))?;
    let run = instance
        .get_typed_func::<(i32, i32), i64>(&store, "run")
        .map_err(|e| Error::new(Code::PluginInvalidModule, "", e.to_string()))?;

    let request = json!({
        "verb": verb,
        "input": input,
        "seed": seed,
        "scene": scene,
    });
    let req_bytes = serde_json::to_vec(&request).map_err(|e| {
        Error::new(
            Code::PluginTrap,
            "",
            format!("cannot serialize request: {e}"),
        )
    })?;
    let req_len = i32::try_from(req_bytes.len()).map_err(|_| {
        Error::new(
            Code::PluginTooLarge,
            "",
            "plugin request JSON exceeds 32-bit address space",
        )
    })?;

    let in_ptr_raw = alloc
        .call(&mut store, req_len)
        .map_err(|e| classify_error(plugin_id, verb, &store, &e))?;
    if in_ptr_raw < 0 {
        return Err(Error::new(
            Code::PluginTrap,
            "",
            format!("plugin {plugin_id}.{verb} alloc returned negative pointer {in_ptr_raw}"),
        ));
    }
    let in_ptr = in_ptr_raw as usize;
    let in_end = in_ptr.checked_add(req_bytes.len()).ok_or_else(|| {
        Error::new(
            Code::PluginTrap,
            "",
            format!("plugin {plugin_id}.{verb} input buffer overflowed memory bounds"),
        )
    })?;
    {
        let mem = memory.data_mut(&mut store);
        if in_end > mem.len() {
            return Err(Error::new(
                Code::PluginTrap,
                "",
                format!(
                    "plugin {plugin_id}.{verb} alloc range {in_ptr}..{in_end} exceeds memory size {}",
                    mem.len()
                ),
            ));
        }
        mem[in_ptr..in_end].copy_from_slice(&req_bytes);
    }

    let packed = run
        .call(&mut store, (in_ptr_raw, req_len))
        .map_err(|e| classify_error(plugin_id, verb, &store, &e))?;
    let out_ptr = (packed as u64 & 0xffff_ffff) as usize;
    let out_len = ((packed as u64) >> 32) as usize;

    if out_len > MAX_PLUGIN_OUTPUT_BYTES {
        return Err(Error::new(
            Code::PluginOutputLimit,
            "",
            format!(
                "plugin {plugin_id}.{verb} output length {out_len} bytes exceeds limit of {MAX_PLUGIN_OUTPUT_BYTES} bytes (16 MiB)"
            ),
        ));
    }
    if out_len == 0 {
        return Err(Error::new(
            Code::PluginTrap,
            "",
            format!("plugin {plugin_id}.{verb} returned an empty response"),
        ));
    }
    let out_end = out_ptr.checked_add(out_len).ok_or_else(|| {
        Error::new(
            Code::PluginTrap,
            "",
            format!("plugin {plugin_id}.{verb} output buffer overflowed memory bounds"),
        )
    })?;
    let out_bytes = {
        let mem = memory.data(&store);
        if out_end > mem.len() {
            return Err(Error::new(
                Code::PluginTrap,
                "",
                format!(
                    "plugin {plugin_id}.{verb} output range {out_ptr}..{out_end} exceeds memory size {}",
                    mem.len()
                ),
            ));
        }
        mem[out_ptr..out_end].to_vec()
    };

    let value = formora_core::json::value_from_slice(&out_bytes).map_err(|e| {
        Error::new(
            Code::PluginTrap,
            "",
            format!("plugin {plugin_id}.{verb} returned invalid JSON: {e}"),
        )
    })?;
    let response: PluginResponse = serde_json::from_value(value).map_err(|e| {
        Error::new(
            Code::PluginTrap,
            "",
            format!("plugin {plugin_id}.{verb} returned invalid ABI response: {e}"),
        )
    })?;

    if response.operations.len() > MAX_PLUGIN_OPERATIONS {
        return Err(Error::new(
            Code::PluginOutputLimit,
            "",
            format!(
                "plugin {plugin_id}.{verb} emitted {} operations, exceeding limit of {MAX_PLUGIN_OPERATIONS}",
                response.operations.len()
            ),
        ));
    }

    schema::check(output_schema, &response.result).map_err(|e| {
        Error::new(
            Code::PluginTrap,
            e.path,
            format!(
                "plugin {plugin_id}.{verb} result does not match output_schema: {}",
                e.message
            ),
        )
    })?;

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

    #[test]
    fn stairs_wasm_matches_wat_fixture() {
        let wat_path = Path::new(ROOT).join("tests/fixtures/plugins/stairs.wat");
        let wasm_path = Path::new(ROOT).join("tests/fixtures/plugins/stairs.wasm");
        let wat_src = fs::read_to_string(&wat_path).unwrap();
        let assembled = wat::parse_str(&wat_src).expect("stairs.wat parses");
        if std::env::var_os("FORMORA_UPDATE_FIXTURES").is_some() || !wasm_path.exists() {
            fs::write(&wasm_path, &assembled).unwrap();
        }
        let committed = fs::read(&wasm_path).unwrap();
        assert_eq!(
            committed, assembled,
            "stairs.wasm out of sync with stairs.wat"
        );
    }

    #[test]
    fn rejects_forbidden_import_and_missing_exports() {
        let with_import = wat::parse_str(
            r#"(module
              (import "env" "clock" (func))
              (memory (export "memory") 1 4)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "run") (param i32 i32) (result i64) (i64.const 0))
            )"#,
        )
        .unwrap();
        let err = inspect_module_bytes(&with_import).unwrap_err();
        assert_eq!(err.code, Code::PluginForbiddenImport);

        let missing_run = wat::parse_str(
            r#"(module
              (memory (export "memory") 1 4)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
            )"#,
        )
        .unwrap();
        let err = inspect_module_bytes(&missing_run).unwrap_err();
        assert_eq!(err.code, Code::PluginInvalidModule);

        let bad_magic = b"not a wasm module";
        let err = inspect_module_bytes(bad_magic).unwrap_err();
        assert_eq!(err.code, Code::PluginInvalidModule);
    }

    #[test]
    fn enforces_memory_limit_static_and_dynamic() {
        let huge_static = wat::parse_str(
            r#"(module
              (memory (export "memory") 5000)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "run") (param i32 i32) (result i64) (i64.const 0))
            )"#,
        )
        .unwrap();
        let err = inspect_module_bytes(&huge_static).unwrap_err();
        assert_eq!(err.code, Code::PluginMemoryLimit);

        let grow_over = wat::parse_str(
            r#"(module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "run") (param i32 i32) (result i64)
                (drop (memory.grow (i32.const 5000)))
                (i64.const 0)
              )
            )"#,
        )
        .unwrap();
        let err = execute(
            "mem",
            "grow",
            &grow_over,
            &json!({}),
            0,
            &json!({}),
            &json!({}),
        )
        .unwrap_err();
        assert_eq!(err.code, Code::PluginMemoryLimit);
    }

    #[test]
    fn enforces_output_limit_and_operation_count_limit() {
        let huge_len = (MAX_PLUGIN_OUTPUT_BYTES as u64) + 1;
        let packed = huge_len << 32;
        let out_over = wat::parse_str(format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "run") (param i32 i32) (result i64) (i64.const {packed}))
            )"#
        ))
        .unwrap();
        let err = execute(
            "out",
            "big",
            &out_over,
            &json!({}),
            0,
            &json!({}),
            &json!({}),
        )
        .unwrap_err();
        assert_eq!(err.code, Code::PluginOutputLimit);

        let ops: Vec<Value> = (0..1001)
            .map(|i| json!({"operation": "scene.create", "input": {"id": format!("e{i}"), "kind": "empty"}}))
            .collect();
        let body = json!({"operations": ops, "result": {}}).to_string();
        let escaped = body.bytes().fold(String::new(), |mut acc, b| {
            use std::fmt::Write as _;
            let _ = write!(&mut acc, "\\{b:02x}");
            acc
        });
        let len = body.len();
        let pages = (len + 8192).div_ceil(65536).max(2);
        let too_many_ops = wat::parse_str(format!(
            r#"(module
              (memory (export "memory") {pages})
              (data (i32.const 4096) "{escaped}")
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "run") (param i32 i32) (result i64)
                (i64.or (i64.shl (i64.const {len}) (i64.const 32)) (i64.const 4096)))
            )"#
        ))
        .unwrap();
        let err = execute(
            "out",
            "many",
            &too_many_ops,
            &json!({}),
            0,
            &json!({}),
            &json!({}),
        )
        .unwrap_err();
        assert_eq!(err.code, Code::PluginOutputLimit);
    }

    #[test]
    fn enforces_trap_on_unreachable_and_bad_json() {
        let trapping = wat::parse_str(
            r#"(module
              (memory (export "memory") 1)
              (func (export "alloc") (param i32) (result i32) (i32.const 1024))
              (func (export "run") (param i32 i32) (result i64) (unreachable))
            )"#,
        )
        .unwrap();
        let err = execute(
            "t",
            "boom",
            &trapping,
            &json!({}),
            0,
            &json!({}),
            &json!({}),
        )
        .unwrap_err();
        assert_eq!(err.code, Code::PluginTrap);

        let bad_json = wat::parse_str(
            r#"(module
              (memory (export "memory") 1)
              (data (i32.const 1024) "not-json")
              (func (export "alloc") (param i32) (result i32) (i32.const 512))
              (func (export "run") (param i32 i32) (result i64)
                (i64.or (i64.shl (i64.const 8) (i64.const 32)) (i64.const 1024)))
            )"#,
        )
        .unwrap();
        let err =
            execute("t", "bad", &bad_json, &json!({}), 0, &json!({}), &json!({})).unwrap_err();
        assert_eq!(err.code, Code::PluginTrap);
    }

    #[test]
    fn stairs_wat_executes_and_produces_ten_steps_height_1_8() {
        let wat_src =
            fs::read_to_string(Path::new(ROOT).join("tests/fixtures/plugins/stairs.wat")).unwrap();
        let wasm = wat::parse_str(&wat_src).unwrap();
        let resp = execute(
            "stairs",
            "build",
            &wasm,
            &json!({"steps": 10, "step_height": 0.18, "step_depth": 0.28, "width": 1.0, "seed": 7}),
            7,
            &json!({}),
            &json!({"type": "object"}),
        )
        .unwrap();
        assert_eq!(resp.operations.len(), 10);
        assert_eq!(resp.result["steps"], 10);
        assert_eq!(resp.result["seed"], 7);
        let total_h = resp.result["total_height"].as_f64().unwrap();
        assert!((total_h - 1.8).abs() < 1e-9, "total_height={total_h}");
    }
}

//! Sandboxed WebAssembly script validation, host ABI (`formora`), and deterministic execution.
use crate::rng::DeterministicRng;
use formora_core::error::{Code, Error};
use formora_core::game::{
    GameValue, MAX_EVENT_CASCADE, MAX_EVENT_PAYLOAD_BYTES, MAX_GAME_VARIABLES, MAX_SCRIPT_BYTES,
    MAX_SCRIPT_FUEL, MAX_SCRIPT_LOG_BYTES, MAX_SCRIPT_LOGS, MAX_SCRIPT_MEMORY_BYTES,
    MAX_SCRIPT_MEMORY_PAGES, MAX_VALUE, normalize_f64,
};
use formora_core::operation::Result;
use formora_core::scene::check_new_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use wasmi::core::{LimiterError, ResourceLimiter, TrapCode, ValType};
use wasmi::{
    Caller, Config, Engine, Extern, Global, Instance, Linker, Memory, Module, Store, TypedFunc, Val,
};

const WASM_MAGIC: &[u8; 4] = b"\0asm";
const HOST_MODULE: &str = "formora";
const MAX_TABLE_ELEMENTS: usize = 10_000;
const MAX_HOST_NAME_BYTES: usize = 256;

/// One validation issue reported by [`check_script_bytes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptCheckProblem {
    /// Stable Formora error code (e.g. `script.forbidden_import`).
    pub code: String,
    /// Human-readable description of the problem.
    pub message: String,
    /// Optional location or import/export name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Result returned by `script.check` and [`check_script_bytes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptCheckResult {
    /// True when no problems were found.
    pub passed: bool,
    /// Validation problems; empty when `passed` is true.
    pub problems: Vec<ScriptCheckProblem>,
    /// Size of the checked source or compiled WASM bytes.
    pub size_bytes: usize,
    /// Sorted list of imports (`module.name`).
    pub imports: Vec<String>,
    /// Sorted list of exports.
    pub exports: Vec<String>,
}

/// Validated canonical WASM bytes ready to store or instantiate.
#[derive(Debug)]
pub struct ValidatedScript {
    pub wasm_bytes: Vec<u8>,
    pub source_format: String,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
}

/// An event emitted by a script host call.
#[derive(Debug, Clone)]
pub struct EmittedScriptEvent {
    pub name: String,
    pub payload: Value,
}

/// A bounded log entry emitted by a script host call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptLogEntry {
    pub tick: u64,
    pub entity: String,
    pub message: String,
}

/// Input entity/variable context for a single script invocation.
pub struct ScriptCallEnv<'a> {
    pub tick: u64,
    pub seed: u64,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub variables: &'a BTreeMap<String, GameValue>,
    pub active_event_name: &'a str,
    pub active_event_payload: &'a str,
}

/// Changes produced by a single successful script invocation.
#[derive(Debug, Default)]
pub struct ScriptCallOutcome {
    pub position_updates: [Option<f64>; 3],
    pub velocity_updates: [Option<f64>; 3],
    pub variable_updates: BTreeMap<String, GameValue>,
    pub emitted_events: Vec<EmittedScriptEvent>,
    pub logs: Vec<ScriptLogEntry>,
}

/// Creates a deterministic WASM engine with fuel metering enabled.
pub fn make_engine() -> Engine {
    let mut config = Config::default();
    config.consume_fuel(true);
    Engine::new(&config)
}

/// Expected ABI signature of each permitted `formora` host import.
struct HostFnSpec {
    name: &'static str,
    params: &'static [ValType],
    results: &'static [ValType],
}

const HOST_ABI: &[HostFnSpec] = &[
    HostFnSpec {
        name: "get_position",
        params: &[ValType::I32],
        results: &[ValType::F64],
    },
    HostFnSpec {
        name: "set_position",
        params: &[ValType::I32, ValType::F64],
        results: &[],
    },
    HostFnSpec {
        name: "get_velocity",
        params: &[ValType::I32],
        results: &[ValType::F64],
    },
    HostFnSpec {
        name: "set_velocity",
        params: &[ValType::I32, ValType::F64],
        results: &[],
    },
    HostFnSpec {
        name: "get_var_f64",
        params: &[ValType::I32, ValType::I32],
        results: &[ValType::F64],
    },
    HostFnSpec {
        name: "set_var_f64",
        params: &[ValType::I32, ValType::I32, ValType::F64],
        results: &[],
    },
    HostFnSpec {
        name: "get_var_i64",
        params: &[ValType::I32, ValType::I32],
        results: &[ValType::I64],
    },
    HostFnSpec {
        name: "set_var_i64",
        params: &[ValType::I32, ValType::I32, ValType::I64],
        results: &[],
    },
    HostFnSpec {
        name: "emit_event",
        params: &[ValType::I32, ValType::I32, ValType::I32, ValType::I32],
        results: &[],
    },
    HostFnSpec {
        name: "event_name_len",
        params: &[],
        results: &[ValType::I32],
    },
    HostFnSpec {
        name: "event_name_copy",
        params: &[ValType::I32, ValType::I32],
        results: &[ValType::I32],
    },
    HostFnSpec {
        name: "event_payload_len",
        params: &[],
        results: &[ValType::I32],
    },
    HostFnSpec {
        name: "event_payload_copy",
        params: &[ValType::I32, ValType::I32],
        results: &[ValType::I32],
    },
    HostFnSpec {
        name: "rng_next_f64",
        params: &[],
        results: &[ValType::F64],
    },
    HostFnSpec {
        name: "rng_next_u64",
        params: &[],
        results: &[ValType::I64],
    },
    HostFnSpec {
        name: "get_tick",
        params: &[],
        results: &[ValType::I64],
    },
    HostFnSpec {
        name: "log",
        params: &[ValType::I32, ValType::I32],
        results: &[],
    },
];

fn convert_source_to_wasm(bytes: &[u8], format: &str) -> Result<(Vec<u8>, String)> {
    if bytes.len() > MAX_SCRIPT_BYTES {
        return Err(Error::new(
            Code::ScriptTooLarge,
            "/file",
            format!(
                "script size {} bytes exceeds limit of {MAX_SCRIPT_BYTES} bytes (4 MiB)",
                bytes.len()
            ),
        ));
    }
    if bytes.starts_with(WASM_MAGIC) {
        return Ok((bytes.to_vec(), "wasm".to_owned()));
    }
    if format == "wat" {
        let wasm = wat::parse_bytes(bytes).map_err(|e| {
            Error::new(
                Code::ScriptInvalidModule,
                "/file",
                format!("invalid WAT module: {e}"),
            )
        })?;
        let wasm = wasm.into_owned();
        if wasm.len() > MAX_SCRIPT_BYTES {
            return Err(Error::new(
                Code::ScriptTooLarge,
                "/file",
                format!(
                    "compiled WASM size {} bytes exceeds limit of {MAX_SCRIPT_BYTES} bytes (4 MiB)",
                    wasm.len()
                ),
            ));
        }
        return Ok((wasm, "wat".to_owned()));
    }
    Err(Error::new(
        Code::ScriptInvalidModule,
        "/file",
        "invalid WASM module: missing WebAssembly magic header",
    ))
}

fn inspect_module(
    engine: &Engine,
    wasm_bytes: &[u8],
) -> (Vec<ScriptCheckProblem>, Vec<String>, Vec<String>) {
    let mut problems = Vec::new();
    let mut imports = Vec::new();
    let mut exports = Vec::new();

    let module = match Module::new(engine, wasm_bytes) {
        Ok(m) => m,
        Err(e) => {
            problems.push(ScriptCheckProblem {
                code: Code::ScriptInvalidModule.as_str().to_owned(),
                message: format!("malformed WASM module: {e}"),
                path: None,
            });
            return (problems, imports, exports);
        }
    };

    for import in module.imports() {
        let full = format!("{}.{}", import.module(), import.name());
        imports.push(full.clone());
        if import.module() != HOST_MODULE {
            problems.push(ScriptCheckProblem {
                code: Code::ScriptForbiddenImport.as_str().to_owned(),
                message: format!(
                    "forbidden import module {full:?}; only {HOST_MODULE:?} is allowed"
                ),
                path: Some(full),
            });
            continue;
        }
        let Some(spec) = HOST_ABI.iter().find(|s| s.name == import.name()) else {
            problems.push(ScriptCheckProblem {
                code: Code::ScriptForbiddenImport.as_str().to_owned(),
                message: format!("unknown host function import {full:?}"),
                path: Some(full),
            });
            continue;
        };
        let matches_sig = match import.ty() {
            wasmi::ExternType::Func(func_ty) => {
                func_ty.params() == spec.params && func_ty.results() == spec.results
            }
            _ => false,
        };
        if !matches_sig {
            problems.push(ScriptCheckProblem {
                code: Code::ScriptForbiddenImport.as_str().to_owned(),
                message: format!("import {full:?} has unexpected signature"),
                path: Some(full),
            });
        }
    }

    let mut has_on_tick = false;
    let mut has_on_event = false;
    for export in module.exports() {
        let name = export.name().to_owned();
        if name == "on_tick" {
            match export.ty() {
                wasmi::ExternType::Func(ft)
                    if ft.params().is_empty() && ft.results().is_empty() =>
                {
                    has_on_tick = true;
                }
                _ => {
                    problems.push(ScriptCheckProblem {
                        code: Code::ScriptInvalidModule.as_str().to_owned(),
                        message: "export \"on_tick\" must have signature () -> ()".to_owned(),
                        path: Some("on_tick".to_owned()),
                    });
                }
            }
        } else if name == "on_event" {
            match export.ty() {
                wasmi::ExternType::Func(ft)
                    if ft.params().is_empty() && ft.results().is_empty() =>
                {
                    has_on_event = true;
                }
                _ => {
                    problems.push(ScriptCheckProblem {
                        code: Code::ScriptInvalidModule.as_str().to_owned(),
                        message: "export \"on_event\" must have signature () -> ()".to_owned(),
                        path: Some("on_event".to_owned()),
                    });
                }
            }
        } else if let wasmi::ExternType::Memory(mem_ty) = export.ty() {
            if mem_ty.minimum() > MAX_SCRIPT_MEMORY_PAGES {
                problems.push(ScriptCheckProblem {
                    code: Code::ScriptMemoryLimit.as_str().to_owned(),
                    message: format!(
                        "exported memory minimum {} pages exceeds limit of {MAX_SCRIPT_MEMORY_PAGES} pages (16 MiB)",
                        mem_ty.minimum()
                    ),
                    path: Some(name.clone()),
                });
            }
        }
        exports.push(name);
    }

    if !has_on_tick {
        problems.push(ScriptCheckProblem {
            code: Code::ScriptInvalidModule.as_str().to_owned(),
            message: "module must export function \"on_tick\" () -> ()".to_owned(),
            path: Some("on_tick".to_owned()),
        });
    }
    if !has_on_event {
        problems.push(ScriptCheckProblem {
            code: Code::ScriptInvalidModule.as_str().to_owned(),
            message: "module must export function \"on_event\" () -> ()".to_owned(),
            path: Some("on_event".to_owned()),
        });
    }

    if problems.is_empty() {
        // Non-executing instantiation enforces memory/table limits on private (unexported)
        // memories and tables too, without invoking `(start ...)` or any exported function.
        if let Ok(linker) = build_linker(engine) {
            let mut store = Store::new(engine, HostState::empty());
            store.limiter(|state| state);
            let _ = store.set_fuel(0);
            if let Err(err) = linker.instantiate(&mut store, &module) {
                let code = if store.data().memory_limit_hit {
                    Code::ScriptMemoryLimit
                } else {
                    Code::ScriptInvalidModule
                };
                problems.push(ScriptCheckProblem {
                    code: code.as_str().to_owned(),
                    message: format!("module exceeds runtime resource limits: {err}"),
                    path: None,
                });
            }
        }
    }

    imports.sort();
    exports.sort();
    (problems, imports, exports)
}

/// Checks raw `.wasm` or `.wat` bytes without executing them.
pub fn check_script_bytes(bytes: &[u8], format: &str) -> ScriptCheckResult {
    let size_bytes = bytes.len();
    let (wasm_bytes, _) = match convert_source_to_wasm(bytes, format) {
        Ok(pair) => pair,
        Err(err) => {
            return ScriptCheckResult {
                passed: false,
                problems: vec![ScriptCheckProblem {
                    code: err.code.as_str().to_owned(),
                    message: err.message,
                    path: Some(err.path),
                }],
                size_bytes,
                imports: Vec::new(),
                exports: Vec::new(),
            };
        }
    };
    let engine = make_engine();
    let (problems, imports, exports) = inspect_module(&engine, &wasm_bytes);
    ScriptCheckResult {
        passed: problems.is_empty(),
        problems,
        size_bytes: wasm_bytes.len(),
        imports,
        exports,
    }
}

/// Parses and validates a `.wasm` or `.wat` module, returning the first error if invalid.
pub fn parse_and_validate_script(bytes: &[u8], format: &str) -> Result<ValidatedScript> {
    let (wasm_bytes, source_format) = convert_source_to_wasm(bytes, format)?;
    let engine = make_engine();
    let (problems, imports, exports) = inspect_module(&engine, &wasm_bytes);
    if let Some(first) = problems.into_iter().next() {
        let code = Code::from_name(&first.code).unwrap_or(Code::ScriptInvalidModule);
        let path = first.path.unwrap_or_else(|| "/file".to_owned());
        return Err(Error::new(code, path, first.message));
    }
    Ok(ValidatedScript {
        wasm_bytes,
        source_format,
        imports,
        exports,
    })
}

struct HostState {
    entity_id: String,
    tick: u64,
    seed: u64,
    rng_calls: u64,
    position: [f64; 3],
    velocity: [f64; 3],
    position_updates: [Option<f64>; 3],
    velocity_updates: [Option<f64>; 3],
    variables: BTreeMap<String, GameValue>,
    variable_updates: BTreeMap<String, GameValue>,
    active_event_name: String,
    active_event_payload: String,
    emitted_events: Vec<EmittedScriptEvent>,
    logs: Vec<ScriptLogEntry>,
    memory_limit_hit: bool,
    host_trap: Option<String>,
}

impl ResourceLimiter for HostState {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        if desired > MAX_SCRIPT_MEMORY_BYTES {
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

impl HostState {
    fn empty() -> Self {
        Self {
            entity_id: String::new(),
            tick: 0,
            seed: 0,
            rng_calls: 0,
            position: [0.0; 3],
            velocity: [0.0; 3],
            position_updates: [None; 3],
            velocity_updates: [None; 3],
            variables: BTreeMap::new(),
            variable_updates: BTreeMap::new(),
            active_event_name: String::new(),
            active_event_payload: String::new(),
            emitted_events: Vec::new(),
            logs: Vec::new(),
            memory_limit_hit: false,
            host_trap: None,
        }
    }

    fn fail_trap(&mut self, message: impl Into<String>) -> wasmi::Error {
        let msg = message.into();
        self.host_trap = Some(msg.clone());
        wasmi::Error::new(msg)
    }

    fn next_rng(&mut self) -> DeterministicRng {
        let mut rng = DeterministicRng::for_tick(self.seed, "script", &self.entity_id, self.tick);
        let mut mixed = rng.next_u64() ^ self.rng_calls.wrapping_mul(0x9e3779b97f4a7c15);
        self.rng_calls = self.rng_calls.wrapping_add(1);
        mixed = mixed.wrapping_add(0x9e3779b97f4a7c15);
        DeterministicRng::new(mixed)
    }
}

fn read_guest_bytes(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
    max_len: usize,
) -> std::result::Result<Vec<u8>, wasmi::Error> {
    if ptr < 0 || len < 0 {
        return Err(caller
            .data_mut()
            .fail_trap("negative pointer or length in host call"));
    }
    let len = len as usize;
    if len > max_len {
        return Err(caller
            .data_mut()
            .fail_trap(format!("buffer length {len} exceeds limit of {max_len}")));
    }
    if len == 0 {
        return Ok(Vec::new());
    }
    let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
        return Err(caller
            .data_mut()
            .fail_trap("script must export \"memory\" to pass buffers to host"));
    };
    let start = ptr as usize;
    let end = start.saturating_add(len);
    let data = mem.data(&*caller);
    if end > data.len() {
        return Err(caller
            .data_mut()
            .fail_trap("buffer range is outside guest linear memory"));
    }
    Ok(data[start..end].to_vec())
}

fn read_guest_utf8(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
    max_len: usize,
) -> std::result::Result<String, wasmi::Error> {
    let bytes = read_guest_bytes(caller, ptr, len, max_len)?;
    String::from_utf8(bytes).map_err(|_| caller.data_mut().fail_trap("invalid UTF-8 in host call"))
}

fn write_guest_bytes(
    caller: &mut Caller<'_, HostState>,
    dst_ptr: i32,
    dst_len: i32,
    src: &[u8],
) -> std::result::Result<i32, wasmi::Error> {
    if dst_ptr < 0 || dst_len < 0 {
        return Err(caller
            .data_mut()
            .fail_trap("negative destination pointer or length"));
    }
    let to_copy = src.len().min(dst_len as usize);
    if to_copy == 0 {
        return Ok(0);
    }
    let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
        return Err(caller
            .data_mut()
            .fail_trap("script must export \"memory\" to copy buffers from host"));
    };
    let start = dst_ptr as usize;
    let end = start.saturating_add(to_copy);
    let data = mem.data_mut(&mut *caller);
    if end > data.len() {
        return Err(caller
            .data_mut()
            .fail_trap("destination buffer range is outside guest linear memory"));
    }
    data[start..end].copy_from_slice(&src[..to_copy]);
    Ok(to_copy as i32)
}

fn validate_axis(
    caller: &mut Caller<'_, HostState>,
    axis: i32,
) -> std::result::Result<usize, wasmi::Error> {
    match axis {
        0..=2 => Ok(axis as usize),
        _ => Err(caller
            .data_mut()
            .fail_trap(format!("invalid axis {axis}; expected 0, 1, or 2"))),
    }
}

fn validate_coord(
    caller: &mut Caller<'_, HostState>,
    value: f64,
    label: &str,
) -> std::result::Result<f64, wasmi::Error> {
    if !value.is_finite() || value.abs() > MAX_VALUE {
        return Err(caller.data_mut().fail_trap(format!(
            "invalid {label} value {value}: must be finite and within +-{MAX_VALUE}"
        )));
    }
    Ok(normalize_f64(value))
}

fn build_linker(engine: &Engine) -> Result<Linker<HostState>> {
    let mut linker = Linker::new(engine);
    let define_err =
        |e: wasmi::errors::LinkerError| Error::new(Code::ScriptInvalidModule, "", e.to_string());

    linker
        .func_wrap(
            HOST_MODULE,
            "get_position",
            |mut caller: Caller<'_, HostState>,
             axis: i32|
             -> std::result::Result<f64, wasmi::Error> {
                let idx = validate_axis(&mut caller, axis)?;
                Ok(caller.data().position[idx])
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "set_position",
            |mut caller: Caller<'_, HostState>,
             axis: i32,
             value: f64|
             -> std::result::Result<(), wasmi::Error> {
                let idx = validate_axis(&mut caller, axis)?;
                let val = validate_coord(&mut caller, value, "position")?;
                let st = caller.data_mut();
                st.position[idx] = val;
                st.position_updates[idx] = Some(val);
                Ok(())
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "get_velocity",
            |mut caller: Caller<'_, HostState>,
             axis: i32|
             -> std::result::Result<f64, wasmi::Error> {
                let idx = validate_axis(&mut caller, axis)?;
                Ok(caller.data().velocity[idx])
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "set_velocity",
            |mut caller: Caller<'_, HostState>,
             axis: i32,
             value: f64|
             -> std::result::Result<(), wasmi::Error> {
                let idx = validate_axis(&mut caller, axis)?;
                let val = validate_coord(&mut caller, value, "velocity")?;
                let st = caller.data_mut();
                st.velocity[idx] = val;
                st.velocity_updates[idx] = Some(val);
                Ok(())
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "get_var_f64",
            |mut caller: Caller<'_, HostState>,
             ptr: i32,
             len: i32|
             -> std::result::Result<f64, wasmi::Error> {
                let name = read_guest_utf8(&mut caller, ptr, len, MAX_HOST_NAME_BYTES)?;
                Ok(caller
                    .data()
                    .variables
                    .get(&name)
                    .and_then(GameValue::as_f64)
                    .unwrap_or(0.0))
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "set_var_f64",
            |mut caller: Caller<'_, HostState>,
             ptr: i32,
             len: i32,
             value: f64|
             -> std::result::Result<(), wasmi::Error> {
                let name = read_guest_utf8(&mut caller, ptr, len, MAX_HOST_NAME_BYTES)?;
                if check_new_id("", &name).is_err() {
                    return Err(caller
                        .data_mut()
                        .fail_trap(format!("invalid variable name {name:?}")));
                }
                let val = validate_coord(&mut caller, value, "variable")?;
                let st = caller.data_mut();
                if !st.variables.contains_key(&name) && st.variables.len() >= MAX_GAME_VARIABLES {
                    return Err(st.fail_trap(format!(
                        "variable count exceeds limit of {MAX_GAME_VARIABLES}"
                    )));
                }
                let gv = GameValue::Float(val);
                st.variables.insert(name.clone(), gv.clone());
                st.variable_updates.insert(name, gv);
                Ok(())
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "get_var_i64",
            |mut caller: Caller<'_, HostState>,
             ptr: i32,
             len: i32|
             -> std::result::Result<i64, wasmi::Error> {
                let name = read_guest_utf8(&mut caller, ptr, len, MAX_HOST_NAME_BYTES)?;
                Ok(match caller.data().variables.get(&name) {
                    Some(GameValue::Int(v)) => *v,
                    Some(GameValue::Bool(b)) => i64::from(*b),
                    Some(GameValue::Float(f)) => *f as i64,
                    _ => 0,
                })
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "set_var_i64",
            |mut caller: Caller<'_, HostState>,
             ptr: i32,
             len: i32,
             value: i64|
             -> std::result::Result<(), wasmi::Error> {
                let name = read_guest_utf8(&mut caller, ptr, len, MAX_HOST_NAME_BYTES)?;
                if check_new_id("", &name).is_err() {
                    return Err(caller
                        .data_mut()
                        .fail_trap(format!("invalid variable name {name:?}")));
                }
                let st = caller.data_mut();
                if !st.variables.contains_key(&name) && st.variables.len() >= MAX_GAME_VARIABLES {
                    return Err(st.fail_trap(format!(
                        "variable count exceeds limit of {MAX_GAME_VARIABLES}"
                    )));
                }
                let gv = GameValue::Int(value);
                st.variables.insert(name.clone(), gv.clone());
                st.variable_updates.insert(name, gv);
                Ok(())
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "emit_event",
            |mut caller: Caller<'_, HostState>,
             name_ptr: i32,
             name_len: i32,
             payload_ptr: i32,
             payload_len: i32|
             -> std::result::Result<(), wasmi::Error> {
                let name = read_guest_utf8(&mut caller, name_ptr, name_len, MAX_HOST_NAME_BYTES)?;
                if name.trim().is_empty() {
                    return Err(caller.data_mut().fail_trap("event name must not be empty"));
                }
                let payload = if payload_len == 0 {
                    Value::Null
                } else {
                    let bytes = read_guest_bytes(
                        &mut caller,
                        payload_ptr,
                        payload_len,
                        MAX_EVENT_PAYLOAD_BYTES,
                    )?;
                    serde_json::from_slice(&bytes).map_err(|e| {
                        caller
                            .data_mut()
                            .fail_trap(format!("invalid event JSON payload: {e}"))
                    })?
                };
                let st = caller.data_mut();
                if st.emitted_events.len() <= MAX_EVENT_CASCADE {
                    st.emitted_events.push(EmittedScriptEvent { name, payload });
                }
                Ok(())
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "event_name_len",
            |caller: Caller<'_, HostState>| -> i32 { caller.data().active_event_name.len() as i32 },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "event_name_copy",
            |mut caller: Caller<'_, HostState>,
             dst_ptr: i32,
             dst_len: i32|
             -> std::result::Result<i32, wasmi::Error> {
                let name_bytes = caller.data().active_event_name.as_bytes().to_vec();
                write_guest_bytes(&mut caller, dst_ptr, dst_len, &name_bytes)
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "event_payload_len",
            |caller: Caller<'_, HostState>| -> i32 {
                caller.data().active_event_payload.len() as i32
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "event_payload_copy",
            |mut caller: Caller<'_, HostState>,
             dst_ptr: i32,
             dst_len: i32|
             -> std::result::Result<i32, wasmi::Error> {
                let payload_bytes = caller.data().active_event_payload.as_bytes().to_vec();
                write_guest_bytes(&mut caller, dst_ptr, dst_len, &payload_bytes)
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "rng_next_f64",
            |mut caller: Caller<'_, HostState>| -> f64 {
                let mut rng = caller.data_mut().next_rng();
                rng.next_unit_f64()
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "rng_next_u64",
            |mut caller: Caller<'_, HostState>| -> i64 {
                let mut rng = caller.data_mut().next_rng();
                rng.next_u64() as i64
            },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "get_tick",
            |caller: Caller<'_, HostState>| -> i64 { caller.data().tick as i64 },
        )
        .map_err(define_err)?;

    linker
        .func_wrap(
            HOST_MODULE,
            "log",
            |mut caller: Caller<'_, HostState>,
             ptr: i32,
             len: i32|
             -> std::result::Result<(), wasmi::Error> {
                let msg = read_guest_utf8(&mut caller, ptr, len, MAX_SCRIPT_LOG_BYTES)?;
                let st = caller.data_mut();
                if st.logs.len() < MAX_SCRIPT_LOGS {
                    let entry = ScriptLogEntry {
                        tick: st.tick,
                        entity: st.entity_id.clone(),
                        message: msg,
                    };
                    st.logs.push(entry);
                }
                Ok(())
            },
        )
        .map_err(define_err)?;

    Ok(linker)
}

/// Instantiated sandboxed WASM script bound to a single entity.
pub struct ScriptInstance {
    entity_id: String,
    fuel_limit: u64,
    store: Store<HostState>,
    instance: Instance,
    on_tick: TypedFunc<(), ()>,
    on_event: TypedFunc<(), ()>,
    memory: Option<Memory>,
    exported_globals: Vec<(String, Global)>,
}

impl ScriptInstance {
    /// Validates and instantiates a WASM module for `entity_id`.
    pub fn instantiate(
        engine: &Engine,
        entity_id: String,
        wasm_bytes: &[u8],
        fuel_limit: u64,
    ) -> Result<Self> {
        if fuel_limit == 0 || fuel_limit > MAX_SCRIPT_FUEL {
            return Err(Error::new(
                Code::InputInvalid,
                "/fuel_limit",
                format!("fuel_limit must be in 1..={MAX_SCRIPT_FUEL}"),
            ));
        }
        let validated = parse_and_validate_script(wasm_bytes, "wasm")?;
        let module = Module::new(engine, &validated.wasm_bytes).map_err(|e| {
            Error::new(
                Code::ScriptInvalidModule,
                "",
                format!("failed to compile WASM module for entity {entity_id:?}: {e}"),
            )
        })?;
        let linker = build_linker(engine)?;
        let host = HostState {
            entity_id: entity_id.clone(),
            tick: 0,
            seed: 0,
            rng_calls: 0,
            position: [0.0; 3],
            velocity: [0.0; 3],
            position_updates: [None; 3],
            velocity_updates: [None; 3],
            variables: BTreeMap::new(),
            variable_updates: BTreeMap::new(),
            active_event_name: String::new(),
            active_event_payload: String::new(),
            emitted_events: Vec::new(),
            logs: Vec::new(),
            memory_limit_hit: false,
            host_trap: None,
        };
        let mut store = Store::new(engine, host);
        store.limiter(|state| state);
        store
            .set_fuel(fuel_limit)
            .map_err(|e| Error::new(Code::ScriptTrap, "", e.to_string()))?;

        let pre = linker.instantiate(&mut store, &module).map_err(|e| {
            let code = if store.data().memory_limit_hit {
                Code::ScriptMemoryLimit
            } else {
                Code::ScriptInvalidModule
            };
            Error::new(
                code,
                "",
                format!("entity {entity_id:?} tick 0: failed to instantiate script: {e}"),
            )
            .details(Map::from_iter([
                ("entity".into(), json!(entity_id)),
                ("tick".into(), json!(0)),
            ]))
        })?;

        let instance = pre
            .start(&mut store)
            .map_err(|e| Self::classify_runtime_error(&store, &entity_id, 0, &e))?;

        let on_tick = instance
            .get_typed_func::<(), ()>(&store, "on_tick")
            .map_err(|e| Error::new(Code::ScriptInvalidModule, "on_tick", e.to_string()))?;
        let on_event = instance
            .get_typed_func::<(), ()>(&store, "on_event")
            .map_err(|e| Error::new(Code::ScriptInvalidModule, "on_event", e.to_string()))?;
        let memory = instance.get_memory(&store, "memory");

        let mut exported_globals = Vec::new();
        for export in module.exports() {
            if let wasmi::ExternType::Global(_) = export.ty() {
                if let Some(g) = instance.get_global(&store, export.name()) {
                    exported_globals.push((export.name().to_owned(), g));
                }
            }
        }
        exported_globals.sort_by(|a, b| a.0.cmp(&b.0));

        Ok(Self {
            entity_id,
            fuel_limit,
            store,
            instance,
            on_tick,
            on_event,
            memory,
            exported_globals,
        })
    }

    fn classify_runtime_error(
        store: &Store<HostState>,
        entity_id: &str,
        tick: u64,
        err: &wasmi::Error,
    ) -> Error {
        let (code, message) = if store.data().memory_limit_hit {
            (
                Code::ScriptMemoryLimit,
                format!(
                    "entity {entity_id:?} tick {tick}: script memory exceeded 16 MiB limit: {err}"
                ),
            )
        } else if err.as_trap_code() == Some(TrapCode::OutOfFuel) {
            (
                Code::ScriptFuelExhausted,
                format!("entity {entity_id:?} tick {tick}: script exhausted fuel limit"),
            )
        } else if let Some(msg) = &store.data().host_trap {
            (
                Code::ScriptTrap,
                format!("entity {entity_id:?} tick {tick}: {msg}"),
            )
        } else {
            (
                Code::ScriptTrap,
                format!("entity {entity_id:?} tick {tick}: script trapped: {err}"),
            )
        };
        let details = Map::from_iter([
            ("entity".into(), json!(entity_id)),
            ("tick".into(), json!(tick)),
        ]);
        Error::new(code, "", message).details(details)
    }

    fn prepare_call(&mut self, env: &ScriptCallEnv<'_>) -> Result<()> {
        let st = self.store.data_mut();
        st.tick = env.tick;
        st.seed = env.seed;
        st.position = env.position;
        st.velocity = env.velocity;
        st.position_updates = [None; 3];
        st.velocity_updates = [None; 3];
        st.variables = env.variables.clone();
        st.variable_updates.clear();
        st.active_event_name.clear();
        st.active_event_name.push_str(env.active_event_name);
        st.active_event_payload.clear();
        st.active_event_payload.push_str(env.active_event_payload);
        st.emitted_events.clear();
        st.logs.clear();
        st.memory_limit_hit = false;
        st.host_trap = None;
        self.store
            .set_fuel(self.fuel_limit)
            .map_err(|e| Error::new(Code::ScriptTrap, "", e.to_string()))
    }

    fn finish_call(&mut self) -> ScriptCallOutcome {
        let st = self.store.data_mut();
        ScriptCallOutcome {
            position_updates: st.position_updates,
            velocity_updates: st.velocity_updates,
            variable_updates: std::mem::take(&mut st.variable_updates),
            emitted_events: std::mem::take(&mut st.emitted_events),
            logs: std::mem::take(&mut st.logs),
        }
    }

    /// Invokes the exported `on_tick` function with per-call fuel metering.
    pub fn call_on_tick(&mut self, env: &ScriptCallEnv<'_>) -> Result<ScriptCallOutcome> {
        self.prepare_call(env)?;
        let res = self.on_tick.call(&mut self.store, ());
        if let Err(err) = res {
            return Err(Self::classify_runtime_error(
                &self.store,
                &self.entity_id,
                env.tick,
                &err,
            ));
        }
        Ok(self.finish_call())
    }

    /// Invokes the exported `on_event` function with per-call fuel metering.
    pub fn call_on_event(&mut self, env: &ScriptCallEnv<'_>) -> Result<ScriptCallOutcome> {
        self.prepare_call(env)?;
        let res = self.on_event.call(&mut self.store, ());
        if let Err(err) = res {
            return Err(Self::classify_runtime_error(
                &self.store,
                &self.entity_id,
                env.tick,
                &err,
            ));
        }
        Ok(self.finish_call())
    }

    /// Deterministic snapshot of exported globals, linear memory SHA-256, and RNG counter.
    pub fn snapshot(&self) -> Value {
        let _ = &self.instance;
        let mut globals = Map::new();
        for (name, g) in &self.exported_globals {
            let val = match g.get(&self.store) {
                Val::I32(v) => json!(v),
                Val::I64(v) => json!(v),
                Val::F32(v) => {
                    let bits = v.to_bits();
                    let f = f32::from_bits(bits);
                    if f.is_finite() {
                        json!(normalize_f64(f64::from(f)))
                    } else {
                        json!(format!("f32:0x{bits:08x}"))
                    }
                }
                Val::F64(v) => {
                    let bits = v.to_bits();
                    let f = f64::from_bits(bits);
                    if f.is_finite() {
                        json!(normalize_f64(f))
                    } else {
                        json!(format!("f64:0x{bits:016x}"))
                    }
                }
                _ => Value::Null,
            };
            globals.insert(name.clone(), val);
        }
        let (memory_len, memory_sha256) = if let Some(mem) = self.memory {
            let bytes = mem.data(&self.store);
            let digest = Sha256::digest(bytes);
            let mut hex = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{b:02x}");
            }
            (bytes.len(), hex)
        } else {
            (0, "0".repeat(64))
        };
        json!({
            "globals": globals,
            "memory_len": memory_len,
            "memory_sha256": memory_sha256,
            "rng_calls": self.store.data().rng_calls,
        })
    }

    /// Captures full deterministic script state (linear memory, mutable exported globals, RNG counter).
    pub fn save_state(&self) -> ScriptSaveState {
        let mut globals = BTreeMap::new();
        for (name, g) in &self.exported_globals {
            if g.ty(&self.store).mutability() != wasmi::Mutability::Var {
                continue;
            }
            let val = match g.get(&self.store) {
                Val::I32(v) => Some(ScriptGlobalValue::I32(v)),
                Val::I64(v) => Some(ScriptGlobalValue::I64(v)),
                Val::F32(v) => Some(ScriptGlobalValue::F32(v.to_bits())),
                Val::F64(v) => Some(ScriptGlobalValue::F64(v.to_bits())),
                _ => None,
            };
            if let Some(v) = val {
                globals.insert(name.clone(), v);
            }
        }
        let (memory_len, memory_hex) = if let Some(mem) = self.memory {
            let bytes = mem.data(&self.store);
            let total = bytes.len();
            let trimmed_end = bytes.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
            let mut hex = String::with_capacity(trimmed_end * 2);
            for b in &bytes[..trimmed_end] {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{b:02x}");
            }
            (total, Some(hex))
        } else {
            (0, None)
        };
        ScriptSaveState {
            memory_len,
            memory_hex,
            globals,
            rng_calls: self.store.data().rng_calls,
        }
    }

    /// Restores full deterministic script state from a `.fsave` snapshot.
    pub fn restore_state(&mut self, state: &ScriptSaveState) -> Result<()> {
        if state.memory_len > MAX_SCRIPT_MEMORY_BYTES {
            return Err(Error::new(
                Code::ScriptMemoryLimit,
                "",
                format!(
                    "saved script memory ({} bytes) exceeds 16 MiB limit",
                    state.memory_len
                ),
            ));
        }
        if let Some(mem) = self.memory {
            let current_len = mem.data(&self.store).len();
            if state.memory_len > current_len {
                let extra_bytes = state.memory_len - current_len;
                let pages = extra_bytes.div_ceil(64 * 1024) as u64;
                mem.grow(&mut self.store, pages).map_err(|e| {
                    Error::new(
                        Code::ScriptMemoryLimit,
                        "",
                        format!("failed to grow script memory on restore: {e}"),
                    )
                })?;
            }
            let target = mem.data_mut(&mut self.store);
            target.fill(0);
            if let Some(hex) = &state.memory_hex {
                let decoded = decode_hex_bytes(hex).ok_or_else(|| {
                    Error::new(
                        Code::SaveChecksumMismatch,
                        "",
                        "saved script memory hex encoding is invalid",
                    )
                })?;
                if decoded.len() > target.len() {
                    return Err(Error::new(
                        Code::ScriptMemoryLimit,
                        "",
                        "saved script memory exceeds allocated linear memory",
                    ));
                }
                target[..decoded.len()].copy_from_slice(&decoded);
            }
        }
        for (name, saved_val) in &state.globals {
            if let Some((_, g)) = self.exported_globals.iter().find(|(n, _)| n == name) {
                if g.ty(&self.store).mutability() != wasmi::Mutability::Var {
                    continue;
                }
                let val = match saved_val {
                    ScriptGlobalValue::I32(v) => Val::I32(*v),
                    ScriptGlobalValue::I64(v) => Val::I64(*v),
                    ScriptGlobalValue::F32(bits) => Val::F32(wasmi::core::F32::from_bits(*bits)),
                    ScriptGlobalValue::F64(bits) => Val::F64(wasmi::core::F64::from_bits(*bits)),
                };
                g.set(&mut self.store, val).map_err(|e| {
                    Error::new(
                        Code::ScriptTrap,
                        "",
                        format!("failed to restore script global {name:?}: {e}"),
                    )
                })?;
            }
        }
        self.store.data_mut().rng_calls = state.rng_calls;
        Ok(())
    }
}

/// Bit-exact representation of a mutable exported WASM global.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ScriptGlobalValue {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
}

/// Serializable state of one [`ScriptInstance`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptSaveState {
    pub memory_len: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_hex: Option<String>,
    #[serde(default)]
    pub globals: BTreeMap<String, ScriptGlobalValue>,
    pub rng_calls: u64,
}

fn decode_hex_bytes(hex: &str) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = from_hex_digit(bytes[i])?;
        let lo = from_hex_digit(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

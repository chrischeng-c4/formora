//! Sandboxed WebAssembly plugin management and ABI v1 execution.
//!
//! `formora-plugin` depends only on `formora-core` and existing workspace crates so plugins
//! remain completely isolated from windows, GPUs, filesystems, networks, and clocks.
pub mod operations;
pub mod sandbox;

use formora_core::error::{Code, Error};
use formora_core::operation::{
    Example, Operation, RegistrationError, Registry, Result as OpResult,
};
use formora_core::plugin::{
    PluginEffect, PluginOperationSpec, PluginRecord, apply_defaults, extract_seed, scene_snapshot,
};
use formora_core::project::AssetId;
use formora_core::scene::Scene;
use serde_json::{Value, json};
use std::str::FromStr;

fn map_asset_err(plugin_id: &str, sha256: &str, err: Error) -> Error {
    if err.code == Code::ProjectCorrupt {
        Error::new(
            Code::PluginCorrupt,
            err.path,
            format!(
                "plugin {plugin_id:?} asset {sha256} is missing or failed SHA-256 verification: {}",
                err.message
            ),
        )
        .hint("remove and reinstall the plugin with plugin.remove and plugin.install")
    } else {
        err
    }
}

fn ops_to_json(ops: &[sandbox::PluginEmittedOp]) -> Value {
    Value::Array(
        ops.iter()
            .map(|step| {
                json!({
                    "operation": step.operation,
                    "input": step.input,
                })
            })
            .collect(),
    )
}

fn build_plugin_operation(record: &PluginRecord, spec: &PluginOperationSpec) -> Operation {
    let full_name = format!("{}.{}", record.id, spec.verb);
    let plugin_id = record.id.clone();
    let verb = spec.verb.clone();
    let sha256 = record.sha256.clone();
    let input_schema = spec.input_schema.clone();
    let output_schema = spec.output_schema.clone();
    let examples: Vec<Example> = spec
        .examples
        .iter()
        .cloned()
        .map(|input| Example {
            after: Vec::new(),
            input,
        })
        .collect();

    match spec.effect {
        PluginEffect::Query => {
            let schema_for_defaults = input_schema.clone();
            let schema_for_output = output_schema.clone();
            Operation::dynamic_query(
                &full_name,
                &spec.summary,
                input_schema,
                output_schema,
                examples,
                move |cx, mut input| {
                    let asset_id = AssetId::from_str(&sha256).map_err(|e| {
                        Error::new(
                            Code::PluginCorrupt,
                            format!("/plugins/{plugin_id}/sha256"),
                            e.message,
                        )
                    })?;
                    let wasm = cx
                        .asset(&asset_id)
                        .map_err(|e| map_asset_err(&plugin_id, &sha256, e))?;
                    apply_defaults(&schema_for_defaults, &mut input);
                    let seed = extract_seed(&input);
                    let snapshot = scene_snapshot(cx.scene()?);
                    let response = sandbox::execute(
                        &plugin_id,
                        &verb,
                        &wasm,
                        &input,
                        seed,
                        &snapshot,
                        &schema_for_output,
                    )?;
                    if !response.operations.is_empty() {
                        cx.run_query_batch(ops_to_json(&response.operations))?;
                    }
                    Ok(response.result)
                },
            )
        }
        PluginEffect::Edit => {
            let schema_for_defaults = input_schema.clone();
            let schema_for_output = output_schema.clone();
            Operation::dynamic_edit(
                &full_name,
                &spec.summary,
                input_schema,
                output_schema,
                examples,
                move |cx, mut input| {
                    let asset_id = AssetId::from_str(&sha256).map_err(|e| {
                        Error::new(
                            Code::PluginCorrupt,
                            format!("/plugins/{plugin_id}/sha256"),
                            e.message,
                        )
                    })?;
                    let wasm = cx
                        .asset(&asset_id)
                        .map_err(|e| map_asset_err(&plugin_id, &sha256, e))?;
                    apply_defaults(&schema_for_defaults, &mut input);
                    let seed = extract_seed(&input);
                    let snapshot = scene_snapshot(cx.scene());
                    let response = sandbox::execute(
                        &plugin_id,
                        &verb,
                        &wasm,
                        &input,
                        seed,
                        &snapshot,
                        &schema_for_output,
                    )?;
                    if !response.operations.is_empty() {
                        cx.run_batch(ops_to_json(&response.operations))?;
                    }
                    Ok(response.result)
                },
            )
        }
    }
}

/// Registers every plugin operation recorded in `scene.plugins` onto `registry`.
///
/// Operations are registered in deterministic `BTreeMap` / sorted `verb` order.
/// Plugin WASM bytes are verified against their locked SHA-256 hash when invoked.
pub fn register_project_plugins(
    registry: &mut Registry,
    scene: &Scene,
) -> std::result::Result<usize, RegistrationError> {
    let mut added = 0usize;
    for record in scene.plugins.values() {
        let mut ops: Vec<&PluginOperationSpec> = record.operations.iter().collect();
        ops.sort_by(|a, b| a.verb.cmp(&b.verb));
        for spec in ops {
            let full_name = format!("{}.{}", record.id, spec.verb);
            if registry.contains(&full_name) {
                continue;
            }
            registry.add(build_plugin_operation(record, spec))?;
            added += 1;
        }
    }
    Ok(added)
}

/// Convenience helper checking whether a plugin module parses cleanly without executing it.
pub fn inspect_wasm_bytes(bytes: &[u8]) -> OpResult<sandbox::ModuleInspection> {
    sandbox::inspect_module_bytes(bytes)
}

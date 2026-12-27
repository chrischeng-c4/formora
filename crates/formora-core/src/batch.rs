//! `batch.run`: many operations on one project, all of them or none. See `docs/operations.md`.
use crate::delta::SceneUndo;
use crate::error::{Code, Error, quoted};
use crate::json::pointer;
use crate::operation::{
    MAX_INPUT_BYTES, Operation, Project, Registry, Result, Warning, decode, next_revision,
};
use crate::project::Folder;
use crate::project::assets::{NewAssets, is_about_asset};
use crate::scene::Scene;
use crate::schema;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::Path;

const MAX_STEPS: usize = 1000;
/// The most bytes of all step inputs together, of all results, and of all warnings.
const MAX_BYTES: usize = MAX_INPUT_BYTES;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Batch {
    /// 1 to 1000 steps, run in this order. All take effect, or none.
    #[schemars(length(min = 1))]
    operations: Vec<Step>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Step {
    /// A query or edit operation other than batch.run.
    operation: String,
    /// Its input. An object {"$ref": "/results/N/..."} takes a value of an earlier result.
    #[serde(default)]
    input: Map<String, Value>,
}

#[derive(Serialize, JsonSchema)]
struct Ran {
    /// The result of each step, in order.
    results: Vec<Value>,
}

pub(crate) fn operation() -> Operation {
    let steps = json!([
        {"operation": "scene.create", "input": {"id": "floor", "kind": "cube"}},
        {"operation": "annotation.add",
         "input": {"text": "check the floor", "entity": {"$ref": "/results/0/id"}}}
    ]);
    Operation::batch::<Batch, Ran>(
        "batch.run",
        "Run several operations as one change: all of them or none",
    )
    .example(json!({ "operations": steps }))
}

/// The result, and the new scene if a step was an edit. The input has passed the schema
/// and the scene of the project is valid.
pub(crate) fn run(
    registry: &Registry,
    input: Value,
    project: Project,
    assets: &mut NewAssets,
    warnings: &mut Vec<Warning>,
) -> Result<(Value, Option<Scene>)> {
    let mut working = project.scene.clone();
    let mut undo = SceneUndo::default();
    let (result, edited) = run_tracked(
        registry,
        input,
        &mut working,
        &mut undo,
        project.path,
        project.folder,
        assets,
        warnings,
    )?;
    Ok((result, edited.then_some(working)))
}

/// Runs a batch directly against a mutable `scene`, validating only each step's `step_delta`.
///
/// On error the caller is responsible for rolling back `undo` (and restoring `revision`).
#[expect(clippy::too_many_arguments, reason = "internal batch runner")]
pub(crate) fn run_tracked(
    registry: &Registry,
    input: Value,
    scene: &mut Scene,
    undo: &mut SceneUndo,
    project_path: Option<&Path>,
    folder: Option<&Folder>,
    assets: &mut NewAssets,
    warnings: &mut Vec<Warning>,
) -> Result<(Value, bool)> {
    let steps = decode::<Batch>(input)?.operations;
    run_tracked_inner(
        registry,
        steps,
        scene,
        undo,
        project_path,
        folder,
        assets,
        warnings,
        true,
        false,
    )
}

/// Runs a batch of built-in query/edit operations (disallowing dynamic plugin ops and `plugin.*`).
#[expect(clippy::too_many_arguments, reason = "internal batch runner")]
pub(crate) fn run_builtin_tracked(
    registry: &Registry,
    operations: Value,
    scene: &mut Scene,
    undo: &mut SceneUndo,
    project_path: Option<&Path>,
    folder: Option<&Folder>,
    assets: &mut NewAssets,
    warnings: &mut Vec<Warning>,
) -> Result<(Value, bool)> {
    let steps = decode::<Batch>(json!({ "operations": operations }))?.operations;
    run_tracked_inner(
        registry,
        steps,
        scene,
        undo,
        project_path,
        folder,
        assets,
        warnings,
        false,
        false,
    )
}

/// Runs a batch of built-in query-only operations (disallowing edits, dynamic ops, and `plugin.*`).
pub(crate) fn run_builtin_queries(
    registry: &Registry,
    operations: Value,
    scene: &Scene,
    assets: &NewAssets,
    warnings: &mut Vec<Warning>,
) -> Result<Value> {
    let steps = decode::<Batch>(json!({ "operations": operations }))?.operations;
    if steps.len() > MAX_STEPS {
        let message = format!("a batch has at most {MAX_STEPS} steps, not {}", steps.len());
        return Err(Error::new(Code::LimitExceeded, "/operations", message));
    }
    let mut results = Vec::with_capacity(steps.len());
    let (mut inputs_left, mut results_left, mut warnings_left) = (MAX_BYTES, MAX_BYTES, MAX_BYTES);
    let mut dummy_assets = assets.clone();
    let mut dummy_scene = scene.clone();
    let mut dummy_undo = SceneUndo::default();
    for (number, step) in steps.into_iter().enumerate() {
        let at = format!("/operations/{number}");
        let operation =
            find_with_policy(registry, &step.operation, false, true).map_err(|error| Error {
                path: format!("{at}/operation"),
                ..error
            })?;
        let mut input = Value::Object(step.input);
        replace(&mut input, &results, &mut inputs_left).map_err(|stop| stop.error(&at))?;
        let warned = warnings.len();
        let (result, _) = schema::check(operation.input_schema_ref(), &input)
            .and_then(|()| {
                registry.apply_tracked(
                    operation,
                    input,
                    &mut dummy_scene,
                    &mut dummy_undo,
                    None,
                    None,
                    &mut dummy_assets,
                    warnings,
                    false,
                )
            })
            .map_err(|error| in_step(&at, error))?;
        charge(&mut results_left, json_bytes(&result), "results", &at)?;
        let added = warnings[warned..].iter().map(json_bytes).sum();
        charge(&mut warnings_left, added, "warnings", &at)?;
        results.push(result);
    }
    Ok(json!({ "results": results }))
}

#[expect(clippy::too_many_arguments, reason = "internal batch runner")]
fn run_tracked_inner(
    registry: &Registry,
    steps: Vec<Step>,
    scene: &mut Scene,
    undo: &mut SceneUndo,
    project_path: Option<&Path>,
    folder: Option<&Folder>,
    assets: &mut NewAssets,
    warnings: &mut Vec<Warning>,
    allow_dynamic: bool,
    query_only: bool,
) -> Result<(Value, bool)> {
    if steps.len() > MAX_STEPS {
        let message = format!("a batch has at most {MAX_STEPS} steps, not {}", steps.len());
        return Err(Error::new(Code::LimitExceeded, "/operations", message));
    }
    let base_revision = scene.revision;
    let mut edited = false;
    let mut results = Vec::with_capacity(steps.len());
    let (mut inputs_left, mut results_left, mut warnings_left) = (MAX_BYTES, MAX_BYTES, MAX_BYTES);
    for (number, step) in steps.into_iter().enumerate() {
        let at = format!("/operations/{number}");
        let operation = find_with_policy(registry, &step.operation, allow_dynamic, query_only)
            .map_err(|error| Error {
                path: format!("{at}/operation"),
                ..error
            })?;
        let mut input = Value::Object(step.input);
        replace(&mut input, &results, &mut inputs_left).map_err(|stop| stop.error(&at))?;
        let warned = warnings.len();
        let (result, step_edited) = schema::check(operation.input_schema_ref(), &input)
            .and_then(|()| {
                registry.apply_tracked(
                    operation,
                    input,
                    scene,
                    undo,
                    project_path,
                    folder,
                    assets,
                    warnings,
                    true,
                )
            })
            .map_err(|error| in_step(&at, error))?;
        if step_edited {
            // The whole batch is one change.
            scene.revision = next_revision(base_revision).map_err(|error| in_step(&at, error))?;
            edited = true;
        }
        charge(&mut results_left, json_bytes(&result), "results", &at)?;
        // A step can warn about a whole asset again, whatever the size of its input.
        let added = warnings[warned..].iter().map(json_bytes).sum();
        charge(&mut warnings_left, added, "warnings", &at)?;
        results.push(result);
    }
    Ok((json!({ "results": results }), edited))
}

/// Takes the bytes that the step at `at` added from what is left of one limit.
fn charge(left: &mut usize, bytes: usize, what: &str, at: &str) -> Result<()> {
    *left = left.checked_sub(bytes).ok_or_else(|| {
        let message = format!("the {what} of the batch are over {MAX_BYTES} bytes");
        Error::new(Code::LimitExceeded, at, message).hint("ask for less in one batch")
    })?;
    Ok(())
}

fn find_with_policy<'a>(
    registry: &'a Registry,
    name: &str,
    allow_dynamic: bool,
    query_only: bool,
) -> Result<&'a Operation> {
    let operation = registry.find(name)?;
    if !allow_dynamic && (operation.is_dynamic() || operation.domain() == "plugin") {
        let message = format!(
            "plugins may emit only built-in operations, not {}",
            quoted(name)
        );
        return Err(Error::new(Code::PluginTrap, "", message));
    }
    if query_only && operation.effect() != crate::operation::Effect::Query {
        let message = format!(
            "a query plugin may emit only query operations, not {}",
            quoted(name)
        );
        return Err(Error::new(Code::PluginTrap, "", message));
    }
    if operation.runs_in_batch() {
        return Ok(operation);
    }
    let message = format!("a batch runs queries and edits, not {}", quoted(name));
    Err(Error::new(Code::InputUnsupported, "", message).hint("call it by itself"))
}

/// The error of a single call, with its path inside the batch.
fn in_step(at: &str, mut error: Error) -> Error {
    // A damaged file is not in the input.
    if is_about_asset(&error) {
        return error;
    }
    error.path = match error.path.as_str() {
        "" => at.into(),
        path => format!("{at}/input{path}"),
    };
    error
}

/// Why the references of an input cannot be replaced.
enum Stop {
    TooLarge,
    /// The path is inside the input.
    BadReference {
        path: String,
        message: String,
    },
}

impl Stop {
    fn under(self, name: &str) -> Self {
        match self {
            Self::BadReference { path, message } => Self::BadReference {
                path: pointer("", name) + &path,
                message,
            },
            Self::TooLarge => self,
        }
    }

    fn error(self, at: &str) -> Error {
        match self {
            Self::TooLarge => {
                let message = format!("the inputs of the batch are over {MAX_BYTES} bytes");
                Error::new(Code::LimitExceeded, format!("{at}/input"), message)
            }
            Self::BadReference { path, message } => Error::new(
                Code::InputBadReference,
                format!("{at}/input{path}"),
                message,
            )
            .hint("a reference is /results/N/... with the number of an earlier step"),
        }
    }
}

/// Puts the values of earlier results in place of the references in `value`. `left` is
/// charged with the bytes of the new value as compact JSON, before anything is copied:
/// many references to one large result would otherwise take all the memory.
fn replace(
    value: &mut Value,
    results: &[Value],
    left: &mut usize,
) -> std::result::Result<(), Stop> {
    let mut charge = |bytes: usize| {
        *left = left.checked_sub(bytes).ok_or(Stop::TooLarge)?;
        Ok(())
    };
    match value {
        Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref").filter(|_| fields.len() == 1) {
                let target = target(reference, results)?;
                charge(json_bytes(target))?;
                *value = target.clone();
                return Ok(());
            }
            // The braces and the commas.
            charge(2 + fields.len().saturating_sub(1))?;
            for (name, value) in fields {
                let bytes = json_bytes(name) + 1;
                *left = left.checked_sub(bytes).ok_or(Stop::TooLarge)?;
                replace(value, results, left).map_err(|stop| stop.under(name))?;
            }
        }
        Value::Array(items) => {
            charge(2 + items.len().saturating_sub(1))?;
            for (i, value) in items.iter_mut().enumerate() {
                replace(value, results, left).map_err(|stop| stop.under(&i.to_string()))?;
            }
        }
        scalar => charge(json_bytes(scalar))?,
    }
    Ok(())
}

/// The value that the text of a `$ref` names.
fn target<'a>(reference: &Value, results: &'a [Value]) -> std::result::Result<&'a Value, Stop> {
    let found = reference
        .as_str()
        .and_then(|text| text.strip_prefix("/results/"))
        .and_then(|rest| {
            let (number, rest) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            // As in a JSON Pointer: no sign and no leading zero.
            let plain = number.bytes().all(|b| b.is_ascii_digit())
                && (number == "0" || !number.starts_with('0'));
            let number: usize = number.parse().ok().filter(|_| plain)?;
            results.get(number)?.pointer(rest)
        });
    found.ok_or_else(|| {
        let shown = match reference.as_str() {
            Some(text) => quoted(text),
            None => "without a text".into(),
        };
        Stop::BadReference {
            path: String::new(),
            message: format!("the reference {shown} leads to no earlier result"),
        }
    })
}

/// The length of the compact JSON of a value.
fn json_bytes(value: &(impl Serialize + ?Sized)) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Neither JSON values nor texts can fail, and counting cannot either.
    serde_json::to_writer(&mut count, value).expect("a JSON value serializes");
    count.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_charges_the_compact_length_of_the_new_value() {
        let results = [json!({"id": "a\n", "list": [1, 2.5]})];
        let mut input = json!({
            "a/b": [true, null, {"$ref": "/results/0"}], "c": {}, "d": [],
            "e": {"$ref": "/results/0/list/1"}
        });
        let mut left = MAX_BYTES;
        assert!(replace(&mut input, &results, &mut left).is_ok());
        assert_eq!(input["a/b"][2], results[0]);
        assert_eq!(input["e"], 2.5);
        assert_eq!(MAX_BYTES - left, input.to_string().len());
        // One byte less than it needs.
        let mut left = input.to_string().len() - 1;
        let mut again = input.clone();
        assert!(matches!(
            replace(&mut again, &results, &mut left),
            Err(Stop::TooLarge)
        ));
    }

    #[test]
    fn a_reference_is_a_json_pointer_into_an_earlier_result() {
        let results: Vec<_> = (0..11).map(|i| json!({"a/b": i})).collect();
        for (text, expected) in [("/results/10/a~1b", 10), ("/results/0/a~1b", 0)] {
            let found = target(&json!(text), &results).ok().unwrap();
            assert_eq!(found, &json!(expected), "{text}");
        }
        for text in ["/results/01", "/results/+1", "/results/ 1", "/results/"] {
            assert!(target(&json!(text), &results).is_err(), "{text}");
        }
    }

    #[test]
    fn the_path_of_a_bad_reference_is_the_place_of_its_object() {
        let mut input = json!({"a/b": [0, {"$ref": "/results/0"}]});
        let mut left = MAX_BYTES;
        let error = replace(&mut input, &[], &mut left)
            .map_err(|stop| stop.error("/operations/3"))
            .unwrap_err();
        assert_eq!(error.path, "/operations/3/input/a~1b/1");
    }
}

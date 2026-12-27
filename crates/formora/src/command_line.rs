//! The command line of the operations. Every command, flag and help text comes from the
//! registration, and only for the operation that is called. See `docs/operations.md`.
use formora::call::{Completed, Options};
use formora::error::{Code, Error, did_you_mean, quoted};
use formora::operation::{Effect, MAX_INPUT_BYTES, Operation, ProjectUse, Registry, Result};
use formora::operations::{reference, registry, type_of};
use formora::project;
use formora::schema::{resolve, types};
use serde_json::{Map, Value, json};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

/// Domains that had commands before there were operations, and the flags that only those have.
const OLD_DOMAINS: [&str; 4] = ["material", "render", "scene", "usd"];
const OLD_FLAGS: [&str; 3] = ["--glb", "--request", "--scene"];

/// One usage line for each alias, from the registry, without a last newline.
pub fn alias_usage() -> String {
    let registry = registry().expect("a test registers every operation");
    let line = |(alias, target)| format!("  formora {alias} [options]    the operation {target}");
    let lines: Vec<_> = registry.aliases().into_iter().map(line).collect();
    lines.join("\n")
}

/// Extracts `--project FOLDER` from `arguments`, returning `(project_path, remaining_args)`.
fn extract_project_flag(arguments: &[String]) -> (Option<String>, Vec<String>) {
    let mut project = None;
    let mut rest = Vec::with_capacity(arguments.len());
    let mut iter = arguments.iter();
    while let Some(arg) = iter.next() {
        if arg == "--project" {
            if let Some(val) = iter.next() {
                if !val.starts_with("--") {
                    project = Some(val.clone());
                    continue;
                }
                rest.push(arg.clone());
                rest.push(val.clone());
                continue;
            }
        }
        rest.push(arg.clone());
    }
    (project, rest)
}

/// Extends `registry` with operations from plugins installed in `project_path`.
fn load_project_plugins(registry: &mut Registry, project_path: &str) -> Result<()> {
    project::read(Path::new(project_path), |scene| {
        formora_plugin::register_project_plugins(registry, scene)
            .map(|_| ())
            .map_err(|e| Error::new(Code::SceneInvalid, "", e.to_string()))
    })
    .map(|_| ())
}

/// Runs the command, or returns `None` if it is not one of an operation.
pub fn run(arguments: &[String]) -> Option<ExitCode> {
    let (domain, rest) = arguments.split_first()?;
    let mut registry = registry().expect("a test registers every operation");
    if domain == "ops" {
        return Some(ops(&mut registry, rest));
    }
    // A domain can have the name of an alias. An action tells them apart.
    if rest.first().is_none_or(|next| next.starts_with("--")) {
        let aliases = registry.aliases();
        if let Some((_, target)) = aliases.iter().find(|(alias, _)| alias == domain) {
            let operation = registry.find(target).expect("an alias has its target");
            return Some(command(&registry, operation, rest));
        }
    }
    let domain_key = domain.replace('-', "_");
    if registry.search(Some(&domain_key), "").is_empty() {
        // Check if `--project FOLDER` installs a plugin providing this domain.
        if let (Some(project_path), _) = extract_project_flag(rest) {
            let _ = load_project_plugins(&mut registry, &project_path);
        }
    }
    let operations = registry.search(Some(&domain_key), "");
    if operations.is_empty() {
        return None;
    }
    let mut had_commands = OLD_DOMAINS.contains(&domain.as_str());
    if had_commands && rest.iter().any(|flag| OLD_FLAGS.contains(&flag.as_str())) {
        return None;
    }
    // No old command has this flag, so a wrong action with it gets the answer of an operation.
    had_commands &= !rest.iter().any(|flag| flag == "--project");
    let (action, rest) = match rest.split_first() {
        Some((help, _)) if help == "--help" => {
            return Some(print(&domain_help(domain, &operations, "")));
        }
        Some((action, rest)) if !action.starts_with("--") => (action, rest),
        _ if had_commands => return None,
        _ => {
            let message = format!("{domain} needs an action");
            return Some(usage(domain, None, &message));
        }
    };
    let named = |operation: &&&Operation| operation.verb().replace('_', "-") == *action;
    let Some(operation) = operations.iter().find(named) else {
        if had_commands && !action.contains('_') {
            return None;
        }
        let verbs: Vec<_> = operations
            .iter()
            .map(|operation| operation.verb().replace('_', "-"))
            .collect();
        let hint = did_you_mean(action, verbs.iter().map(String::as_str));
        let message = format!("unknown {domain} action {}. {hint}", quoted(action));
        return Some(usage(domain, None, message.trim_end()));
    };
    Some(command(&registry, operation, rest))
}

fn ops(registry: &mut Registry, arguments: &[String]) -> ExitCode {
    let Some((action, rest)) = arguments.split_first() else {
        let message = "ops needs an action: list, describe, run or reference";
        return usage("ops", None, message);
    };
    let help = rest.iter().any(|argument| argument == "--help");
    match action.as_str() {
        "--help" => {
            let more = "  run        Run an operation with a JSON input\n  \
                        reference  Print the reference of all operations as Markdown\n";
            print(&domain_help("ops", &registry.search(Some("ops"), ""), more))
        }
        "run" if help => print(
            "formora ops run NAME [--project FOLDER] [--input JSON|FILE|-] [--dry-run] \
             [--expect-revision N]\n\n\
             Run an operation with a JSON input. Without --input it is {}.\n\
             formora ops describe NAME shows the fields.\n",
        ),
        "run" => {
            let Some((name, rest)) = rest
                .split_first()
                .filter(|(name, _)| !name.starts_with('-'))
            else {
                return usage("ops run", None, "ops run needs the name of an operation");
            };
            if !registry.contains(name) {
                if let (Some(project_path), _) = extract_project_flag(rest) {
                    if let Err(err) = load_project_plugins(registry, &project_path) {
                        return answer(name, false, Err(err));
                    }
                }
            }
            match registry.find(name) {
                Ok(operation) => match parse(operation, rest, false) {
                    Ok(call) => execute(registry, operation, call),
                    Err(message) => usage("ops run", Some(name), &message),
                },
                Err(error) => answer(name, false, Err(error)),
            }
        }
        "reference" if help => {
            print("formora ops reference\n\nPrint the reference of all operations as Markdown.\n")
        }
        "reference" => match rest.first() {
            None => print(&reference(registry)),
            Some(extra) => {
                let message = format!("unexpected argument: {extra}");
                usage("ops reference", None, &message)
            }
        },
        "list" | "describe" if !help => {
            let op_name = format!("ops.{action}");
            let (project_path, filtered) = extract_project_flag(rest);
            if let Some(project_path) = project_path {
                if let Err(err) = load_project_plugins(registry, &project_path) {
                    return answer(&op_name, false, Err(err));
                }
            }
            match registry.find(&op_name) {
                Ok(operation) => command(registry, operation, &filtered),
                Err(_) => {
                    let message = format!("ops has no action {}", quoted(action));
                    usage("ops", None, &message)
                }
            }
        }
        _ => match registry.find(&format!("ops.{action}")) {
            Ok(operation) => command(registry, operation, rest),
            Err(_) => {
                let message = format!("ops has no action {}", quoted(action));
                usage("ops", None, &message)
            }
        },
    }
}

fn command(registry: &Registry, operation: &Operation, arguments: &[String]) -> ExitCode {
    if arguments.iter().any(|argument| argument == "--help") {
        return print(&help(operation));
    }
    match parse(operation, arguments, true) {
        Ok(call) => execute(registry, operation, call),
        Err(message) => usage(&command_name(operation), Some(operation.name()), &message),
    }
}

fn command_name(operation: &Operation) -> String {
    format!("{} {}", operation.domain(), operation.verb()).replace('_', "-")
}

// ---- output ----

/// A wrong command line: the reason for a person, and `cli.usage` for a program.
fn usage(command: &str, operation: Option<&str>, message: &str) -> ExitCode {
    let see = format!("See: formora {command} --help");
    wrong_command_line(operation, message, &see, &see)
}

/// `help` follows the message on standard error.
pub fn wrong_command_line(
    operation: Option<&str>,
    message: &str,
    hint: &str,
    help: &str,
) -> ExitCode {
    eprintln!("{message}\n{help}");
    let error = Error::new(Code::CliUsage, "", message).hint(hint);
    let document = json!({"ok": false, "operation": operation, "error": error});
    // Exit code 64 stands also if the reader has stopped.
    print(&format!("{document}\n"));
    ExitCode::from(64)
}

/// The reader can stop early, for example `head`. That is not a panic.
pub fn print(text: &str) -> ExitCode {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cannot write the result: {error}");
            ExitCode::from(1)
        }
    }
}

fn answer(name: &str, dry_run: bool, outcome: Result<Completed>) -> ExitCode {
    let (document, exit) = match outcome {
        Ok(completed) => {
            // A check that found something is a success with its own exit code.
            let exit = if completed.result["passed"] == false {
                2
            } else {
                0
            };
            let mut document = json!({
                "ok": true, "operation": name,
                "result": completed.result, "warnings": completed.warnings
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
            (document, exit)
        }
        Err(error) => (json!({"ok": false, "operation": name, "error": error}), 1),
    };
    let printed = print(&format!("{document}\n"));
    if exit == 0 || printed != ExitCode::SUCCESS {
        printed
    } else {
        ExitCode::from(exit)
    }
}

// ---- a call ----

struct Call {
    input: Option<String>,
    project: Option<String>,
    /// Field names and the text of their flags. A flag alone has none.
    fields: Vec<(String, Option<String>)>,
    options: Options,
}

/// An error is about the command line itself and leads to exit code 64.
fn parse(
    operation: &Operation,
    arguments: &[String],
    flags: bool,
) -> std::result::Result<Call, String> {
    let schema = operation.input_schema();
    let mut call = Call {
        input: None,
        project: None,
        fields: Vec::new(),
        options: Options::default(),
    };
    let mut dry_run = None;
    let mut rest = arguments.iter().peekable();
    while let Some(argument) = rest.next() {
        let Some(flag) = argument.strip_prefix("--") else {
            if flags && operation.name() == "ops.describe" && call.fields.is_empty() {
                call.fields.push(("name".into(), Some(argument.clone())));
                continue;
            }
            return Err(format!("unexpected argument: {argument}"));
        };
        let field = flag.replace('-', "_");
        let property = schema["properties"].get(&field);
        let property = property.filter(|_| flags && !flag.contains('_'));
        let of_a_call = ["dry-run", "expect-revision", "input", "project"];
        if !of_a_call.contains(&flag) && property.is_none() {
            let names = schema["properties"].as_object().into_iter().flatten();
            let names: Vec<_> = names.map(|(name, _)| flag_name(name)).collect();
            let hint = if flags {
                did_you_mean(argument, names.iter().map(String::as_str))
            } else {
                "ops run takes the fields with --input".into()
            };
            return Err(format!("unknown option: {argument}. {hint}")
                .trim_end()
                .into());
        }
        let boolean = flag == "dry-run"
            || property
                .is_some_and(|property| types(resolve(&schema, property)).contains(&"boolean"));
        let value = if boolean {
            rest.next_if(|value| ["true", "false"].contains(&value.as_str()))
        } else {
            let value = rest.next_if(|value| !value.starts_with("--"));
            Some(value.ok_or_else(|| format!("{argument} requires a value"))?)
        };
        let value = value.cloned();
        let repeated = match flag {
            "input" => std::mem::replace(&mut call.input, value).is_some(),
            "project" => std::mem::replace(&mut call.project, value).is_some(),
            "dry-run" => dry_run.replace(value.as_deref() != Some("false")).is_some(),
            "expect-revision" => {
                let text = value.unwrap_or_default();
                let revision = text.parse().map_err(|_| {
                    format!("{argument} is a whole number from 0, not {}", quoted(&text))
                })?;
                call.options.expect_revision.replace(revision).is_some()
            }
            _ => {
                let repeated = call.fields.iter().any(|(name, _)| *name == field);
                call.fields.push((field, value));
                repeated
            }
        };
        if repeated {
            return Err(format!("duplicate option: {argument}"));
        }
    }
    call.options.dry_run = dry_run == Some(true);
    let name = operation.name();
    match (operation.project(), &call.project) {
        (ProjectUse::None, Some(_)) => Err(format!("{name} takes no --project")),
        (ProjectUse::New, Some(_)) if call.options.expect_revision.is_some() => Err(format!(
            "{name} makes a project, so it takes no --expect-revision"
        )),
        (ProjectUse::None, None) if call.options.expect_revision.is_some() => {
            Err(format!("{name} takes no --expect-revision"))
        }
        (ProjectUse::Required | ProjectUse::Unchecked | ProjectUse::New, None) => {
            Err(format!("--project is required for {name}"))
        }
        _ if flags && name == "ops.describe" && call.input.is_none() && call.fields.is_empty() => {
            Err("ops describe needs the name of an operation".into())
        }
        _ => Ok(call),
    }
}

fn execute(registry: &Registry, operation: &Operation, call: Call) -> ExitCode {
    let options = call.options;
    let mut stdio_serve = false;
    let outcome = (|| {
        let input = input(operation, &call)?;
        if operation.name() == "serve.run" && input.get("socket").is_none_or(Value::is_null) {
            stdio_serve = true;
        }
        let path = call.project.as_ref().map(Path::new);
        project::call(registry, operation.name(), input, path, options)
    })();
    if stdio_serve && outcome.is_ok() {
        return ExitCode::SUCCESS;
    }
    answer(operation.name(), options.dry_run, outcome)
}

fn invalid(path: &str, message: impl Into<String>) -> Error {
    Error::new(Code::InputInvalid, path, message)
}

/// The document of `--input`, with the other flags over its fields.
fn input(operation: &Operation, call: &Call) -> Result<Value> {
    let mut input = match &call.input {
        Some(source) => document(source)?,
        None => json!({}),
    };
    if call.fields.is_empty() {
        return Ok(input);
    }
    let Value::Object(fields) = &mut input else {
        return Err(invalid("", "the input is not an object"));
    };
    let schema = operation.input_schema();
    for (name, text) in &call.fields {
        let value = match text {
            Some(text) => value(
                &schema,
                &schema["properties"][name],
                &format!("/{name}"),
                text,
            )?,
            None => Value::Bool(true),
        };
        fields.insert(name.clone(), value);
    }
    Ok(input)
}

fn document(source: &str) -> Result<Value> {
    let bytes = if source.trim_start().starts_with('{') {
        source.as_bytes().to_vec()
    } else {
        let name = source.strip_prefix('@').unwrap_or(source);
        read(source, name)
            .map_err(|error| invalid("", format!("cannot read the input {name:?}: {error}")))?
    };
    if bytes.len() > MAX_INPUT_BYTES {
        let message = format!("the input is over {MAX_INPUT_BYTES} bytes");
        return Err(Error::new(Code::LimitExceeded, "", message));
    }
    formora_core::json::value_from_slice(&bytes)
        .map_err(|error| invalid("", format!("the input is not JSON: {error}")))
}

/// At most one byte over the limit.
fn read(source: &str, file: &str) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let limit = MAX_INPUT_BYTES as u64 + 1;
    if source == "-" {
        std::io::stdin()
            .lock()
            .take(limit)
            .read_to_end(&mut bytes)?;
    } else {
        std::fs::File::open(file)?
            .take(limit)
            .read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

/// The text of a flag as the type of its field. The registry checks the rest.
fn value(root: &Value, schema: &Value, path: &str, text: &str) -> Result<Value> {
    let mut forms = Vec::new();
    collect_forms(root, schema, 0, &mut forms);
    let form = |name: &str| forms.iter().find(|form| types(form).contains(&name));
    if form("object").is_some() && text.trim_start().starts_with('{') {
        return formora_core::json::value_from_slice(text.as_bytes())
            .map_err(|error| invalid(path, format!("the value is not JSON: {error}")));
    }
    if form("string").is_some() {
        return Ok(text.into());
    }
    if form("number").or(form("integer")).is_some() {
        let number = formora_core::json::value_from_slice(text.as_bytes()).ok();
        return number
            .filter(Value::is_number)
            .ok_or_else(|| invalid(path, format!("{} is not a number", quoted(text))));
    }
    if let Some(list) = form("array").filter(|_| !text.trim_start().starts_with('[')) {
        let item = resolve(root, &list["items"]);
        if ["string", "number", "integer"]
            .iter()
            .any(|name| types(item).contains(name))
        {
            let items = text.split(',').enumerate();
            return items
                .map(|(i, text)| value(root, item, &format!("{path}/{i}"), text))
                .collect();
        }
    }
    formora_core::json::value_from_slice(text.as_bytes())
        .map_err(|error| invalid(path, format!("the value is not JSON: {error}")))
}

/// The schema itself, or the variants that it permits (bounded recursion for `Option<Union>`).
fn collect_forms<'a>(root: &'a Value, schema: &'a Value, depth: usize, forms: &mut Vec<&'a Value>) {
    if depth > 8 {
        return;
    }
    let schema = resolve(root, schema);
    match schema["anyOf"].as_array().or(schema["oneOf"].as_array()) {
        Some(variants) => {
            for variant in variants {
                collect_forms(root, variant, depth + 1, forms);
            }
        }
        None => forms.push(schema),
    }
}

// ---- help ----

fn flag_name(field: &str) -> String {
    format!("--{}", field.replace('_', "-"))
}

fn domain_help(domain: &str, operations: &[&Operation], more: &str) -> String {
    let mut text = format!("formora {domain} ACTION [options]\n\n");
    for operation in operations {
        let verb = operation.verb().replace('_', "-");
        writeln!(text, "  {verb:<18} {}", operation.summary()).expect("a String accepts text");
    }
    text.push_str(more);
    writeln!(text, "\nSee: formora {domain} ACTION --help").expect("a String accepts text");
    text
}

fn help(operation: &Operation) -> String {
    let schema = operation.input_schema();
    let nothing = Map::new();
    let properties = schema["properties"].as_object().unwrap_or(&nothing);
    let required = |name: &str| {
        let names = schema["required"].as_array();
        names.is_some_and(|names| names.iter().any(|n| n == name))
    };
    let mut options = Vec::new();
    let project = match operation.project() {
        ProjectUse::Required | ProjectUse::Unchecked => Some("The folder of the project."),
        ProjectUse::New => Some("The folder to make for the project. Nothing may exist there."),
        ProjectUse::None => None,
    };
    if let Some(meaning) = project {
        options.push((
            "--project FOLDER".to_owned(),
            format!("{meaning} Required."),
        ));
    }
    // The required fields first.
    for wanted in [true, false] {
        for (name, property) in properties
            .iter()
            .filter(|(name, _)| required(name) == wanted)
        {
            let mut meaning = property["description"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            match property.get("default") {
                _ if wanted => meaning.push_str(" Required."),
                None | Some(Value::Null) => {}
                Some(default) => {
                    write!(meaning, " Default: {default}").expect("a String accepts text");
                }
            }
            let option = format!("{} ({})", flag_name(name), type_of(&schema, property));
            options.push((option, meaning));
        }
    }
    options.push((
        "--input JSON|FILE|-".into(),
        "All fields as one JSON object. The flags above replace its fields.".into(),
    ));
    if operation.effect() == Effect::Edit {
        options.push((
            "--dry-run".into(),
            "Report the changes and save nothing.".into(),
        ));
    }
    if matches!(
        operation.project(),
        ProjectUse::Required | ProjectUse::Unchecked
    ) {
        options.push((
            "--expect-revision N".into(),
            "Fail if the project does not have this revision.".into(),
        ));
    }
    let command = command_name(operation);
    let effect = match operation.effect() {
        _ if operation.project() == ProjectUse::New => "It makes a project.",
        Effect::Query => "It changes nothing.",
        Effect::Edit => "It changes the project.",
        Effect::External => "It writes files outside the project.",
    };
    let mut text = format!(
        "formora {command} [options]\n\n{}. {effect}\n",
        operation.summary()
    );
    for (option, meaning) in options {
        write!(text, "\n  {option}\n      {}\n", meaning.replace('\n', " "))
            .expect("a String accepts text");
    }
    write!(
        text,
        "\nA list is 4,3,0.1 or a JSON array. An object is JSON.\nSee: formora ops describe {}\n",
        operation.name()
    )
    .expect("a String accepts text");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_field_can_have_the_flag_of_an_old_command() {
        for flag in OLD_FLAGS {
            assert!(
                formora::operation::RESERVED_FIELDS.contains(&&flag[2..]),
                "{flag}"
            );
        }
    }
}

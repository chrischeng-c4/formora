use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

const BLENDER: &str = "https://docs.blender.org/manual/en/5.2/modeling/bevel.html";
const UNREAL: &str =
    "https://dev.epicgames.com/documentation/unreal-engine/bevel?application_version=5.8";

const COMMANDS: [&str; 21] = [
    "scene init",
    "scene inspect",
    "scene apply",
    "scene serve",
    "scene schema",
    "scene diagnose",
    "mcp",
    "preview",
    "render",
    "render-glb",
    "preview-glb",
    "model schema",
    "model import",
    "material schema",
    "material inspect",
    "material sample",
    "material import",
    "baseline check",
    "parity check",
    "parity list",
    "usd export",
];

// The tests that the fixture rows can name.
const SAMPLE: &str = r#"
#[test]
fn proves_it() {}

#[test]
// A reason between the attribute and the function.
#[cfg(unix)]
pub fn proves_it_too() {}

mod nested {
    #[test]
    fn inside_a_module() {}
}

fn helper() {}

// #[test]
// fn commented_out() {}
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new(rows: &[Value]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-parity-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for directory in ["docs/parity", "baseline", "tests"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let fixture = Self(root);
        fixture.write("tests/sample.rs", SAMPLE);
        fixture.write(
            "baseline/inventory.json",
            &json!({"schema_version":1,"complete_products":[],"sources":[{"url":BLENDER},{"url":UNREAL}]})
                .to_string(),
        );
        fixture.table(rows);
        fixture
    }

    fn write(&self, path: &str, text: &str) {
        fs::write(self.0.join(path), text).unwrap();
    }

    fn table(&self, rows: &[Value]) {
        self.write(
            "docs/parity/capabilities.json",
            &json!({"schema_version":1,"reference":{"blender":"5.2.3","unreal":"5.8.4"},"capabilities":rows})
                .to_string(),
        );
    }

    fn run(&self, args: &[&str]) -> Output {
        formora(&[args, &["--root", self.0.to_str().unwrap()]].concat())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn formora(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(args)
        .output()
        .unwrap()
}

fn document(output: &Output, exit: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("standard output is one JSON document")
}

fn row(id: &str) -> Value {
    json!({
        "id":id,"version":"0.2","title":"Bevel","required":true,"status":"missing",
        "blender":{"feature":"Bevel","url":BLENDER},"unreal":{"feature":"Bevel","url":UNREAL},
        "today":"","gap":"all of it","issue":137,"operations":[],"tests":[]
    })
}

fn with(mut row: Value, field: &str, value: Value) -> Value {
    row[field] = value;
    row
}

fn done(id: &str) -> Value {
    let row = with(row(id), "status", json!("done"));
    let row = with(row, "operations", json!(["scene apply", "scene_apply"]));
    with(row, "tests", json!(["tests/sample.rs::proves_it"]))
}

/// The problems of a check that found some, as `(code, id)`.
fn problems(fixture: &Fixture) -> Vec<(String, String)> {
    let value = document(&fixture.run(&["parity", "check"]), 2);
    assert_eq!(value["ok"], true);
    assert_eq!(value["operation"], "parity.check");
    assert_eq!(value["result"]["passed"], false);
    value["result"]["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            assert!(!p["detail"].as_str().unwrap().is_empty());
            (
                p["code"].as_str().unwrap().into(),
                p["id"].as_str().unwrap().into(),
            )
        })
        .collect()
}

fn problem(code: &str, id: &str) -> (String, String) {
    (code.into(), id.into())
}

#[test]
fn the_table_of_this_repository_passes() {
    let value = document(
        &formora(&[
            "parity",
            "check",
            "--root",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
        ]),
        0,
    );
    assert_eq!(value["ok"], true);
    assert_eq!(value["operation"], "parity.check");
    assert_eq!(value["result"]["passed"], true);
    assert_eq!(value["result"]["problems"], json!([]));
    assert_eq!(value["warnings"], json!([]));
    assert_eq!(value["result"]["capabilities"], repository_rows().len());
}

#[test]
fn a_done_row_with_real_operations_and_tests_passes_and_is_counted() {
    let partial = with(row("mesh.cut"), "status", json!("partial"));
    let module = with(
        done("mesh.inset"),
        "tests",
        json!([
            "tests/sample.rs::proves_it_too",
            "tests/sample.rs::inside_a_module"
        ]),
    );
    let fixture = Fixture::new(&[done("mesh.bevel"), module, partial, row("mesh.boolean")]);
    let value = document(&fixture.run(&["parity", "check"]), 0);
    assert_eq!(
        value["result"],
        json!({"passed":true,"capabilities":4,"done":2,"partial":1,"missing":1,"problems":[]})
    );
}

#[test]
fn a_done_row_needs_an_operation_that_the_binary_has() {
    for operations in [
        json!([]),
        json!(["mesh.bevel"]),
        json!(["scene"]),
        json!(["scene_apply", "scene apply "]),
    ] {
        let fixture = Fixture::new(&[with(done("mesh.bevel"), "operations", operations.clone())]);
        assert_eq!(
            problems(&fixture),
            [problem("parity.missing_operation", "mesh.bevel")],
            "{operations}"
        );
    }
}

#[test]
fn a_done_row_needs_a_test_that_is_in_the_source() {
    let fixture = Fixture::new(&[with(done("mesh.bevel"), "tests", json!([]))]);
    assert_eq!(
        problems(&fixture),
        [problem("parity.missing_test", "mesh.bevel")]
    );
    for reference in [
        "tests/sample.rs::no_such_test",
        "tests/sample.rs::proves",
        "tests/sample.rs::helper",
        "tests/sample.rs::commented_out",
        "tests/absent.rs::proves_it",
        "tests/sample.rs",
        "tests/sample.rs::",
        "::proves_it",
        "",
        "tests::proves_it",
        "tests/../tests/sample.rs::proves_it",
        "../sample.rs::proves_it",
    ] {
        fixture.table(&[with(done("mesh.bevel"), "tests", json!([reference]))]);
        assert_eq!(
            problems(&fixture),
            [problem("parity.missing_test", "mesh.bevel")],
            "{reference:?}"
        );
    }
    let absolute = format!("{}::proves_it", fixture.0.join("tests/sample.rs").display());
    fixture.table(&[with(done("mesh.bevel"), "tests", json!([absolute]))]);
    assert_eq!(
        problems(&fixture),
        [problem("parity.missing_test", "mesh.bevel")]
    );
}

#[test]
fn a_test_is_only_read_from_a_rust_file_of_bounded_size() {
    let fixture = Fixture::new(&[with(
        done("mesh.bevel"),
        "tests",
        json!(["tests/sample.txt::proves_it"]),
    )]);
    fixture.write("tests/sample.txt", SAMPLE);
    assert_eq!(
        problems(&fixture),
        [problem("parity.missing_test", "mesh.bevel")]
    );
    fixture.table(&[done("mesh.bevel")]);
    fixture.write(
        "tests/sample.rs",
        &format!("{SAMPLE}{}", " ".repeat(4 * 1024 * 1024)),
    );
    assert_eq!(
        problems(&fixture),
        [problem("parity.missing_test", "mesh.bevel")]
    );
}

#[cfg(unix)]
#[test]
fn a_test_file_that_links_outside_the_repository_does_not_count() {
    let outside = Fixture::new(&[]);
    let fixture = Fixture::new(&[with(
        done("mesh.bevel"),
        "tests",
        json!(["tests/link.rs::proves_it"]),
    )]);
    std::os::unix::fs::symlink(
        outside.0.join("tests/sample.rs"),
        fixture.0.join("tests/link.rs"),
    )
    .unwrap();
    assert_eq!(
        problems(&fixture),
        [problem("parity.missing_test", "mesh.bevel")]
    );
}

#[test]
fn names_in_rows_that_are_not_done_must_exist_too() {
    let row = with(row("mesh.bevel"), "status", json!("partial"));
    let row = with(row, "operations", json!(["mesh bevel"]));
    let row = with(row, "tests", json!(["tests/sample.rs::no_such_test"]));
    let fixture = Fixture::new(&[row]);
    assert_eq!(
        problems(&fixture),
        [
            problem("parity.missing_operation", "mesh.bevel"),
            problem("parity.missing_test", "mesh.bevel")
        ]
    );
}

#[test]
fn duplicate_ids_unknown_statuses_and_gaps_without_an_issue_have_their_own_codes() {
    let fixture = Fixture::new(&[row("mesh.bevel"), row("mesh.bevel")]);
    assert_eq!(
        problems(&fixture),
        [problem("parity.duplicate_id", "mesh.bevel")]
    );
    for status in ["planned", "Done", ""] {
        fixture.table(&[with(row("mesh.bevel"), "status", json!(status))]);
        assert_eq!(
            problems(&fixture),
            [problem("parity.unknown_status", "mesh.bevel")],
            "{status:?}"
        );
    }
    for status in ["partial", "missing"] {
        let gap = with(row("mesh.bevel"), "status", json!(status));
        let gap = with(gap, "issue", Value::Null);
        fixture.table(std::slice::from_ref(&gap));
        assert_eq!(
            problems(&fixture),
            [problem("parity.missing_issue", "mesh.bevel")],
            "{status}"
        );
        fixture.table(&[with(gap, "required", json!(false))]);
        document(&fixture.run(&["parity", "check"]), 0);
    }
    fixture.table(&[with(done("mesh.bevel"), "issue", Value::Null)]);
    document(&fixture.run(&["parity", "check"]), 0);
}

#[test]
fn a_source_url_must_be_in_the_inventory() {
    for product in ["blender", "unreal"] {
        for url in [
            "https://docs.blender.org/manual/en/5.2/modeling/other.html".to_owned(),
            format!("{BLENDER}#part"),
            String::new(),
        ] {
            let fixture = Fixture::new(&[with(
                row("mesh.bevel"),
                product,
                json!({"feature":"Bevel","url":url}),
            )]);
            assert_eq!(
                problems(&fixture),
                [problem("parity.unknown_source", "mesh.bevel")],
                "{product} {url:?}"
            );
        }
    }
    let neither = with(row("mesh.bevel"), "blender", Value::Null);
    let fixture = Fixture::new(&[with(neither, "unreal", Value::Null)]);
    document(&fixture.run(&["parity", "check"]), 0);
}

#[test]
fn every_problem_is_reported_in_row_order_and_the_same_way_each_time() {
    let fixture = Fixture::new(&[
        with(row("mesh.cut"), "issue", Value::Null),
        with(row("mesh.bevel"), "status", json!("planned")),
    ]);
    assert_eq!(
        problems(&fixture),
        [
            problem("parity.missing_issue", "mesh.cut"),
            problem("parity.unknown_status", "mesh.bevel")
        ]
    );
    assert_eq!(
        fixture.run(&["parity", "check"]).stdout,
        fixture.run(&["parity", "check"]).stdout
    );
}

fn assert_error(output: &Output, operation: &str, code: &str, path: &str) {
    let value = document(output, 1);
    assert_eq!(value["ok"], false);
    assert_eq!(value["operation"], operation);
    assert_eq!(value["error"]["code"], code, "{value}");
    assert_eq!(value["error"]["path"], path);
    for field in ["message", "hint"] {
        assert!(!value["error"][field].as_str().unwrap().is_empty());
    }
}

#[test]
fn an_invalid_table_is_an_error_for_both_commands() {
    let table = "docs/parity/capabilities.json";
    let fixture = Fixture::new(&[]);
    let mut without_status = row("mesh.bevel");
    without_status.as_object_mut().unwrap().remove("status");
    let texts = [
        String::new(),
        "not json".to_owned(),
        "[]".to_owned(),
        "[".repeat(100_000),
        json!({"schema_version":2,"reference":{"blender":"5.2.3","unreal":"5.8.4"},"capabilities":[]})
            .to_string(),
        json!({"schema_version":1,"capabilities":[]}).to_string(),
    ];
    let rows = [
        without_status,
        with(row("mesh.bevel"), "surprise", json!(true)),
        with(row("mesh.bevel"), "issue", json!(-1)),
        with(row("mesh.bevel"), "required", json!("yes")),
        with(row("mesh.bevel"), "operations", json!("scene apply")),
    ];
    let check = |fixture: &Fixture| {
        for action in ["check", "list"] {
            assert_error(
                &fixture.run(&["parity", action]),
                &format!("parity.{action}"),
                "parity.invalid_file",
                table,
            );
        }
    };
    for text in texts {
        fixture.write(table, &text);
        check(&fixture);
    }
    for row in rows {
        fixture.table(&[row]);
        check(&fixture);
    }
}

#[test]
fn absent_and_oversized_files_are_errors() {
    let table = "docs/parity/capabilities.json";
    let inventory = "baseline/inventory.json";
    let fixture = Fixture::new(&[row("mesh.bevel")]);

    fixture.write(table, &" ".repeat(4 * 1024 * 1024 + 1));
    assert_error(
        &fixture.run(&["parity", "check"]),
        "parity.check",
        "parity.file_too_large",
        table,
    );
    fs::remove_file(fixture.0.join(table)).unwrap();
    assert_error(
        &fixture.run(&["parity", "list"]),
        "parity.list",
        "parity.unreadable_file",
        table,
    );

    fixture.table(&[row("mesh.bevel")]);
    fixture.write(inventory, &" ".repeat(16 * 1024 * 1024 + 1));
    assert_error(
        &fixture.run(&["parity", "check"]),
        "parity.check",
        "parity.file_too_large",
        inventory,
    );
    fixture.write(inventory, "{}");
    assert_error(
        &fixture.run(&["parity", "check"]),
        "parity.check",
        "parity.invalid_file",
        inventory,
    );
    fs::remove_file(fixture.0.join(inventory)).unwrap();
    assert_error(
        &fixture.run(&["parity", "check"]),
        "parity.check",
        "parity.unreadable_file",
        inventory,
    );
    // A list does not need the inventory.
    document(&fixture.run(&["parity", "list"]), 0);
}

fn listed(fixture: &Fixture, filters: &[&str]) -> Vec<String> {
    let value = document(&fixture.run(&[&["parity", "list"], filters].concat()), 0);
    assert_eq!(value["ok"], true);
    assert_eq!(value["operation"], "parity.list");
    assert_eq!(value["warnings"], json!([]));
    let rows = value["result"]["capabilities"].as_array().unwrap();
    assert_eq!(value["result"]["total"], rows.len());
    rows.iter()
        .map(|r| r["id"].as_str().unwrap().into())
        .collect()
}

#[test]
fn list_filters_by_version_domain_and_status() {
    let rows = [
        with(row("mesh.cut"), "status", json!("partial")),
        with(row("meshes.other"), "version", json!("0.3")),
        with(row("mesh.bevel"), "version", json!("0.3")),
        row("scene.query"),
    ];
    let fixture = Fixture::new(&rows);
    let value = document(&fixture.run(&["parity", "list"]), 0);
    assert_eq!(value["result"]["capabilities"], json!(rows));
    assert_eq!(
        listed(&fixture, &["--version", "0.3"]),
        ["meshes.other", "mesh.bevel"]
    );
    assert_eq!(
        listed(&fixture, &["--domain", "mesh"]),
        ["mesh.cut", "mesh.bevel"]
    );
    assert_eq!(listed(&fixture, &["--status", "partial"]), ["mesh.cut"]);
    assert_eq!(
        listed(
            &fixture,
            &[
                "--status",
                "missing",
                "--domain",
                "mesh",
                "--version",
                "0.3"
            ]
        ),
        ["mesh.bevel"]
    );
    for filters in [
        ["--version", "9.9"],
        ["--domain", "me"],
        ["--status", "done"],
    ] {
        assert!(listed(&fixture, &filters).is_empty(), "{filters:?}");
    }
}

#[test]
fn a_wrong_command_line_exits_64_without_a_document() {
    for args in [
        &["parity"][..],
        &["parity", "frobnicate"],
        &["parity", "check", "--surprise"],
        &["parity", "check", "--root"],
        &["parity", "check", "--root", ".", "--root", "."],
        &["parity", "check", "--status", "done"],
        &["parity", "list", "--status", "finished"],
        &["parity", "list", "--version"],
        &["parity", "list", "--domain", "--status"],
    ] {
        let output = formora(args);
        assert_eq!(output.status.code(), Some(64), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("parity"),
            "{args:?}"
        );
    }
}

#[test]
fn operations_are_exactly_the_commands_and_mcp_tools_of_the_binary() {
    let mut expected: BTreeSet<String> = COMMANDS.iter().map(|c| c.to_string()).collect();
    for tool in formora::agent::tools().as_array().unwrap() {
        expected.insert(tool["name"].as_str().unwrap().into());
    }
    assert_eq!(formora::parity::operations(), expected);
    // Each command is one that the binary parses: it gets as far as its options.
    for command in COMMANDS {
        let mut args: Vec<_> = command.split(' ').collect();
        args.push("--no-such-option");
        let output = formora(&args);
        assert_eq!(output.status.code(), Some(64), "{command}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().next().unwrap_or_default();
        assert!(
            reason.contains("--no-such-option"),
            "{command} is not a command: {reason}"
        );
    }
}

fn repository_file(path: &str) -> String {
    fs::read_to_string(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join(path))
        .unwrap()
}

fn repository_rows() -> Vec<Value> {
    let table: Value =
        serde_json::from_str(&repository_file("docs/parity/capabilities.json")).unwrap();
    table["capabilities"].as_array().unwrap().clone()
}

fn section<'a>(page: &'a str, heading: &str) -> &'a str {
    let start = page
        .find(&format!("\n## {heading}\n"))
        .unwrap_or_else(|| panic!("no section {heading}"))
        + 1;
    let end = page[start + 3..]
        .find("\n## ")
        .map_or(page.len(), |i| start + 3 + i);
    &page[start..end]
}

/// The capability IDs that a text names in backticks.
fn named(text: &str) -> BTreeSet<&str> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .filter(|name| name.contains('.') && !name.ends_with(".json"))
        .collect()
}

fn ids(rows: &[Value], keep: impl Fn(&Value) -> bool) -> BTreeSet<&str> {
    rows.iter()
        .filter(|r| keep(r))
        .map(|r| r["id"].as_str().unwrap())
        .collect()
}

#[test]
fn the_counts_of_the_gap_analysis_match_the_table() {
    let rows = repository_rows();
    let page = repository_file("docs/parity/gap-analysis.md");
    // [done, partial, missing, total, not planned]
    let mut expected: BTreeMap<String, [usize; 5]> = BTreeMap::new();
    for r in &rows {
        for area in [r["version"].as_str().unwrap(), "All"] {
            let counts = expected.entry(area.into()).or_default();
            let status = ["done", "partial", "missing"]
                .iter()
                .position(|s| r["status"] == *s)
                .unwrap();
            counts[status] += 1;
            counts[3] += 1;
            counts[4] += usize::from(r["required"] == false);
        }
    }
    let mut actual = BTreeMap::new();
    for line in section(&page, "Summary").lines() {
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() != 6 || cells[1].parse::<usize>().is_err() {
            continue;
        }
        let area = cells[0].split(' ').next().unwrap().to_owned();
        let counts: [usize; 5] = std::array::from_fn(|i| cells[i + 1].parse().unwrap());
        assert!(actual.insert(area, counts).is_none(), "{line}");
    }
    assert_eq!(actual, expected);
    assert_eq!(
        page.contains("No row is done yet."),
        expected["All"][0] == 0
    );
}

#[test]
fn the_lists_of_the_gap_analysis_match_the_table() {
    let rows = repository_rows();
    let page = repository_file("docs/parity/gap-analysis.md");
    assert_eq!(
        named(section(&page, "What works today")),
        ids(&rows, |r| r["status"] != "missing")
    );
    assert_eq!(
        named(section(&page, "Out of scope")),
        ids(&rows, |r| r["required"] == false)
    );
    let mut versions = Vec::new();
    for part in section(&page, "Biggest gaps").split("\n### ").skip(1) {
        let version = part.split(' ').next().unwrap();
        versions.push(version);
        assert_eq!(
            named(part),
            ids(&rows, |r| r["version"] == version
                && r["status"] == "missing"
                && r["required"] == true),
            "{version}"
        );
    }
    let mut roadmap: Vec<_> = rows
        .iter()
        .map(|r| r["version"].as_str().unwrap())
        .collect();
    roadmap.sort_unstable();
    roadmap.dedup();
    assert_eq!(versions, roadmap);
}

// Source that looks like a test and is not one, around tests that are.
const TRICKY: &str = r##"
/* outer /* nested */
#[test]
fn in_a_block_comment() {}
*/
const TEXT: &str = "a \" quote
#[test]
fn in_a_string() {}";
const RAW: &str = r#"a " quote
#[test]
fn in_a_raw_string() {}"#;
const BYTES: &[u8] = br"#[test] fn in_a_byte_string() {}";
const QUOTES: [char; 4] = ['"', '\'', '\u{22}', 'é'];
fn lifetime<'a>(x: &'a str) -> &'a str { x }

#[test]
#[should_panic(expected = "[fn not_this]")]
pub(crate) async unsafe extern "C" fn after_more_attributes() {}

#[test]
struct NotAFunction;
fn after_a_struct() {}

#[cfg(test)]
fn only_configured() {}

#[test]
fn ñame() {}
"##;

#[test]
fn only_real_test_functions_count() {
    let fixture = Fixture::new(&[]);
    fixture.write("tests/tricky.rs", TRICKY);
    let reference = |name: &str| json!(format!("tests/tricky.rs::{name}"));
    let real = ["after_more_attributes", "ñame"].map(reference);
    fixture.table(&[with(done("mesh.bevel"), "tests", json!(real))]);
    document(&fixture.run(&["parity", "check"]), 0);
    for name in [
        "in_a_block_comment",
        "in_a_string",
        "in_a_raw_string",
        "in_a_byte_string",
        "lifetime",
        "not_this",
        "after_a_struct",
        "only_configured",
    ] {
        fixture.table(&[with(done("mesh.bevel"), "tests", json!([reference(name)]))]);
        assert_eq!(
            problems(&fixture),
            [problem("parity.missing_test", "mesh.bevel")],
            "{name}"
        );
    }
}

#[test]
fn broken_source_is_read_without_a_panic() {
    let fixture = Fixture::new(&[done("mesh.bevel")]);
    for end in [
        "\"open",
        "\"\\",
        "\"\\é",
        "r##\"open\"#",
        "/* open",
        "/*é",
        "'",
        "'\\",
        "'\\é",
        "#[",
        "#[test] fn",
    ] {
        fixture.write("tests/sample.rs", &format!("{SAMPLE}{end}"));
        document(&fixture.run(&["parity", "check"]), 0);
    }
    fs::write(fixture.0.join("tests/sample.rs"), [0xff, 0xfe]).unwrap();
    assert_eq!(
        problems(&fixture),
        [problem("parity.missing_test", "mesh.bevel")]
    );
}

#[test]
fn a_duplicate_key_or_a_directory_is_an_error() {
    let table = "docs/parity/capabilities.json";
    let fixture = Fixture::new(&[]);
    fixture.write(
        table,
        r#"{"schema_version":1,"reference":{"blender":"1","unreal":"1"},"capabilities":[],"capabilities":[]}"#,
    );
    assert_error(
        &fixture.run(&["parity", "check"]),
        "parity.check",
        "parity.invalid_file",
        table,
    );
    fs::remove_file(fixture.0.join(table)).unwrap();
    fs::create_dir(fixture.0.join(table)).unwrap();
    assert_error(
        &fixture.run(&["parity", "list"]),
        "parity.list",
        "parity.unreadable_file",
        table,
    );
}

#[test]
fn a_reader_that_stops_early_is_not_a_panic() {
    // More than a pipe holds, so that the write cannot finish before the pipe closes.
    let long = with(row("mesh.bevel"), "gap", json!("x".repeat(1024 * 1024)));
    let fixture = Fixture::new(&[long]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["parity", "list", "--root", fixture.0.to_str().unwrap()])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("cannot write the result"));
}

#[test]
fn a_file_is_read_once_however_its_path_is_spelled_and_the_total_is_bounded() {
    let big = format!("{SAMPLE}//{}\n", " ".repeat(3_500_000));
    let spellings: Vec<_> = (1..=20)
        .map(|n| json!(format!("tests{}big.rs::proves_it", "/".repeat(n))))
        .chain([json!("tests/./big.rs::proves_it")])
        .collect();
    let fixture = Fixture::new(&[with(done("mesh.bevel"), "tests", json!(spellings))]);
    fixture.write("tests/big.rs", &big);
    document(&fixture.run(&["parity", "check"]), 0);

    let files: Vec<_> = (0..5)
        .map(|n| {
            fixture.write(&format!("tests/big{n}.rs"), &big);
            json!(format!("tests/big{n}.rs::proves_it"))
        })
        .collect();
    fixture.table(&[with(done("mesh.bevel"), "tests", json!(files))]);
    assert_error(
        &fixture.run(&["parity", "check"]),
        "parity.check",
        "parity.file_too_large",
        "docs/parity/capabilities.json",
    );
}

#[test]
fn an_invalid_row_is_named_with_its_field() {
    let mut without_gap = row("mesh.cut");
    without_gap.as_object_mut().unwrap().remove("gap");
    for (bad, field) in [
        (without_gap, "gap"),
        (with(row("mesh.cut"), "required", json!("yes")), "required"),
        (with(row("mesh.cut"), "surprise", json!(1)), "surprise"),
        (
            with(
                row("mesh.cut"),
                "unreal",
                json!({"feature":"Bevel","url":7}),
            ),
            "unreal.url",
        ),
    ] {
        let fixture = Fixture::new(&[row("mesh.bevel"), bad]);
        let value = document(&fixture.run(&["parity", "check"]), 1);
        let message = value["error"]["message"].as_str().unwrap();
        for part in ["capabilities[1]", "mesh.cut", field] {
            assert!(message.contains(part), "{part}: {message}");
        }
    }
}

#[test]
fn an_array_is_not_taken_for_an_object_and_an_id_has_a_bounded_length() {
    let table = "docs/parity/capabilities.json";
    let fixture = Fixture::new(&[]);
    let as_array = json!([
        "mesh.bevel",
        "0.2",
        "Bevel",
        false,
        "missing",
        null,
        null,
        "",
        "",
        null,
        [],
        []
    ]);
    let whole = json!([1, ["x", "y"], []]).to_string();
    let reference = json!({"schema_version":1,"reference":["1","1"],"capabilities":[]}).to_string();
    let check = |fixture: &Fixture| {
        for action in ["check", "list"] {
            assert_error(
                &fixture.run(&["parity", action]),
                &format!("parity.{action}"),
                "parity.invalid_file",
                table,
            );
        }
    };
    for text in [whole, reference] {
        fixture.write(table, &text);
        check(&fixture);
    }
    for bad in [
        as_array,
        with(row("mesh.bevel"), "blender", json!(["Bevel", BLENDER])),
        // Each problem of a row repeats its id.
        row(&format!("mesh.{}", "x".repeat(124))),
    ] {
        fixture.table(&[bad]);
        check(&fixture);
    }
    fixture.table(&[row(&format!("mesh.{}", "x".repeat(123)))]);
    document(&fixture.run(&["parity", "check"]), 0);
}

#[test]
fn ids_versions_issues_and_an_empty_table_are_checked() {
    let fixture = Fixture::new(&[]);
    assert_eq!(problems(&fixture), [problem("parity.empty_table", "")]);
    for id in [
        "",
        "mesh",
        "mesh.",
        ".bevel",
        "mesh..bevel",
        "Mesh.bevel",
        "mesh.be vel",
    ] {
        fixture.table(&[row(id)]);
        assert_eq!(problems(&fixture), [problem("parity.bad_id", id)], "{id:?}");
    }
    for version in ["", "banana", "0.0", "0.10", "1.0", "0.2 "] {
        fixture.table(&[with(row("mesh.bevel"), "version", json!(version))]);
        assert_eq!(
            problems(&fixture),
            [problem("parity.bad_version", "mesh.bevel")],
            "{version:?}"
        );
    }
    fixture.table(&[with(row("mesh.bevel"), "issue", json!(0))]);
    assert_eq!(
        problems(&fixture),
        [problem("parity.bad_issue", "mesh.bevel")]
    );
    fixture.table(&[
        with(row("mesh.a-b_2.c"), "version", json!("0.1")),
        with(row("mesh.d"), "version", json!("0.9")),
    ]);
    document(&fixture.run(&["parity", "check"]), 0);
}

#[test]
fn an_ignored_test_does_not_count_and_a_raw_name_is_read_whole() {
    let fixture = Fixture::new(&[]);
    fixture.write(
        "tests/more.rs",
        "#[test]\n#[ignore]\nfn after() {}\n#[ignore = \"slow\"]\n#[test]\nfn before() {}\n\
         #[test]\nfn r#try() {}\n",
    );
    let reference = |name: &str| json!([format!("tests/more.rs::{name}")]);
    fixture.table(&[with(done("mesh.bevel"), "tests", reference("try"))]);
    document(&fixture.run(&["parity", "check"]), 0);
    for name in ["after", "before", "r"] {
        fixture.table(&[with(done("mesh.bevel"), "tests", reference(name))]);
        assert_eq!(
            problems(&fixture),
            [problem("parity.missing_test", "mesh.bevel")],
            "{name}"
        );
    }
}

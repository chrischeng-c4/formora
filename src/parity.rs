//! The capability table in `docs/parity/`, checked against what the binary really has.
//!
//! See `docs/parity/parity-check.md` for the format, the commands and the codes.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const STATUSES: [&str; 3] = ["done", "partial", "missing"];

const TABLE: &str = "docs/parity/capabilities.json";
const INVENTORY: &str = "baseline/inventory.json";
const TABLE_LIMIT: u64 = 4 * 1024 * 1024;
const INVENTORY_LIMIT: u64 = 16 * 1024 * 1024;
const SOURCE_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    schema_version: u32,
    // Read so that a table without its product versions is rejected.
    #[serde(rename = "reference")]
    _reference: Reference,
    capabilities: Vec<Capability>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    #[serde(rename = "blender")]
    _blender: String,
    #[serde(rename = "unreal")]
    _unreal: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub id: String,
    pub version: String,
    pub title: String,
    pub required: bool,
    pub status: String,
    pub blender: Option<Counterpart>,
    pub unreal: Option<Counterpart>,
    pub today: String,
    pub gap: String,
    pub issue: Option<u64>,
    pub operations: Vec<String>,
    pub tests: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Counterpart {
    pub feature: String,
    pub url: String,
}

// The rest of the inventory belongs to `baseline check`.
#[derive(Debug, Deserialize)]
struct Inventory {
    schema_version: u32,
    sources: Vec<Source>,
}

#[derive(Debug, Deserialize)]
struct Source {
    url: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub passed: bool,
    pub capabilities: usize,
    pub done: usize,
    pub partial: usize,
    pub missing: usize,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Serialize)]
pub struct Problem {
    pub code: &'static str,
    pub id: String,
    pub detail: String,
}

/// Why there is nothing to report on.
#[derive(Debug, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub path: &'static str,
    pub hint: &'static str,
}

#[derive(Debug, Default)]
pub struct Filter {
    pub version: Option<String>,
    pub domain: Option<String>,
    pub status: Option<String>,
}

/// Every name that a row can give in `operations`: the commands and the MCP tools.
/// The operation registry (#125) replaces this list.
pub fn operations() -> BTreeSet<String> {
    let commands = [
        "scene init",
        "scene inspect",
        "scene apply",
        "scene serve",
        "scene schema",
        "mcp",
        "preview",
        "render",
        "model schema",
        "model import",
        "material schema",
        "material inspect",
        "material sample",
        "material import",
        "baseline check",
        "parity check",
        "parity list",
    ];
    let tools = crate::agent::tools();
    let tools = tools.as_array().expect("tools are a list");
    commands
        .into_iter()
        .chain(tools.iter().filter_map(|tool| tool["name"].as_str()))
        .map(str::to_owned)
        .collect()
}

pub fn list(root: &Path, filter: &Filter) -> Result<Vec<Capability>, Error> {
    let mut rows = table(root)?.capabilities;
    let matches =
        |wanted: &Option<String>, actual: &str| wanted.as_deref().is_none_or(|w| w == actual);
    rows.retain(|row| {
        let domain = row.id.split_once('.').map_or(row.id.as_str(), |(d, _)| d);
        matches(&filter.version, &row.version)
            && matches(&filter.domain, domain)
            && matches(&filter.status, &row.status)
    });
    Ok(rows)
}

pub fn check(root: &Path) -> Result<Report, Error> {
    let rows = table(root)?.capabilities;
    let inventory: Inventory = read(root, INVENTORY, INVENTORY_LIMIT)?;
    schema_version(INVENTORY, inventory.schema_version)?;
    let urls: BTreeSet<&str> = inventory.sources.iter().map(|s| s.url.as_str()).collect();
    let operations = operations();
    // Many rows name the same file, so each one is read once.
    let mut sources = BTreeMap::new();
    let mut ids = BTreeSet::new();
    let mut problems = Vec::new();
    let mut counts = [0; 3];
    for row in &rows {
        let mut problem = |code, detail: String| {
            problems.push(Problem {
                code,
                id: row.id.clone(),
                detail,
            });
        };
        if !ids.insert(row.id.as_str()) {
            problem("parity.duplicate_id", "an earlier row has this id".into());
        }
        let status = STATUSES.iter().position(|s| *s == row.status);
        match status {
            Some(index) => counts[index] += 1,
            None => problem(
                "parity.unknown_status",
                format!("status {:?} is not done, partial or missing", row.status),
            ),
        }
        let done = row.status == "done";
        if !done && status.is_some() && row.required && row.issue.is_none() {
            problem(
                "parity.missing_issue",
                "a required gap needs an issue".into(),
            );
        }
        for counterpart in [&row.blender, &row.unreal].into_iter().flatten() {
            if !urls.contains(counterpart.url.as_str()) {
                problem(
                    "parity.unknown_source",
                    format!("{:?} is not in {INVENTORY}", counterpart.url),
                );
            }
        }
        if done && row.operations.is_empty() {
            problem(
                "parity.missing_operation",
                "a done row needs an operation".into(),
            );
        }
        for name in &row.operations {
            if !operations.contains(name) {
                problem(
                    "parity.missing_operation",
                    format!("the binary has no operation {name:?}"),
                );
            }
        }
        if done && row.tests.is_empty() {
            problem("parity.missing_test", "a done row needs a test".into());
        }
        for reference in &row.tests {
            let found = reference.split_once("::").is_some_and(|(path, name)| {
                sources
                    .entry(path.to_owned())
                    .or_insert_with(|| tests_in(root, path))
                    .contains(name)
            });
            if !found {
                problem("parity.missing_test", format!("{reference} does not exist"));
            }
        }
    }
    let [done, partial, missing] = counts;
    Ok(Report {
        passed: problems.is_empty(),
        capabilities: rows.len(),
        done,
        partial,
        missing,
        problems,
    })
}

fn table(root: &Path) -> Result<Table, Error> {
    let table: Table = read(root, TABLE, TABLE_LIMIT)?;
    schema_version(TABLE, table.schema_version)?;
    Ok(table)
}

fn schema_version(path: &'static str, version: u32) -> Result<(), Error> {
    if version == 1 {
        return Ok(());
    }
    Err(invalid(path, format!("schema_version {version} is not 1")))
}

fn invalid(path: &'static str, message: String) -> Error {
    Error {
        code: "parity.invalid_file",
        message,
        path,
        hint: "correct the file; docs/parity/parity-check.md describes the table",
    }
}

fn read<T: DeserializeOwned>(root: &Path, path: &'static str, limit: u64) -> Result<T, Error> {
    let bytes = read_bounded(root, path, limit).map_err(|error| Error {
        code: "parity.unreadable_file",
        message: error.to_string(),
        path,
        hint: "pass the repository root with --root",
    })?;
    let bytes = bytes.ok_or_else(|| Error {
        code: "parity.file_too_large",
        message: format!("the file is over {limit} bytes"),
        path,
        hint: "make the file smaller",
    })?;
    crate::json::value_from_slice(&bytes)
        .and_then(serde_json::from_value)
        .map_err(|error| invalid(path, error.to_string()))
}

/// The bytes of a regular file inside `root`, or `None` if it is over `limit`.
fn read_bounded(root: &Path, relative: &str, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let file = local_file(root, relative)?;
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

fn local_file(root: &Path, relative: &str) -> std::io::Result<PathBuf> {
    let refuse = |why| std::io::Error::new(std::io::ErrorKind::InvalidInput, why);
    if !Path::new(relative)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(refuse("the path is not relative to the repository"));
    }
    let root = root.canonicalize()?;
    let path = root.join(relative).canonicalize()?;
    if !path.starts_with(root) {
        return Err(refuse("the path leaves the repository"));
    }
    // Opening a pipe would wait for a writer.
    if !path.is_file() {
        return Err(refuse("not a regular file"));
    }
    Ok(path)
}

/// The names of the `#[test]` functions of a Rust file; none if it cannot be used.
fn tests_in(root: &Path, path: &str) -> BTreeSet<String> {
    let text = Path::new(path)
        .extension()
        .is_some_and(|e| e == "rs")
        .then(|| read_bounded(root, path, SOURCE_LIMIT).ok().flatten())
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let Some(text) = text else {
        return BTreeSet::new();
    };
    test_names(&tokens(&text))
}

// One pass without recursion: the source can be anything.
fn test_names(tokens: &[&str]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut test = false;
    let mut brackets = 0_usize;
    for (at, token) in tokens.iter().enumerate() {
        match *token {
            "[" if brackets > 0 => brackets += 1,
            "]" if brackets > 0 => brackets -= 1,
            _ if brackets > 0 => {}
            "#" if tokens.get(at + 1) == Some(&"[") => {
                test |= tokens[at + 2..].starts_with(&["test", "]"]);
            }
            // The bracket that opens an attribute.
            "[" if at > 0 && tokens[at - 1] == "#" => brackets = 1,
            "fn" => {
                if test {
                    names.extend(tokens.get(at + 1).map(|name| (*name).to_owned()));
                }
                test = false;
            }
            // What can stand between the attribute and `fn`.
            "pub" | "async" | "unsafe" | "const" | "extern" | "crate" | "super" | "self" | "in"
            | "(" | ")" | ":" => {}
            _ => test = false,
        }
    }
    names
}

/// The words and punctuation of Rust source, without comments and literals, so that
/// a test that is commented out or quoted in a string does not count.
fn tokens(source: &str) -> Vec<&str> {
    let bytes = source.as_bytes();
    // Every byte of a non-ASCII character counts, so that no slice splits one.
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let rest = &source[at..];
        match bytes[at] {
            b'/' if rest.starts_with("//") => at += rest.find('\n').unwrap_or(rest.len()),
            b'/' if rest.starts_with("/*") => at += block_comment(rest),
            b'"' => at += string(rest),
            b'\'' => at += character(rest),
            b if word(b) => {
                let length = rest.bytes().take_while(|b| word(*b)).count();
                let name = &rest[..length];
                at += length;
                let hashes = bytes[at..].iter().take_while(|b| **b == b'#').count();
                if matches!(name, "r" | "br" | "cr") && bytes.get(at + hashes) == Some(&b'"') {
                    let body = &source[at + hashes + 1..];
                    let end = format!("\"{}", "#".repeat(hashes));
                    at = body
                        .find(&end)
                        .map_or(source.len(), |i| at + hashes + 1 + i + end.len());
                } else {
                    tokens.push(name);
                }
            }
            b => {
                if !b.is_ascii_whitespace() {
                    tokens.push(&rest[..1]);
                }
                at += 1;
            }
        }
    }
    tokens
}

/// The length of the block comment that `text` starts with. They nest.
fn block_comment(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut at, mut depth) = (0, 0_usize);
    while at + 1 < bytes.len() {
        match &bytes[at..at + 2] {
            b"/*" => depth += 1,
            b"*/" => depth -= 1,
            _ => {
                at += 1;
                continue;
            }
        }
        at += 2;
        if depth == 0 {
            return at;
        }
    }
    bytes.len()
}

/// The length of the string literal that `text` starts with.
fn string(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The length of the character literal that `text` starts with, or 1 for a lifetime.
fn character(text: &str) -> usize {
    let bytes = text.as_bytes();
    if bytes.get(1) == Some(&b'\\') {
        return text
            .get(3..)
            .and_then(|rest| rest.find('\''))
            .map_or(text.len(), |i| i + 4);
    }
    match text[1..].chars().next() {
        Some(c) if bytes.get(1 + c.len_utf8()) == Some(&b'\'') => c.len_utf8() + 2,
        _ => 1,
    }
}

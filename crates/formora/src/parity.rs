//! The capability table in `docs/parity/`, checked against what the binary really has.
//!
//! See `docs/parity/parity-check.md` for the format, the commands and the codes.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const STATUSES: [&str; 3] = ["done", "partial", "missing"];

const TABLE: &str = "docs/parity/capabilities.json";
const INVENTORY: &str = "baseline/inventory.json";
const TABLE_LIMIT: u64 = 4 * 1024 * 1024;
const INVENTORY_LIMIT: u64 = 16 * 1024 * 1024;
const SOURCE_LIMIT: u64 = 4 * 1024 * 1024;
// The table names the files, so their sum needs its own bound.
const SOURCES_LIMIT: u64 = 16 * 1024 * 1024;
// Every problem of a row repeats its id.
const ID_LIMIT: usize = 128;

struct Table {
    schema_version: u32,
    capabilities: Vec<Capability>,
}

#[derive(Debug, Serialize)]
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

#[derive(Debug, Serialize)]
pub struct Counterpart {
    pub feature: String,
    pub url: String,
}

/// A JSON object that is decoded one field at a time, so that an error can name the field.
/// A derived decoder would not, and it also takes an array for a struct.
struct Fields {
    at: String,
    // Stands before the name of each field of a nested object.
    prefix: String,
    map: Map<String, Value>,
}

impl Fields {
    fn new(at: String, value: Value) -> Result<Self, String> {
        match value {
            Value::Object(map) => Ok(Self {
                at,
                prefix: String::new(),
                map,
            }),
            _ => Err(format!("{at}: not a JSON object")),
        }
    }

    fn take<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, String> {
        let value = self.map.remove(name);
        let absent = value.is_none();
        // An absent field decodes as null, which only an optional field accepts.
        serde_json::from_value(value.unwrap_or_default()).map_err(|error| {
            let (at, prefix) = (&self.at, &self.prefix);
            if absent {
                format!("{at}: missing field `{prefix}{name}`")
            } else {
                format!("{at}: {prefix}{name}: {error}")
            }
        })
    }

    fn end(self) -> Result<(), String> {
        match self.map.keys().next() {
            Some(name) => Err(format!(
                "{}: unknown field `{}{name}`",
                self.at, self.prefix
            )),
            None => Ok(()),
        }
    }
}

fn decode_table(value: Value) -> Result<Table, String> {
    let mut fields = Fields::new("the table".into(), value)?;
    let schema_version = fields.take("schema_version")?;
    // Read so that a table without its product versions is rejected.
    let mut reference = Fields::new("reference".into(), fields.take("reference")?)?;
    reference.take::<String>("blender")?;
    reference.take::<String>("unreal")?;
    reference.end()?;
    let rows: Vec<Value> = fields.take("capabilities")?;
    fields.end()?;
    let capabilities = rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| decode_row(index, row))
        .collect::<Result<_, _>>()?;
    Ok(Table {
        schema_version,
        capabilities,
    })
}

fn decode_row(index: usize, value: Value) -> Result<Capability, String> {
    let mut at = format!("capabilities[{index}]");
    if let Some(id) = value.get("id").and_then(Value::as_str) {
        let shown: String = id.chars().take(ID_LIMIT).collect();
        at = format!("{at} ({shown})");
    }
    let mut fields = Fields::new(at.clone(), value)?;
    let counterpart = |fields: &mut Fields, name: &str| {
        let Some(value) = fields.take::<Option<Value>>(name)? else {
            return Ok::<_, String>(None);
        };
        let mut inner = Fields::new(format!("{at}: {name}"), value)?;
        inner.at.clone_from(&at);
        inner.prefix = format!("{name}.");
        let counterpart = Counterpart {
            feature: inner.take("feature")?,
            url: inner.take("url")?,
        };
        inner.end()?;
        Ok(Some(counterpart))
    };
    let row = Capability {
        id: fields.take("id")?,
        version: fields.take("version")?,
        title: fields.take("title")?,
        required: fields.take("required")?,
        status: fields.take("status")?,
        blender: counterpart(&mut fields, "blender")?,
        unreal: counterpart(&mut fields, "unreal")?,
        today: fields.take("today")?,
        gap: fields.take("gap")?,
        issue: fields.take("issue")?,
        operations: fields.take("operations")?,
        tests: fields.take("tests")?,
    };
    fields.end()?;
    if row.id.len() > ID_LIMIT {
        return Err(format!("{at}: id: over {ID_LIMIT} bytes"));
    }
    Ok(row)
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
        "usd export",
        "scene init",
        "scene inspect",
        "scene diagnose",
        "scene apply",
        "scene serve",
        "scene schema",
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
    let mut sources = Sources::default();
    let mut ids = BTreeSet::new();
    let mut problems = Vec::new();
    let mut counts = [0; 3];
    if rows.is_empty() {
        problems.push(Problem {
            code: "parity.empty_table",
            id: String::new(),
            detail: "the table has no capability".into(),
        });
    }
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
        if !is_id(&row.id) {
            problem("parity.bad_id", "the id is not domain.name".into());
        }
        if !matches!(row.version.as_bytes(), [b'0', b'.', b'1'..=b'9']) {
            problem(
                "parity.bad_version",
                format!("version {:?} is not 0.1 to 0.9", row.version),
            );
        }
        if row.issue == Some(0) {
            problem("parity.bad_issue", "there is no issue 0".into());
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
            let found = match reference.split_once("::") {
                Some((path, name)) => sources.has_test(root, path, name)?,
                None => false,
            };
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

/// A domain and a name, each of lowercase ASCII letters, digits, `-` and `_`, joined by dots.
fn is_id(id: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
    };
    id.contains('.') && id.split('.').all(part)
}

fn table(root: &Path) -> Result<Table, Error> {
    let value = read(root, TABLE, TABLE_LIMIT)?;
    let table = decode_table(value).map_err(|message| invalid(TABLE, message))?;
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
    let bytes = read_up_to(&local_file(root, relative)?, limit)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// At most one byte more than `limit`, so that the caller can see that a file is over it.
fn read_up_to(file: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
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

/// The test files that rows name. Many rows name the same file, so each one is read once.
#[derive(Default)]
struct Sources {
    // By the resolved path: one file has many spellings.
    tests: BTreeMap<PathBuf, BTreeSet<String>>,
    bytes: u64,
}

impl Sources {
    /// Whether `path` is a usable Rust file with a test of this name.
    fn has_test(&mut self, root: &Path, path: &str, name: &str) -> Result<bool, Error> {
        if Path::new(path).extension().is_none_or(|e| e != "rs") {
            return Ok(false);
        }
        let Ok(file) = local_file(root, path) else {
            return Ok(false);
        };
        let tests = match self.tests.entry(file) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let bytes = read_up_to(entry.key(), SOURCE_LIMIT).unwrap_or_default();
                self.bytes += bytes.len() as u64;
                if self.bytes > SOURCES_LIMIT {
                    return Err(Error {
                        code: "parity.file_too_large",
                        message: format!(
                            "the test files that rows name are over {SOURCES_LIMIT} bytes together"
                        ),
                        path: TABLE,
                        hint: "name tests in fewer or smaller files",
                    });
                }
                let text = String::from_utf8(bytes)
                    .ok()
                    .filter(|text| text.len() as u64 <= SOURCE_LIMIT);
                entry.insert(text.map_or_else(BTreeSet::new, |text| test_names(&tokens(&text))))
            }
        };
        Ok(tests.contains(name))
    }
}

// One pass without recursion: the source can be anything.
fn test_names(tokens: &[&str]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut test = false;
    // Cargo does not run an ignored test, so it proves nothing.
    let mut ignored = false;
    let mut brackets = 0_usize;
    for (at, token) in tokens.iter().enumerate() {
        match *token {
            "[" if brackets > 0 => brackets += 1,
            "]" if brackets > 0 => brackets -= 1,
            _ if brackets > 0 => {}
            "#" if tokens.get(at + 1) == Some(&"[") => {
                test |= tokens[at + 2..].starts_with(&["test", "]"]);
                ignored |= tokens.get(at + 2) == Some(&"ignore");
            }
            // The bracket that opens an attribute.
            "[" if at > 0 && tokens[at - 1] == "#" => brackets = 1,
            "fn" => {
                if test && !ignored {
                    names.extend(
                        tokens
                            .get(at + 1)
                            .map(|name| name.trim_start_matches("r#").to_owned()),
                    );
                }
                (test, ignored) = (false, false);
            }
            // What can stand between the attribute and `fn`.
            "pub" | "async" | "unsafe" | "const" | "extern" | "crate" | "super" | "self" | "in"
            | "(" | ")" | ":" => {}
            _ => (test, ignored) = (false, false),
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
                } else if name == "r" && hashes == 1 && bytes.get(at + 1).is_some_and(|b| word(*b))
                {
                    // A raw identifier stays one token, so that `r#fn` is not the keyword.
                    let end = at + 1 + source[at + 1..].bytes().take_while(|b| word(*b)).count();
                    tokens.push(&source[at - length..end]);
                    at = end;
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

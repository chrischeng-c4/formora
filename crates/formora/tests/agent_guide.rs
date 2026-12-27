//! Integration tests for issue #204 (`guide.list`, `guide.show`, `docs/guide/*.md`, `skills/formora/SKILL.md`).
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_GUIDE_BYTES: usize = 8_192;
const EXPECTED_TOPICS: &[&str] = &[
    "getting-started",
    "modeling",
    "materials-rendering",
    "animation",
    "games",
    "assets",
    "interchange",
    "merging",
    "packaging",
    "performance",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn formora_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_formora"))
}

fn run_formora(args: &[&str]) -> (i32, Value, String) {
    let output = Command::new(formora_bin())
        .args(args)
        .output()
        .expect("run formora binary");
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!("invalid JSON stdout ({e}) for {args:?}:\n{stdout}\nstderr:\n{stderr}")
    });
    (code, parsed, stderr)
}

fn temp_dir(label: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "formora-agent-guide-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temp dir");
    base
}

fn collect_guide_files() -> Vec<PathBuf> {
    let dir = repo_root().join("docs").join("guide");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read docs/guide")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    files.sort();
    files
}

fn known_operations() -> BTreeSet<String> {
    let (code, body, _) = run_formora(&["ops", "list", "--limit", "1000"]);
    assert_eq!(code, 0, "ops list failed: {body}");
    body["result"]["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .map(|op| op["name"].as_str().expect("op name").to_string())
        .collect()
}

fn known_domains(ops: &BTreeSet<String>) -> BTreeSet<String> {
    ops.iter()
        .filter_map(|op| op.split_once('.').map(|(d, _)| d.to_string()))
        .collect()
}

fn extract_backticked_ops(markdown: &str, domains: &BTreeSet<String>) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut chars = markdown.split('`');
    let _ = chars.next(); // text before first backtick
    while let Some(span) = chars.next() {
        let trimmed = span.trim();
        // Match `domain.verb` tokens where domain is a known registered operation domain.
        if let Some((domain, verb)) = trimmed.split_once('.') {
            if !verb.contains('.')
                && !verb.is_empty()
                && domains.contains(domain)
                && verb
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                found.insert(trimmed.to_string());
            }
        }
        // Advance past prose between spans.
        if chars.next().is_none() {
            break;
        }
    }
    found
}

fn extract_bash_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut in_bash = false;
    let mut current = Vec::new();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if !in_bash && trimmed.starts_with("```bash") {
            in_bash = true;
            current.clear();
            continue;
        }
        if in_bash && trimmed == "```" {
            in_bash = false;
            blocks.push(current.join("\n"));
            continue;
        }
        if in_bash {
            current.push(line);
        }
    }
    blocks
}

fn extract_relative_links(markdown: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = markdown;
    while let Some(start) = rest.find("](") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find(')') {
            let target = after[..end].trim();
            if !target.starts_with("http://")
                && !target.starts_with("https://")
                && !target.starts_with('#')
                && !target.is_empty()
            {
                let path_part = target.split('#').next().unwrap_or(target);
                if !path_part.is_empty() {
                    links.push(path_part.to_string());
                }
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    links
}

fn bash_program() -> PathBuf {
    #[cfg(windows)]
    {
        for candidate in [
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ] {
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return path;
            }
        }
    }
    PathBuf::from("bash")
}

fn run_bash_block_in_dir(block: &str, cwd: &Path, label: &str) {
    let bin_dir = formora_bin()
        .parent()
        .expect("formora bin parent")
        .to_path_buf();
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let path_env =
        std::env::join_paths(std::iter::once(bin_dir).chain(std::env::split_paths(&existing)))
            .expect("join PATH");
    let mut script = String::from("set -u\n");
    let mut pending_case = false;
    for raw_line in block.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("case ") {
            pending_case = true;
            script.push_str(raw_line);
            script.push('\n');
            continue;
        }
        if pending_case {
            script.push_str(raw_line);
            script.push('\n');
            if trimmed == "esac" {
                pending_case = false;
            }
            continue;
        }
        let (cmd, expected_exit) = if let Some((c, ann)) = raw_line.rsplit_once("# exit:") {
            let exit: i32 = ann
                .trim()
                .parse()
                .unwrap_or_else(|e| panic!("bad exit annotation in {label}: {raw_line} ({e})"));
            (c.trim(), exit)
        } else {
            (trimmed, 0)
        };
        script.push_str(&format!(
            "__out=$({cmd} 2>&1); __rc=$?\nif [ \"$__rc\" -ne {expected_exit} ]; then\n  echo \"FAIL [{label}]: expected exit {expected_exit}, got $__rc for: {cmd}\"\n  echo \"$__out\"\n  exit 1\nfi\n"
        ));
    }
    let output = Command::new(bash_program())
        .arg("-c")
        .arg(&script)
        .current_dir(cwd)
        .env("PATH", path_env)
        .output()
        .expect("execute bash block");
    assert!(
        output.status.success(),
        "bash block failed in {label}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ac1_every_mentioned_operation_exists_in_ops_list() {
    let ops = known_operations();
    let domains = known_domains(&ops);
    let known_codes: BTreeSet<&str> = formora::error::Code::ALL
        .iter()
        .map(|c| c.as_str())
        .collect();
    let mut files = collect_guide_files();
    files.push(repo_root().join("skills").join("formora").join("SKILL.md"));

    let mut missing = Vec::new();
    for file in files {
        let content = fs::read_to_string(&file).expect("read markdown");
        for op in extract_backticked_ops(&content, &domains) {
            if op == "project.json" || known_codes.contains(op.as_str()) {
                continue;
            }
            if !ops.contains(&op) {
                missing.push(format!("{}: {op}", file.display()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "operations mentioned in guides/skill missing from ops list:\n{}",
        missing.join("\n")
    );
}

#[test]
fn ac2_all_guide_bash_blocks_execute_with_expected_exit_codes() {
    let files = collect_guide_files();
    assert!(!files.is_empty(), "docs/guide/*.md must not be empty");
    for file in files {
        let stem = file.file_stem().unwrap().to_string_lossy().to_string();
        let content = fs::read_to_string(&file).expect("read guide");
        let blocks = extract_bash_blocks(&content);
        assert!(
            !blocks.is_empty(),
            "guide page {stem} must contain at least one bash code block"
        );
        for (i, block) in blocks.iter().enumerate() {
            let dir = temp_dir(&format!("{stem}-{i}"));
            run_bash_block_in_dir(block, &dir, &format!("{stem}#block{i}"));
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn ac3_guide_list_matches_docs_guide_pages_and_respects_size_limit() {
    let files = collect_guide_files();
    assert_eq!(
        files.len(),
        EXPECTED_TOPICS.len(),
        "expected 10 guide pages"
    );

    let (code, body, _) = run_formora(&["guide", "list"]);
    assert_eq!(code, 0, "guide list failed: {body}");
    assert_eq!(body["ok"], true);
    let topics = body["result"]["topics"].as_array().expect("topics array");
    assert_eq!(topics.len(), files.len());

    let listed_names: BTreeSet<&str> = topics
        .iter()
        .map(|t| t["topic"].as_str().expect("topic string"))
        .collect();
    let expected_names: BTreeSet<&str> = EXPECTED_TOPICS.iter().copied().collect();
    assert_eq!(listed_names, expected_names);

    for entry in topics {
        let topic = entry["topic"].as_str().unwrap();
        let reported_bytes = entry["bytes"].as_u64().unwrap() as usize;
        assert!(
            reported_bytes <= MAX_GUIDE_BYTES,
            "topic {topic} exceeds {MAX_GUIDE_BYTES} bytes: {reported_bytes}"
        );
        let (show_code, show_body, _) = run_formora(&["guide", "show", "--topic", topic]);
        assert_eq!(show_code, 0, "guide show {topic} failed: {show_body}");
        let content = show_body["result"]["content"].as_str().expect("content");
        assert!(
            content.len() <= MAX_GUIDE_BYTES,
            "topic {topic} content exceeds {MAX_GUIDE_BYTES} bytes: {}",
            content.len()
        );
        let disk_path = repo_root()
            .join("docs")
            .join("guide")
            .join(format!("{topic}.md"));
        let disk_content = fs::read_to_string(&disk_path).expect("read disk guide");
        assert_eq!(
            content, disk_content,
            "compiled content must match disk file for {topic}"
        );
    }
}

#[test]
fn ac4_guide_show_unknown_topic_returns_guide_not_found_with_hint() {
    let (code, body, _) = run_formora(&["guide", "show", "--topic", "packagin"]);
    assert_eq!(code, 1, "expected exit 1 for unknown topic: {body}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "guide.not_found");
    let hint = body["error"]["hint"].as_str().unwrap_or("");
    assert!(
        hint.contains("packaging"),
        "expected hint to recommend 'packaging', got: {hint:?}"
    );

    let (far_code, far_body, _) = run_formora(&["guide", "show", "--topic", "zzzzzzzzz"]);
    assert_eq!(
        far_code, 1,
        "expected exit 1 for distant unknown topic: {far_body}"
    );
    assert_eq!(far_body["ok"], false);
    assert_eq!(far_body["error"]["code"], "guide.not_found");
    let far_hint = far_body["error"]["hint"].as_str().unwrap_or("");
    assert!(
        far_hint.contains("guide.list"),
        "expected fallback hint to mention 'guide.list', got: {far_hint:?}"
    );
}

#[test]
fn ac5_end_to_end_init_build_render_package_run_from_guides() {
    let dir = temp_dir("e2e-guides");
    let packaging_md = fs::read_to_string(repo_root().join("docs/guide/packaging.md")).unwrap();
    let blocks = extract_bash_blocks(&packaging_md);
    assert!(!blocks.is_empty());
    run_bash_block_in_dir(&blocks[0], &dir, "e2e-packaging");
    assert!(dir.join("preview.png").is_file(), "preview.png missing");
    assert!(
        dir.join("pkg").join("manifest.json").is_file(),
        "manifest.json missing"
    );
    assert!(dir.join("shots").is_dir(), "shots dir missing");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ac6_skill_frontmatter_and_zero_broken_relative_links() {
    let skill_path = repo_root().join("skills").join("formora").join("SKILL.md");
    let skill = fs::read_to_string(&skill_path)
        .expect("read SKILL.md")
        .replace("\r\n", "\n");
    assert!(
        skill.starts_with("---\n"),
        "SKILL.md must start with YAML frontmatter"
    );
    let rest = &skill[4..];
    let end = rest.find("\n---").expect("closing frontmatter ---");
    let frontmatter = &rest[..end];
    assert!(
        frontmatter.lines().any(|l| l.trim() == "name: formora"),
        "SKILL.md frontmatter must declare name: formora"
    );
    assert!(
        frontmatter
            .lines()
            .any(|l| l.trim_start().starts_with("description:")
                && l.trim().len() > "description:".len()),
        "SKILL.md frontmatter must declare a non-empty description"
    );

    let mut files = collect_guide_files();
    files.push(skill_path);
    let mut broken = Vec::new();
    for file in files {
        let base = file.parent().unwrap();
        let content = fs::read_to_string(&file).expect("read markdown");
        for link in extract_relative_links(&content) {
            let resolved = base.join(&link);
            if !resolved.exists() {
                broken.push(format!(
                    "{}: {link} -> {}",
                    file.display(),
                    resolved.display()
                ));
            }
        }
    }
    assert!(
        broken.is_empty(),
        "broken relative links found:\n{}",
        broken.join("\n")
    );
}

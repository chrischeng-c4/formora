//! CPU texture projects. Native polygon source and image bytes remain unchanged.
mod image;
pub mod render_data;
mod schema;
mod storage;
mod types;
mod validate;

pub use schema::schemas;
pub use storage::{import, inspect, load, sample};
pub use types::*;
pub use validate::{PreparedProject, validate_bytes};

use crate::json::Flag;
use sha2::{Digest, Sha256};

pub const PRODUCER: &str = "bb025ce17432ba0419008d0cd794222127e7ff92";
pub const SOURCE_PROFILE: &str = "formora-static-polygons-bb025-v1";
/// Preserves valid unused native material definitions. External image closure stays exact.
pub const SOURCE_PROFILE_V2: &str = "formora-static-polygons-bb025-v2";
pub const PROJECT_PROFILE: &str = "formora-base-color-image-v1";

pub fn invalid_request(message: impl ToString) -> Receipt {
    Receipt::Failure(Failure::new(ErrorCode::InvalidRequest, "request", message))
}

/// CLI JSON input uses the same typed operation core as MCP. Duplicate keys fail.
pub fn request_json(action: &str, bytes: &[u8]) -> Receipt {
    fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
        serde_json::from_value(crate::json::value_from_slice(bytes).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())
    }
    match action {
        "inspect" => parse(bytes).map(inspect).unwrap_or_else(invalid_request),
        "sample" => parse(bytes).map(sample).unwrap_or_else(invalid_request),
        "import" => parse(bytes).map(import).unwrap_or_else(invalid_request),
        _ => invalid_request("Unknown material operation"),
    }
}

macro_rules! repository_files {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_bytes!(concat!("../../../../", $path)))),*]
    };
}

/// Repository paths and bytes of the files that decide a result.
pub const VALIDATOR_INPUTS: &[(&str, &[u8])] = repository_files![
    "Cargo.lock",
    "Cargo.toml",
    "crates/formora-core/Cargo.toml",
    "crates/formora-core/src/json.rs",
    "crates/formora-core/src/lib.rs",
    "crates/formora-core/src/mesh.rs",
    "crates/formora-core/src/mesh/editing.rs",
    "crates/formora-core/src/mesh/validate.rs",
    "crates/formora-core/src/scene.rs",
    "crates/formora-core/src/transforms.rs",
    "crates/formora-mesh/Cargo.toml",
    "crates/formora-mesh/src/lib.rs",
    "crates/formora-mesh/src/tessellation.rs",
    "crates/formora-render/Cargo.toml",
    "crates/formora-render/src/lib.rs",
    "crates/formora-render/src/material_project/image.rs",
    "crates/formora-render/src/material_project/mod.rs",
    "crates/formora-render/src/material_project/schema.rs",
    "crates/formora-render/src/material_project/storage.rs",
    "crates/formora-render/src/material_project/types.rs",
    "crates/formora-render/src/material_project/validate.rs",
];

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn validator_revision() -> String {
    let mut digest = Sha256::new();
    for (name, bytes) in VALIDATOR_INPUTS {
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    format!("sha256:{:x}", digest.finalize())
}

fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn resource_path(s: &str) -> Result<(), Failure> {
    if s.is_empty()
        || s.contains(['\\', ':', '\0'])
        || s.split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || s == "project.json"
    {
        Err(Failure::new(
            ErrorCode::InvalidPath,
            "project",
            "Resources must use portable project-relative file paths, distinct from project.json",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod own_types_tests;
#[cfg(test)]
mod tests;

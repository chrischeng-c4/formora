//! The project folder: the document, the assets, the history and the lock. See `docs/project.md`.
//!
//! Every frontend calls [`call`], so none of them knows how a project is stored.
use crate::call::{Completed, Options};
use crate::error::{Code, Error};
use crate::operation::{Registry, Result};
use serde_json::Value;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

#[cfg(test)]
mod faults;
#[cfg(test)]
mod tests;

/// The `schema_version` of `project.json`.
pub const SCHEMA_VERSION: u32 = 2;
/// The most bytes of `project.json`.
pub const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
/// The most bytes of one asset, and of a scene file that is migrated.
pub const MAX_ASSET_BYTES: u64 = 1024 * 1024 * 1024;

/// How much of the history stays. The oldest steps go first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryLimits {
    pub steps: usize,
    /// Of all files in `history/` together.
    pub bytes: u64,
}

impl Default for HistoryLimits {
    fn default() -> Self {
        Self {
            steps: 1000,
            bytes: 256 * 1024 * 1024,
        }
    }
}

/// The name of an asset: the SHA-256 of its bytes. As text it has 64 lowercase hexadecimal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId([u8; 32]);

impl fmt::Display for AssetId {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("#127")
    }
}

impl FromStr for AssetId {
    type Err = Error;

    /// `project.corrupt` for any other text, because such a name can only come from a document.
    fn from_str(_: &str) -> Result<Self> {
        not_implemented()
    }
}

/// Runs an operation on the project at `path` and saves what it changed. This is the whole
/// access to the disk around [`Registry::call`]: it opens the project, or makes sure that
/// there is none, and an edit holds the lock from the read to the save.
pub fn call(
    registry: &Registry,
    name: &str,
    input: Value,
    path: Option<&Path>,
    options: Options,
) -> Result<Completed> {
    call_with(
        registry,
        name,
        input,
        path,
        options,
        HistoryLimits::default(),
    )
}

pub(crate) fn call_with(
    _registry: &Registry,
    _name: &str,
    _input: Value,
    _path: Option<&Path>,
    _options: Options,
    _limits: HistoryLimits,
) -> Result<Completed> {
    not_implemented()
}

pub(crate) fn not_implemented<T>() -> Result<T> {
    Err(Error::new(Code::ProjectIo, "", "not implemented: #127"))
}

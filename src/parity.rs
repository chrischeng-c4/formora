//! The capability table in `docs/parity/`, checked against what the binary really has.
//!
//! See `docs/parity/parity-check.md` for the format, the commands and the codes.
use std::collections::BTreeSet;

/// Every name that a row can give in `operations`: the commands and the MCP tools.
/// The operation registry (#125) replaces this list.
pub fn operations() -> BTreeSet<String> {
    todo!("parity operations are not implemented")
}

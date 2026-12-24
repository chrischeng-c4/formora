//! Every operation of this binary, and the reference that is generated from them.
// Signatures only. The implementation of #125 makes this attribute a warning.
#![expect(unused_variables, reason = "not implemented")]
use formora_core::operation::{RegistrationError, Registry};

/// Calls the registration function of each crate.
pub fn registry() -> Result<Registry, RegistrationError> {
    todo!("#125: operations of formora")
}

/// The text of `docs/reference/operations.md`.
pub fn reference(registry: &Registry) -> String {
    todo!("#125: reference")
}

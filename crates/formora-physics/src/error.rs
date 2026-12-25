use std::fmt;

/// The codes of this crate, backed by `formora_core::error::Code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    InvalidValue,
    LimitExceeded,
    DynamicTrimesh,
    BodyExists,
    BodyNotFound,
    JointInvalid,
    JointNotFound,
    FieldNotFound,
    WrongKind,
    SnapshotInvalid,
    SnapshotUnsupported,
}

impl Code {
    pub const fn core(self) -> formora_core::error::Code {
        match self {
            Self::InvalidValue => formora_core::error::Code::PhysicsInvalidValue,
            Self::LimitExceeded => formora_core::error::Code::PhysicsLimitExceeded,
            Self::DynamicTrimesh => formora_core::error::Code::PhysicsDynamicTrimesh,
            Self::BodyExists => formora_core::error::Code::PhysicsBodyExists,
            Self::BodyNotFound => formora_core::error::Code::PhysicsBodyNotFound,
            Self::JointInvalid => formora_core::error::Code::PhysicsJointInvalid,
            Self::JointNotFound => formora_core::error::Code::PhysicsJointNotFound,
            Self::FieldNotFound => formora_core::error::Code::PhysicsFieldNotFound,
            Self::WrongKind => formora_core::error::Code::PhysicsWrongKind,
            Self::SnapshotInvalid => formora_core::error::Code::PhysicsSnapshotInvalid,
            Self::SnapshotUnsupported => formora_core::error::Code::PhysicsSnapshotUnsupported,
        }
    }

    pub const fn as_str(self) -> &'static str {
        self.core().as_str()
    }
}

impl From<Code> for formora_core::error::Code {
    fn from(code: Code) -> Self {
        code.core()
    }
}

impl From<Error> for formora_core::error::Error {
    fn from(error: Error) -> Self {
        Self::new(error.code.core(), error.path, error.message)
    }
}

/// Why a call failed. The world is then unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: Code,
    /// JSON Pointer to the field of the input. Empty for the whole input or for something else.
    pub path: String,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_maps_to_formora_core_code_and_error() {
        let all = [
            (Code::InvalidValue, "physics.invalid_value"),
            (Code::LimitExceeded, "physics.limit_exceeded"),
            (Code::DynamicTrimesh, "physics.dynamic_trimesh"),
            (Code::BodyExists, "physics.body_exists"),
            (Code::BodyNotFound, "physics.body_not_found"),
            (Code::JointInvalid, "physics.joint_invalid"),
            (Code::JointNotFound, "physics.joint_not_found"),
            (Code::FieldNotFound, "physics.field_not_found"),
            (Code::WrongKind, "physics.wrong_kind"),
            (Code::SnapshotInvalid, "physics.snapshot_invalid"),
            (Code::SnapshotUnsupported, "physics.snapshot_unsupported"),
        ];
        for (code, expected) in all {
            assert_eq!(code.as_str(), expected);
            let core: formora_core::error::Code = code.into();
            assert_eq!(core.as_str(), expected);
            let err = Error {
                code,
                path: "/x".into(),
                message: "bad".into(),
            };
            assert_eq!(err.to_string(), format!("{expected}: bad"));
            let core_err: formora_core::error::Error = err.into();
            assert_eq!(core_err.code, core);
            assert_eq!(core_err.path, "/x");
            assert_eq!(core_err.message, "bad");
        }
    }
}

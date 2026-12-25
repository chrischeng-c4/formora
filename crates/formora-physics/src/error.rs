use std::fmt;

/// The codes of this crate. They move to `formora_core::error` with the operations.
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
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidValue => "physics.invalid_value",
            Self::LimitExceeded => "physics.limit_exceeded",
            Self::DynamicTrimesh => "physics.dynamic_trimesh",
            Self::BodyExists => "physics.body_exists",
            Self::BodyNotFound => "physics.body_not_found",
            Self::JointInvalid => "physics.joint_invalid",
            Self::JointNotFound => "physics.joint_not_found",
            Self::FieldNotFound => "physics.field_not_found",
            Self::WrongKind => "physics.wrong_kind",
            Self::SnapshotInvalid => "physics.snapshot_invalid",
            Self::SnapshotUnsupported => "physics.snapshot_unsupported",
        }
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

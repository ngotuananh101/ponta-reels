use std::fmt;

/// Errors produced by the pure contract validators (Rust equivalents of the
/// TypeScript `packages/contracts` validators).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContractError {
    /// A concrete validation message, e.g. "Invalid path", "Duplicate logical path".
    Invalid(String),
    /// A bundle (or editable source set) exceeds its byte budget.
    BundleTooLarge,
}

impl ContractError {
    pub fn invalid(message: &str) -> Self {
        Self::Invalid(message.to_string())
    }
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "{message}"),
            Self::BundleTooLarge => write!(f, "Bundle exceeds size limit"),
        }
    }
}

impl std::error::Error for ContractError {}

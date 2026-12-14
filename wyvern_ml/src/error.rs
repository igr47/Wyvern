use thiserror::Error;

#[derive(Debug, Error)]
pub enum MlError {
    #[error("{0}")]
    Invalid(String),
    #[error("not supported yet: {0}")]
    Unsupported(String),
    #[error("model `{0}` not found")]
    ModelNotFound(String),
    #[error("backend error: {0}")]
    Backend(String),
    #[error("host error: {0}")]
    Host(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, MlError>;

pub fn invalid<T>(msg: impl Into<String>) -> Result<T> {
    Err(MlError::Invalid(msg.into()))
}

pub fn unsupported<T>(what: impl Into<String>) -> Result<T> {
    Err(MlError::Unsupported(what.into()))
}

/// `.backend()?` converts any third-party error into `MlError::Backend`.
pub trait BackendExt<T> {
    fn backend(self) -> Result<T>;
}

impl<T, E: std::fmt::Display> BackendExt<T> for std::result::Result<T, E> {
    fn backend(self) -> Result<T> {
        self.map_err(|e| MlError::Backend(e.to_string()))
    }
}



use std::fmt;

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("encoding error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cryptography error: {0}")]
    Crypto(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("transfer error: {0}")]
    Transfer(String),
    #[error("transfer cancelled")]
    Cancelled,
    #[error("configuration error: {0}")]
    Config(String),
    #[error("{0}")]
    Message(String),
}

impl CoreError {
    pub fn msg(message: impl Into<String>) -> Self {
        CoreError::Message(message.into())
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, CoreError::Cancelled)
    }

    pub fn safe_message(&self) -> String {
        let text = self.to_string();
        if text.chars().count() > 400 {
            let mut out: String = text.chars().take(397).collect();
            out.push_str("...");
            out
        } else {
            text
        }
    }
}

impl From<snow::Error> for CoreError {
    fn from(value: snow::Error) -> Self {
        CoreError::Crypto(format!("secure channel failure: {value}"))
    }
}

impl From<std::str::Utf8Error> for CoreError {
    fn from(value: std::str::Utf8Error) -> Self {
        CoreError::Protocol(format!("invalid UTF-8: {value}"))
    }
}

pub fn display_io_context(context: &str, err: &std::io::Error) -> String {
    format!("{context}: {}", err.kind())
}

#[derive(Debug)]
pub struct UserFacing(pub String);

impl fmt::Display for UserFacing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

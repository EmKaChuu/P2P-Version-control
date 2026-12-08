use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// Corrupt or unsupported object / metadata.
    Format(String),
    /// Invalid request or repository state (bad branch name, dirty tree, ...).
    Msg(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(s: impl Into<String>) -> Self {
        Error::Msg(s.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Format(s) => write!(f, "corrupt data: {s}"),
            Error::Msg(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<p2pvc_pathmap::Error> for Error {
    fn from(e: p2pvc_pathmap::Error) -> Self {
        Error::Msg(e.to_string())
    }
}

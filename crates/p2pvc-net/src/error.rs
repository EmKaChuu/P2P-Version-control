use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Vcs(p2pvc_vcs::Error),
    /// Invalid request, configuration or local state.
    Msg(String),
    /// A peer broke the protocol, sent invalid data or was refused.
    Peer(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(s: impl Into<String>) -> Self {
        Error::Msg(s.into())
    }

    pub fn peer(s: impl Into<String>) -> Self {
        Error::Peer(s.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Vcs(e) => write!(f, "{e}"),
            Error::Msg(s) => f.write_str(s),
            Error::Peer(s) => write!(f, "peer: {s}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<p2pvc_vcs::Error> for Error {
    fn from(e: p2pvc_vcs::Error) -> Self {
        Error::Vcs(e)
    }
}

impl From<p2pvc_pathmap::Error> for Error {
    fn from(e: p2pvc_pathmap::Error) -> Self {
        Error::Msg(e.to_string())
    }
}

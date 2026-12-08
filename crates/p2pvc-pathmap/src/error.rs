use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// A configuration file could not be parsed or written.
    Config(String),
    /// Invalid request (bad token name, relative root path, ...).
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "io error: {e}"),
            Error::Config(s) => write!(f, "bad configuration: {s}"),
            Error::Invalid(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

use std::{fmt, io};

/// Result alias used throughout the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a file could not be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Reading failed.
    Io(io::Error),
    /// It is none of the formats that this crate reads.
    UnknownFormat,
    /// The file is damaged. The text names the part concerned.
    Invalid(&'static str),
    /// The file uses a feature that is not supported.
    Unsupported(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(error) => write!(f, "reading failed: {error}"),
            Error::UnknownFormat => f.write_str("not a file of a known format"),
            Error::Invalid(what) => write!(f, "invalid file: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Error {
        Error::Io(error)
    }
}

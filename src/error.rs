use std::fmt;

/// Every parser in this crate returns `Result<T>` instead of panicking.
/// The JS original throws on many malformed inputs and silently reads out of
/// bounds on others (Buffer reads past the end throw RangeError at random
/// places). Here every offset is checked, so a hostile APK can only ever
/// produce an `Error`.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// Structurally invalid input (bad magic, truncated chunk, offset out of range).
    Format(String),
    /// Valid but not handled (e.g. a ZIP compression method other than stored/deflate).
    Unsupported(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Format(m) => write!(f, "invalid format: {m}"),
            Error::Unsupported(m) => write!(f, "unsupported: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub(crate) fn fmt_err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Format(msg.into()))
}

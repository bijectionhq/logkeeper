//! The refusal of source and owner work. It lives in its own module so the
//! store's children name it without naming the store itself (crate-graph R8b,
//! zero module cycles).

use std::io;

/// A refusal of source or owner work, or an I/O failure during that work.
#[derive(Debug)]
pub enum AdvanceStoreError {
    Busy(&'static str),
    Invalid(&'static str),
    Io(io::Error),
}

impl std::fmt::Display for AdvanceStoreError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy(message) | Self::Invalid(message) => out.write_str(message),
            Self::Io(error) => std::fmt::Display::fmt(error, out),
        }
    }
}

impl std::error::Error for AdvanceStoreError {}

impl From<io::Error> for AdvanceStoreError {
    fn from(error: io::Error) -> Self {
        match error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Self>())
        {
            Some(Self::Busy(message)) => Self::Busy(*message),
            Some(Self::Invalid(message)) => Self::Invalid(*message),
            _ => Self::Io(error),
        }
    }
}

//! Typed exit codes and error taxonomy for Tachyon.

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Exit {
    Ok = 0,
    Io = 1,
    Cli = 2,
    NotFound = 3,
    Refused = 4,
    Unsupported = 5,
    Busy = 6,
    /// NOT AN ERROR. `tachyon query` found nothing (owner decision N05, 2026-11-18). grep uses 1
    /// for this, but 1 is `Io` here, so "no matches" takes the next free code. Only `query`
    /// returns it; every other command, and a query with empty text, still exits 0.
    NoMatch = 7,
}

impl Exit {
    pub fn code(self) -> i32 {
        self as i32
    }

    pub fn all() -> [Exit; 8] {
        [
            Self::Ok,
            Self::Io,
            Self::Cli,
            Self::NotFound,
            Self::Refused,
            Self::Unsupported,
            Self::Busy,
            Self::NoMatch,
        ]
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("cli: {0}")]
    Cli(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("refused: {0}")]
    Refused(String),

    #[error("unsupported: {0}")]
    Unsupported(String),

    #[error("busy: {0}")]
    Busy(String),

    #[error("{context}: {source}")]
    Io {
        context: &'static str,
        #[source]
        source: std::io::Error,
    },

    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
}

impl Error {
    pub fn exit(&self) -> Exit {
        match self {
            Self::Cli(_) => Exit::Cli,
            Self::NotFound(_) => Exit::NotFound,
            Self::Refused(_) => Exit::Refused,
            Self::Unsupported(_) => Exit::Unsupported,
            Self::Busy(_) => Exit::Busy,
            Self::Io { .. } | Self::Db(_) => Exit::Io,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn exit_codes_are_unique() {
        let codes: BTreeSet<i32> = Exit::all().into_iter().map(Exit::code).collect();
        assert_eq!(codes.len(), 8);
        assert_eq!(Exit::NoMatch.code(), 7, "scripts depend on this value");
    }
}

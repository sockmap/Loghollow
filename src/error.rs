use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum Error {
    Io { action: &'static str, path: PathBuf, source: io::Error },
    Changed(PathBuf),
    TooManyEntries(PathBuf),
    NotAFile(PathBuf),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn io(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> Error {
        let path = path.to_path_buf();
        move |source| Error::Io { action, path, source }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io { action, path, source } => {
                write!(formatter, "cannot {action} {}: {source}", path.display())
            }
            Error::Changed(path) => {
                write!(formatter, "{} changed while it was being read", path.display())
            }
            Error::TooManyEntries(path) => {
                write!(formatter, "{} has more than {} entries", path.display(), u32::MAX)
            }
            Error::NotAFile(path) => write!(formatter, "{} is not a regular file", path.display()),
        }
    }
}

impl std::error::Error for Error {}

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// A damaged record in a log file that is not the newest one. The newest
    /// file's damaged tail is expected after a crash and repaired on open;
    /// damage anywhere else means data was lost, so the store refuses to guess.
    Corrupt {
        file_id: u64,
        offset: u64,
    },
    KeyTooLarge(usize),
    ValueTooLarge(usize),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Corrupt { file_id, offset } => {
                write!(f, "corrupt record in log {file_id} at byte {offset}")
            }
            Error::KeyTooLarge(n) => write!(f, "key of {n} bytes exceeds the limit"),
            Error::ValueTooLarge(n) => write!(f, "value of {n} bytes exceeds the limit"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

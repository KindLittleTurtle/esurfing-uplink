//! One error type for the whole core, modelled on the Go errors the CLI already
//! reports: the *kind* decides the retry policy, the message is for humans.

use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    /// The portal answered, but refused: an account-level rejection. The caller
    /// must back off for half an hour instead of retrying the interval.
    Rejected(String),
    /// Error-Code 102: this account already has a live session.
    AlreadyOnline(String),
    /// Error-Code 12 during the handshake: the terminal is bound elsewhere.
    TerminalBound(String),
    /// A cipher the portal picked is not in our table.
    Unsupported(String),
    /// Encryption/decryption or checksum failure.
    Crypto(String),
    /// Network/HTTP layer failure (timeout, refused, DNS).
    Http(String),
    /// Configuration or state file problem.
    Config(String),
    /// The pinned adapter is gone: the NIC was unplugged or disabled. Go:
    /// `portal.ErrAdapterGone`. The worker waits two seconds and checks again
    /// instead of backing off.
    AdapterGone(String),
    /// The machine is not on the campus network: no pinned adapter can reach the
    /// controller. Go: `portal.ErrNotCampus`. Not worth a half-hour backoff, but
    /// the log says it only once.
    NotCampus(String),
    /// Anything else, already formatted.
    Msg(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn msg(s: impl Into<String>) -> Self {
        Error::Msg(s.into())
    }

    /// Account-level rejection: thirty-minute backoff, per the Go policy.
    pub fn is_rejected(&self) -> bool {
        matches!(self, Error::Rejected(_))
    }

    /// `portal.ErrNotCampus`: the uplink is not on the campus network at all.
    ///
    /// `describe_campus_error` reports the condition as a plain message (its text
    /// starts with `portal::campus::ERR_NOT_CAMPUS`), so the message is checked
    /// too: the daemon must not treat "hotspot in the way" as a retryable failure.
    pub fn is_not_campus(&self) -> bool {
        match self {
            Error::NotCampus(_) => true,
            Error::Msg(m) => m.starts_with(crate::portal::campus::ERR_NOT_CAMPUS),
            _ => false,
        }
    }

    /// `portal.ErrAdapterGone`: the adapter this instance is pinned to vanished.
    pub fn is_adapter_gone(&self) -> bool {
        matches!(self, Error::AdapterGone(_))
    }
}

/// The English text Go's `syscall.Errno` stringifies to, for the file-system
/// failures the CLI reports.
///
/// `std::io::Error`'s `Display` appends `(os error N)`, and its message is the
/// system's own, which on a Chinese Windows is localised ("系统找不到指定的文件。"),
/// so the Go wording is rebuilt from the [`std::io::ErrorKind`] instead.
pub fn io_english(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "The system cannot find the file specified.".to_string(),
        std::io::ErrorKind::PermissionDenied => "Access is denied.".to_string(),
        std::io::ErrorKind::AlreadyExists => {
            "Cannot create a file when that file already exists.".to_string()
        }
        std::io::ErrorKind::InvalidInput => "The parameter is incorrect.".to_string(),
        // Anything else keeps the platform's own text; the `(os error N)` suffix
        // is the only cosmetic difference left, and it never hides the reason.
        _ => e.to_string(),
    }
}

/// A file could not be read: Go's `*os.PathError` text, `open <path>: <reason>`.
///
/// The [`std::io::ErrorKind`] survives into the returned error so callers that
/// ask "is there a state file yet?" (`cli::load_or_new`, `Manager::new`) keep
/// working — Go answers that with `errors.Is(err, fs.ErrNotExist)` on the very
/// same `PathError`, so the kind must not be folded into a plain message.
pub fn open_error(path: &std::path::Path, e: &std::io::Error) -> Error {
    Error::Io(std::io::Error::new(
        e.kind(),
        format!("open {}: {}", path.display(), io_english(e)),
    ))
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Json(e) => write!(f, "parse json: {e}"),
            Error::Rejected(m) => write!(f, "{m}"),
            Error::AlreadyOnline(m) => write!(f, "{m}"),
            Error::TerminalBound(m) => write!(f, "{m}"),
            Error::Unsupported(m) => write!(f, "{m}"),
            Error::Crypto(m) => write!(f, "{m}"),
            Error::Http(m) => write!(f, "{m}"),
            Error::Config(m) => write!(f, "{m}"),
            Error::NotCampus(m) => write!(f, "{m}"),
            // Go: fmt.Errorf("%w: %q", portal.ErrAdapterGone, want)
            Error::AdapterGone(m) => write!(f, "the locked adapter is not present: {m}"),
            Error::Msg(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

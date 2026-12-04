//! Cross-process mutual exclusion so a second daemon exits instead of fighting
//! over the same portal accounts. The lock name derives from the state path.
//!
//! On Windows this is a named mutex, so a *Go* daemon and a Rust daemon agree on
//! who is already running; on Unix it is `flock` on a lock file.

use std::path::{Component, Path, PathBuf};

use crate::Result;

/// The prefix every lock name carries, matching the Go guard
/// (`Global\esurfing-uplink-daemon` for the default profile, `...-<hash>` per profile).
const LOCK_BASE: &str = "esurfing-uplink-daemon";

/// Holds the lock for as long as it lives.
pub struct Lock {
    _inner: LockInner,
}

impl Lock {
    /// Try to take the named lock. `Ok(None)` means another process holds it.
    pub fn try_acquire(name: &str) -> Result<Option<Lock>> {
        match imp::try_acquire(name)? {
            Some(inner) => Ok(Some(Lock { _inner: inner })),
            None => Ok(None),
        }
    }

    /// The lock name for a state file: same path, same lock.
    ///
    /// The default profile keeps the historical unsuffixed name so an already
    /// installed Go daemon still blocks a duplicate; any other profile gets the
    /// first four bytes of `sha256(lowercase(absolute path))` in hex, exactly as
    /// `daemonLockNames` in the Go CLI computes it (`cmd/esurfing-uplink/main.go:136`).
    pub fn name_for_state(path: &Path) -> String {
        let mut name = format!("Global\\{LOCK_BASE}");
        let absolute = absolute_path(path);
        if absolute != crate::cfg::default_path() {
            use sha2::Digest as _;

            let key = absolute.to_string_lossy().to_lowercase();
            let digest = sha2::Sha256::digest(key.as_bytes());
            name.push('-');
            for byte in &digest[..4] {
                use std::fmt::Write as _;
                let _ = write!(name, "{byte:02x}");
            }
        }
        name
    }
}

/// `filepath.Abs`-style absolute path: join the current directory for a relative
/// path, then clean `.`/`..` lexically (no symlink resolution, like Go).
fn absolute_path(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(dir) => dir.join(path),
            Err(_) => path.to_path_buf(),
        }
    };
    clean(&joined)
}

/// Lexical cleanup: drop `.`, resolve `..` against a preceding normal component.
fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                // Nothing to collapse (root or already at the top): keep it.
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Windows: a named mutex, released and closed on drop.

#[cfg(windows)]
type LockInner = imp::Inner;

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::System::Threading::ReleaseMutex;

    use crate::Result;

    // `windows-sys` gates `CreateMutexW` behind `Win32_Security`, which this
    // crate does not enable (and `Cargo.toml` is outside this module's scope),
    // so the entry point is declared here. kernel32 is linked by every Windows
    // target, hence no `#[link]` attribute.
    extern "system" {
        fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> HANDLE;
    }

    pub(crate) struct Inner {
        /// `None` means no name could be created at all — the caller proceeds
        /// instead of refusing to start, which is the Go guard's policy too.
        ///
        /// Kept as `isize` rather than the raw `HANDLE` pointer so a `Lock`
        /// stays `Send`/`Sync`: the daemon may hold it on another thread.
        handle: Option<isize>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let handle = handle as HANDLE;
                unsafe {
                    ReleaseMutex(handle);
                    CloseHandle(handle);
                }
            }
        }
    }

    pub(crate) fn try_acquire(name: &str) -> Result<Option<Inner>> {
        let mut candidates = vec![name.to_string()];
        // A non-privileged account may not be allowed to create a `Global\`
        // object; the Go guard then falls back to the per-session namespace.
        if let Some(rest) = name
            .strip_prefix("Global\\")
            .or_else(|| name.strip_prefix("global\\"))
        {
            candidates.push(format!("Local\\{rest}"));
        }

        for candidate in candidates {
            let wide: Vec<u16> = candidate.encode_utf16().chain(std::iter::once(0)).collect();
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
            if handle.is_null() {
                // Typically access denied for `Global\...`; try the next name.
                continue;
            }
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe { CloseHandle(handle) };
                return Ok(None);
            }
            return Ok(Some(Inner {
                handle: Some(handle as isize),
            }));
        }
        Ok(Some(Inner { handle: None }))
    }
}

// ---------------------------------------------------------------------------
// Unix: `flock` on a lock file in the temp directory (the Go `!windows` guard).

#[cfg(unix)]
type LockInner = imp::Inner;

#[cfg(unix)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::os::unix::io::AsRawFd;
    use std::path::PathBuf;

    use crate::Result;

    pub(crate) struct Inner {
        file: Option<File>,
        /// Present only when this process created and locked the file, so a
        /// failed attempt never removes somebody else's lock.
        path: Option<PathBuf>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            if let Some(file) = self.file.take() {
                unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
                drop(file);
            }
            if let Some(path) = self.path.take() {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    pub(crate) fn try_acquire(name: &str) -> Result<Option<Inner>> {
        // Lock file names are path components, so flatten anything exotic.
        let mut file_name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if file_name.is_empty() {
            file_name.push_str("esurfing-uplink-daemon");
        }
        let path = std::env::temp_dir().join(format!("{file_name}.lock"));
        let file = match OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => file,
            // Like the Go guard: if the lock file cannot be opened at all,
            // proceed rather than refusing to start.
            Err(_) => {
                return Ok(Some(Inner {
                    file: None,
                    path: None,
                }))
            }
        };
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            return Ok(None);
        }
        Ok(Some(Inner {
            file: Some(file),
            path: Some(path),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_name(tag: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("esurfing-uplink-test-{tag}-{}-{nanos}", std::process::id())
    }

    // The property the daemon relies on: two daemons must not run at once,
    // otherwise the boot task and a logon shortcut would both authenticate.
    #[test]
    fn second_acquire_is_refused() {
        let name = unique_name("held");
        let first = Lock::try_acquire(&name).expect("first acquire");
        assert!(first.is_some(), "first acquire must succeed");

        // Same process, same name: the guard must still report "already held".
        let second = Lock::try_acquire(&name).expect("second acquire");
        assert!(
            second.is_none(),
            "second acquire must be refused while held"
        );

        drop(first);
    }

    #[test]
    fn release_allows_reacquire() {
        let name = unique_name("reacquire");
        let first = Lock::try_acquire(&name).expect("first acquire");
        assert!(first.is_some(), "first acquire must succeed");
        drop(first);

        let again = Lock::try_acquire(&name).expect("acquire after release");
        assert!(again.is_some(), "acquire after release must succeed");
        drop(again);
    }

    #[test]
    fn name_for_state_is_stable_and_distinct() {
        let a = Lock::name_for_state(Path::new(r"C:\uplinks\wan1.json"));
        let b = Lock::name_for_state(Path::new(r"C:\uplinks\wan2.json"));
        assert_ne!(a, b, "different profiles must not share a lock");
        assert_eq!(a, Lock::name_for_state(Path::new(r"C:\uplinks\wan1.json")));

        // Case-insensitive in the path, like the Go hash input.
        assert_eq!(a, Lock::name_for_state(Path::new(r"c:\uplinks\WAN1.json")));

        assert!(
            a.starts_with("Global\\esurfing-uplink-daemon-"),
            "unexpected name {a}"
        );
        // Four hash bytes, lowercase hex.
        let suffix = &a["Global\\esurfing-uplink-daemon-".len()..];
        assert_eq!(suffix.len(), 8, "unexpected suffix {suffix}");
        assert!(suffix
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn default_profile_keeps_the_historical_name() {
        // The default profile must keep the old name so an installed Go daemon
        // still blocks a duplicate Rust one.
        let name = Lock::name_for_state(&crate::cfg::default_path());
        assert_eq!(name, "Global\\esurfing-uplink-daemon");
    }

    #[test]
    fn a_custom_profile_does_not_collide_with_the_default() {
        let default = Lock::name_for_state(&crate::cfg::default_path());
        let custom = Lock::name_for_state(Path::new(r"C:\uplinks\wan1.json"));
        assert_ne!(default, custom);
    }
}

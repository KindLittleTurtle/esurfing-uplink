//! Bounded daemon log: a boot-time daemon that runs for months must not fill the
//! disk. When the file passes the cap it becomes `<path>.1` and a fresh file
//! starts.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::Result;

/// Go's `maxLogBytes` is `2 << 20`; a boot-time daemon logs a handful of lines
/// per instance per minute, so 2 MiB is weeks of history and one rotation keeps
/// the previous window next to it.
pub const DEFAULT_MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// A file that rotates once past the cap.
pub struct RotatingFile {
    path: PathBuf,
    max: u64,
    inner: Mutex<Inner>,
}

struct Inner {
    file: File,
    size: u64,
}

impl RotatingFile {
    pub fn open(path: &Path, max: u64) -> Result<Arc<RotatingFile>> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(dir);
            }
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Arc::new(RotatingFile {
            path: path.to_path_buf(),
            max: if max == 0 { DEFAULT_MAX_LOG_BYTES } else { max },
            inner: Mutex::new(Inner { file, size }),
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one line, rotating first when it would push the file past the
    /// cap. A logging failure is swallowed on purpose: a full disk must not
    /// take the daemon down with it.
    pub fn write_line(&self, line: &str) {
        let mut want = line.len() as u64 + 1;
        let mut g = match self.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if g.size > 0 && g.size + want > self.max {
            if let Ok(fresh) = self.rotate() {
                *g = fresh;
            }
            want = line.len() as u64 + 1;
        }
        let mut buf = String::with_capacity(line.len() + 1);
        buf.push_str(line);
        buf.push('\n');
        if g.file.write_all(buf.as_bytes()).is_ok() {
            g.size += want;
        }
    }

    fn rotate(&self) -> Result<Inner> {
        let old = self.path.with_extension(match self.path.extension() {
            Some(ext) => format!("{}.1", ext.to_string_lossy()),
            None => "1".to_string(),
        });
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&self.path, &old);
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        Ok(Inner { file, size: 0 })
    }
}

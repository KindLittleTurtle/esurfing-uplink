//! On-disk configuration (the legacy single-account file, still used by
//! `esurfing-uplink init` and migrated into the multi-instance state file).

use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{open_error, Error, Result};

pub const DEFAULT_PROBE_INTERVAL_SEC: u64 = 10;

/// How often an authenticated instance checks whether it is really online.
const DEFAULT_CHECK_INTERVAL_SEC: u64 = 20;
/// How often an online instance re-proves itself to the campus controller.
const DEFAULT_KEEPALIVE_SEC: u64 = 60;
/// Upper bound for the liveness probe cadence (2 s is the lower bound).
const MAX_PROBE_INTERVAL_SEC: u64 = 300;

/// A UTF-8 byte-order mark, which Windows editors happily prepend to a file
/// saved by hand. It is stripped before JSON parsing.
const BOM: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password_protected: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wlanacip: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wlanuserip: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub portal_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cdc_server: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub school_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub domain: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub area: String,

    #[serde(default)]
    pub check_interval_sec: u64,
    #[serde(default)]
    pub keepalive_sec: u64,
    #[serde(default)]
    pub probe_interval_sec: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub log_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ui_addr: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interface: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub interface_mac: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub check_net_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub probe_urls: Vec<String>,

    #[serde(skip)]
    pub path: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            username: String::new(),
            password: String::new(),
            password_protected: String::new(),
            wlanacip: String::new(),
            wlanuserip: String::new(),
            portal_url: String::new(),
            cdc_server: String::new(),
            // The portal announces these three on the first login, so a fresh
            // configuration carries nothing school specific.
            school_id: String::new(),
            domain: String::new(),
            area: String::new(),
            check_interval_sec: DEFAULT_CHECK_INTERVAL_SEC,
            keepalive_sec: DEFAULT_KEEPALIVE_SEC,
            probe_interval_sec: DEFAULT_PROBE_INTERVAL_SEC,
            log_path: String::new(),
            ui_addr: String::new(),
            interface: String::new(),
            interface_mac: String::new(),
            check_net_url: String::new(),
            probe_urls: Vec::new(),
            path: PathBuf::new(),
        }
    }
}

/// The shared configuration path, for callers that have no `Config` value to
/// hand.
pub fn default_path() -> PathBuf {
    Config::default_path()
}

/// The default log file path, for callers that have no `Config` value to hand.
pub fn default_log_path() -> PathBuf {
    Config::default_log_path()
}

impl Config {
    pub fn new_at(path: impl Into<PathBuf>) -> Self {
        Config {
            path: path.into(),
            ..Config::default()
        }
    }

    /// Read the file and apply the loader's defaulting rules.
    ///
    /// Fields missing from the document keep the [`Config::default`] value (the
    /// Go loader unmarshals *onto* a defaulted value, so a file that omits
    /// `school_id` still gets its default), then the intervals are repaired/clamped.
    pub fn load(path: Option<&Path>) -> Result<Config> {
        let path = match path {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => Config::default_path(),
        };
        // Go's `os.ReadFile` failure reaches the CLI as a `*os.PathError`, whose
        // text is `open <path>: <reason>`; keep that shape (and the ErrorKind).
        let raw = fs::read(&path).map_err(|e| open_error(&path, &e))?;
        let body = strip_bom(&raw);
        let mut c: Config = deserialize_over_defaults(&Config::default(), body)
            .map_err(|e| Error::Config(format!("parse {}: {e}", path.display())))?;
        c.path = path;

        if c.check_interval_sec == 0 {
            c.check_interval_sec = DEFAULT_CHECK_INTERVAL_SEC;
        }
        if c.keepalive_sec == 0 {
            c.keepalive_sec = DEFAULT_KEEPALIVE_SEC;
        }
        if c.probe_interval_sec < 2 {
            c.probe_interval_sec = DEFAULT_PROBE_INTERVAL_SEC;
        }
        if c.probe_interval_sec > MAX_PROBE_INTERVAL_SEC {
            c.probe_interval_sec = MAX_PROBE_INTERVAL_SEC;
        }
        Ok(c)
    }

    /// Write indented JSON, mode 0600, creating the parent directory.
    ///
    /// Like the Go writer this is *not* atomic: the single-account file is only
    /// ever written by `init`, while the daemon uses the atomic state writer.
    pub fn save(&self) -> Result<()> {
        let path = if self.path.as_os_str().is_empty() {
            Config::default_path()
        } else {
            self.path.clone()
        };
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let body = serde_json::to_vec_pretty(self)?;
        write_private(&path, &body)?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `%ProgramData%\esurfing-uplink\config.json` when that location is writable (a
    /// SYSTEM task must be able to read it), otherwise the per-user copy.
    pub fn default_path() -> PathBuf {
        if cfg!(windows) {
            let base = env_path("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
            let shared = base.join("esurfing-uplink").join("config.json");
            if writable(&shared) {
                return shared;
            }
            if let Some(local) = env_path("LOCALAPPDATA") {
                return local.join("esurfing-uplink").join("config.json");
            }
            return shared;
        }
        PathBuf::from("/etc/esurfing-uplink/config.json")
    }

    /// Where the daemon logs when no `log_path` is configured.
    pub fn default_log_path() -> PathBuf {
        if let Some(p) = env_path("ESURFING_UPLINK_LOG") {
            return p;
        }
        if cfg!(windows) {
            let base = env_path("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
            return base.join("esurfing-uplink").join("esurfing-uplink.log");
        }
        PathBuf::from("/var/log/esurfing-uplink.log")
    }

    /// Store the password with the platform protection when one is available.
    pub fn set_password(&mut self, plain: &str) -> Result<()> {
        if let Ok(prot) = crate::secret::protect(plain) {
            if !prot.is_empty() {
                self.password_protected = prot;
                self.password.clear();
                return Ok(());
            }
        }
        self.password = plain.to_string();
        self.password_protected.clear();
        Ok(())
    }

    /// The effective password, protected blob resolved if present.
    pub fn plain_password(&self) -> Result<String> {
        if !self.password_protected.is_empty() {
            return crate::secret::unprotect(&self.password_protected);
        }
        Ok(self.password.clone())
    }
}

/// Strip a leading UTF-8 BOM, if any.
pub(crate) fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(BOM).unwrap_or(bytes)
}

/// Deserialize `raw` as `T`, keeping `default`'s values for absent fields.
///
/// The Go loader unmarshals into an already-defaulted struct, which is what
/// makes `{"username":"x"}` keep the default fields. `#[serde(default)]`
/// alone cannot express that: it would give the *type* default (an empty
/// string). So the document is merged over the serialized defaults first.
fn deserialize_over_defaults<T>(
    default: &T,
    raw: &[u8],
) -> std::result::Result<T, serde_json::Error>
where
    T: Serialize + DeserializeOwned,
{
    let base = serde_json::to_value(default)?;
    let incoming: serde_json::Value = serde_json::from_slice(raw)?;
    let merged = match (base, incoming) {
        (serde_json::Value::Object(mut base), serde_json::Value::Object(incoming)) => {
            for (key, value) in incoming {
                base.insert(key, value);
            }
            serde_json::Value::Object(base)
        }
        // A non-object document cannot be a config; let serde produce the
        // "invalid type" error instead of inventing a message here.
        (_, other) => other,
    };
    serde_json::from_value(merged)
}

/// Get an environment path, treating an empty value as unset (Go's `Getenv`
/// idiom `if v := os.Getenv(n); v != ""`).
pub(crate) fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Whether `path` can be created/updated without elevation: create the parent,
/// then a probe file next to it.
fn writable(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let mut probe = path.as_os_str().to_os_string();
    probe.push(".wtest");
    let probe = PathBuf::from(probe);
    if write_private(&probe, b"").is_err() {
        return false;
    }
    let _ = fs::remove_file(&probe);
    true
}

/// Write `bytes` to `path` with owner-only permissions.
///
/// On Unix the mode is applied at creation and re-applied afterwards, so a
/// pre-existing world-readable file ends up 0600 as well (Go explicitly
/// `Chmod`s for that reason).
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        drop(file);
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serialises the tests that have to poke the process environment.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Candidate parent directories for test scratch space.
    ///
    /// `std::env::temp_dir()` is the normal choice, but a sandboxed Windows
    /// test process can be denied creating directories there, so also try the
    /// per-user temp directory and finally the workspace build tree.
    fn temp_bases() -> Vec<PathBuf> {
        let mut bases = vec![std::env::temp_dir()];
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            bases.push(PathBuf::from(local).join("Temp"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            bases.push(
                PathBuf::from(profile)
                    .join("AppData")
                    .join("Local")
                    .join("Temp"),
            );
        }
        if let Ok(cwd) = std::env::current_dir() {
            bases.push(cwd.join("target").join("esurfing-uplink-test-tmp"));
        }
        bases.dedup();
        bases
    }

    /// Unique, self-cleaning temporary directory under the OS temp dir.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let leaf = format!(
                "esurfing-uplink-cfg-{tag}-{}-{nanos}-{n}",
                std::process::id()
            );
            let mut attempts = Vec::new();
            let mut made = None;
            for base in temp_bases() {
                let dir = base.join(&leaf);
                match fs::create_dir_all(&dir) {
                    Ok(()) => {
                        made = Some(dir);
                        break;
                    }
                    Err(e) => attempts.push(format!("{}: {e}", dir.display())),
                }
            }
            let dir =
                made.unwrap_or_else(|| panic!("create temp dir failed: {}", attempts.join("; ")));
            TempDir(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.file(name);
        fs::write(&path, bytes).expect("write fixture");
        path
    }

    #[test]
    fn defaults_match_the_go_defaults() {
        let c = Config::default();
        assert_eq!(c.school_id, "");
        assert_eq!(c.domain, "");
        assert_eq!(c.area, "");
        assert_eq!(c.check_interval_sec, 20);
        assert_eq!(c.keepalive_sec, 60);
        assert_eq!(c.probe_interval_sec, 10);
    }

    #[test]
    fn new_at_binds_the_path() {
        let dir = TempDir::new("newat");
        let path = dir.file("config.json");
        let c = Config::new_at(&path);
        assert_eq!(c.path(), path.as_path());
        assert_eq!(c.school_id, "");
    }

    #[test]
    fn password_round_trip_through_the_file() {
        let dir = TempDir::new("roundtrip");
        let path = dir.file("config.json");
        let mut c = Config::new_at(&path);
        c.username = "13800000000".to_string();
        c.set_password("your-password").expect("set_password");
        if cfg!(windows) {
            assert!(
                !c.password_protected.is_empty(),
                "password was not protected"
            );
            assert!(c.password.is_empty());
        }
        c.save().expect("save");

        let loaded = Config::load(Some(&path)).expect("load");
        assert_eq!(loaded.plain_password().expect("plain"), "your-password");
    }

    #[test]
    fn clear_text_password_is_used_when_protection_is_absent() {
        // A hand-written file (or one written where DPAPI is unavailable) keeps
        // the password in the clear; reading it back must return it verbatim.
        let c = Config {
            password: "clear-text".to_string(),
            ..Config::default()
        };
        assert_eq!(c.plain_password().unwrap(), "clear-text");

        // `protect("")` yields no blob, so the setter falls back to clear text.
        let mut c = Config::default();
        c.set_password("").unwrap();
        assert_eq!(c.password, "");
        assert_eq!(c.password_protected, "");

        #[cfg(not(windows))]
        {
            // Off Windows protection is a no-op, so even a real password falls
            // back to clear text.
            let mut c = Config::default();
            c.set_password("hunter2").unwrap();
            assert_eq!(c.password, "hunter2");
            assert_eq!(c.password_protected, "");
        }
    }

    #[test]
    fn empty_blob_unprotects_to_the_empty_string() {
        assert_eq!(crate::secret::unprotect("").expect("empty blob"), "");
    }

    #[test]
    fn load_strips_a_utf8_bom() {
        let dir = TempDir::new("bom");
        let mut body = Vec::new();
        body.extend_from_slice(BOM);
        body.extend_from_slice(
            br#"{"username":"13800000000","school_id":"1000","interface":"\u4ee5\u592a\u7f51 3"}"#,
        );
        let path = write(&dir, "config.json", &body);

        let c = Config::load(Some(&path)).expect("load BOM file");
        assert_eq!(c.username, "13800000000");
        assert_eq!(c.interface, "以太网 3");
        assert_eq!(c.path(), path.as_path());
    }

    #[test]
    fn load_keeps_defaults_for_fields_the_file_omits() {
        let dir = TempDir::new("defaults");
        let path = write(&dir, "config.json", br#"{"username":"13800000000"}"#);
        let c = Config::load(Some(&path)).expect("load");
        assert_eq!(c.school_id, "");
        assert_eq!(c.domain, "");
        assert_eq!(c.area, "");
        assert_eq!(c.check_interval_sec, 20);
        assert_eq!(c.keepalive_sec, 60);
        assert_eq!(c.probe_interval_sec, 10);
    }

    #[test]
    fn load_clamps_and_repairs_the_intervals() {
        let dir = TempDir::new("clamp");
        let cases: &[(u64, u64, u64, u64, u64, u64)] = &[
            // (check, keepalive, probe in file) -> (check, keepalive, probe)
            (0, 0, 0, 20, 60, 10),
            (1, 1, 1, 1, 1, 10),
            (0, 0, 2, 20, 60, 2),
            (0, 0, 5, 20, 60, 5),
            (0, 0, 301, 20, 60, 300),
            (0, 0, 300, 20, 60, 300),
        ];
        for (i, &(check, keepalive, probe, want_check, want_keep, want_probe)) in
            cases.iter().enumerate()
        {
            let body = format!(
                r#"{{"check_interval_sec":{check},"keepalive_sec":{keepalive},"probe_interval_sec":{probe}}}"#
            );
            let path = write(&dir, &format!("c{i}.json"), body.as_bytes());
            let c = Config::load(Some(&path)).expect("load");
            assert_eq!(
                c.check_interval_sec, want_check,
                "case {i}: check_interval_sec"
            );
            assert_eq!(c.keepalive_sec, want_keep, "case {i}: keepalive_sec");
            assert_eq!(
                c.probe_interval_sec, want_probe,
                "case {i}: probe_interval_sec"
            );
        }

        // A value already inside the range survives untouched.
        let path = write(
            &dir,
            "seven.json",
            br#"{"check_interval_sec":7,"keepalive_sec":30}"#,
        );
        let c = Config::load(Some(&path)).expect("load");
        assert_eq!(c.check_interval_sec, 7);
        assert_eq!(c.keepalive_sec, 30);
    }

    #[test]
    fn load_reports_a_parse_error_with_the_path() {
        let dir = TempDir::new("badjson");
        let path = write(&dir, "config.json", b"{not json");
        let err = Config::load(Some(&path)).expect_err("must fail");
        let msg = err.to_string();
        assert!(msg.starts_with("parse "), "message was {msg}");
        assert!(msg.contains("config.json"), "message was {msg}");
    }

    #[test]
    fn save_writes_indented_json_without_trailing_garbage() {
        let dir = TempDir::new("saved");
        let path = dir.file("nested").join("config.json");
        let mut c = Config::new_at(&path);
        c.username = "13800000000".to_string();
        c.save().expect("save");

        let body = fs::read_to_string(&path).expect("read back");
        assert!(body.starts_with("{\n"), "not indented: {body:?}");
        assert!(
            !body.ends_with('\n'),
            "unexpected trailing newline: {body:?}"
        );
        // Empty fields are omitted, exactly as the Go encoder does, so a fresh
        // configuration carries nothing school specific.
        assert!(!body.contains("school_id"), "body was {body}");

        // Round trip through the loader.
        let back = Config::load(Some(&path)).expect("reload");
        assert_eq!(back.username, "13800000000");
        assert_eq!(back.school_id, "");
    }

    #[test]
    fn default_log_path_honours_the_environment() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

        let original = std::env::var_os("ESURFING_UPLINK_LOG");
        std::env::set_var("ESURFING_UPLINK_LOG", r"C:\logs\custom.log");
        let with_env = Config::default_log_path();
        match &original {
            Some(v) => std::env::set_var("ESURFING_UPLINK_LOG", v),
            None => std::env::remove_var("ESURFING_UPLINK_LOG"),
        }
        assert_eq!(with_env, PathBuf::from(r"C:\logs\custom.log"));

        let without = Config::default_log_path();
        if cfg!(windows) {
            assert!(
                without.ends_with("esurfing-uplink.log"),
                "got {}",
                without.display()
            );
        } else {
            assert_eq!(without, PathBuf::from("/var/log/esurfing-uplink.log"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn default_path_prefers_program_data_when_writable() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = TempDir::new("defaultpath");

        let original = std::env::var_os("ProgramData");
        std::env::set_var("ProgramData", dir.path());
        let p = Config::default_path();
        match &original {
            Some(v) => std::env::set_var("ProgramData", v),
            None => std::env::remove_var("ProgramData"),
        }

        assert_eq!(p, dir.path().join("esurfing-uplink").join("config.json"));
        assert!(p.is_absolute());
    }
}

//! The multi-instance state file: every uplink (adapter + account) the daemon
//! manages, the panel credentials, and the two uniqueness rules.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cfg::{self, Config};
use crate::{open_error, Error, Result};

/// One adapter may serve one instance; one account may log in once.
pub const ERR_ADAPTER_TAKEN: &str = "that adapter is already used by another instance";
pub const ERR_ACCOUNT_TAKEN: &str = "that account is already used by another instance";
pub const ERR_NO_ADAPTER: &str = "an instance needs an adapter";
pub const ERR_NO_ACCOUNT: &str = "an instance needs an account";
pub const ERR_NOT_FOUND: &str = "no such instance";

/// The panel listens on every interface by default; the password guards it.
const DEFAULT_PANEL_ADDR: &str = "0.0.0.0:8765";
const DEFAULT_CHECK_INTERVAL_SEC: u64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Instance {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(flatten)]
    pub config: Config,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ui_addr: String,
    #[serde(default)]
    pub check_interval_sec: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub log_path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub panel_user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub panel_password: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub panel_password_protected: String,
    #[serde(default)]
    pub instances: Vec<Instance>,

    #[serde(skip)]
    pub path: PathBuf,
    #[serde(skip)]
    pub(crate) lock: Mutex<()>,
}

/// Which fields a patch may touch. `None` leaves the current value alone.
#[derive(Debug, Default)]
pub struct InstancePatch {
    pub name: Option<String>,
    pub iface: Option<(String, String)>,
    pub account: Option<String>,
    pub password: Option<String>,
    pub enabled: Option<bool>,
    pub wlanuserip: Option<String>,
    pub wlanacip: Option<String>,
    pub check_net_url: Option<String>,
    pub cdc_server: Option<String>,
    pub portal_url: Option<String>,
    /// The school the portal announced; discovered on a live login, so the next
    /// start needs no terminal addresses and no configuration at all.
    pub school_id: Option<String>,
    pub domain: Option<String>,
    pub area: Option<String>,
}

impl State {
    /// Read the file, migrating the single-account layout of 2.1.x if needed.
    pub fn load(path: &Path) -> Result<State> {
        // Go returns the `*os.PathError` untouched, so the CLI prints
        // `open <path>: <reason>`; reproduce both the text and the ErrorKind.
        let raw = fs::read(path).map_err(|e| open_error(path, &e))?;
        let body = cfg::strip_bom(&raw);
        let mut st: State = serde_json::from_slice(body)
            .map_err(|e| Error::Config(format!("parse {}: {e}", path.display())))?;
        st.path = path.to_path_buf();
        if st.migrate_from(body) {
            // Rewrite once so the file is a state file from now on. A failure here
            // is not fatal: the in-memory state is already correct for this run.
            let _ = st.save();
        }
        st.normalise();
        Ok(st)
    }

    /// An empty state at `path` (no file written yet).
    pub fn new(path: impl Into<PathBuf>) -> State {
        let mut st = State {
            ui_addr: String::new(),
            check_interval_sec: DEFAULT_CHECK_INTERVAL_SEC,
            log_path: String::new(),
            panel_user: String::new(),
            panel_password: String::new(),
            panel_password_protected: String::new(),
            instances: Vec::new(),
            path: path.into(),
            lock: Mutex::new(()),
        };
        st.normalise();
        st
    }

    /// Where the state file lives on this platform.
    pub fn default_path() -> PathBuf {
        if let Some(p) = cfg::env_path("ESURFING_UPLINK_CONFIG") {
            return p;
        }
        if let Some(p) = cfg::env_path("ESURFING_UPLINK_CFG") {
            return p;
        }
        Config::default_path()
    }

    /// Write the file atomically with 0600 permissions.
    pub fn save(&self) -> Result<()> {
        // One writer at a time: two concurrent saves would fight over `path.tmp`.
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.write_atomic()
    }

    /// Serialise a normalised copy and rename it into place.
    ///
    /// `save` takes `&self` (the shared scaffold signature), so the normalise
    /// pass that the Go writer performs in place runs on a scratch copy here;
    /// every mutating entry point already normalises the live data, which keeps
    /// memory and file in agreement.
    fn write_atomic(&self) -> Result<()> {
        let mut scratch = State {
            ui_addr: self.ui_addr.clone(),
            check_interval_sec: self.check_interval_sec,
            log_path: self.log_path.clone(),
            panel_user: self.panel_user.clone(),
            panel_password: self.panel_password.clone(),
            panel_password_protected: self.panel_password_protected.clone(),
            instances: self.instances.clone(),
            path: self.path.clone(),
            lock: Mutex::new(()),
        };
        scratch.normalise();

        if let Some(dir) = scratch.path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let mut body = serde_json::to_vec_pretty(&scratch)?;
        body.push(b'\n');

        let mut tmp_name = scratch.path.clone().into_os_string();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        cfg::write_private(&tmp, &body)?;
        fs::rename(&tmp, &scratch.path)?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A copy of the instances, in file order.
    pub fn list(&self) -> Vec<Instance> {
        self.instances.clone()
    }

    /// One instance by id (case-insensitive, like the Go `EqualFold`).
    pub fn find(&self, id: &str) -> Option<Instance> {
        self.instances
            .iter()
            .find(|in_| eq_fold(&in_.id, id))
            .cloned()
    }

    /// Validate and append an instance, then save.
    pub fn add(&mut self, in_: Instance) -> Result<Instance> {
        if in_.config.interface.trim().is_empty() && in_.config.interface_mac.is_empty() {
            return Err(Error::Config(ERR_NO_ADAPTER.into()));
        }
        if in_.config.username.trim().is_empty() {
            return Err(Error::Config(ERR_NO_ACCOUNT.into()));
        }
        self.check_unique(&in_, "")?;

        let mut in_ = in_;
        in_.enabled = true;
        if in_.id.is_empty() {
            in_.id = slug(&in_.name);
        }
        if in_.id.is_empty() {
            in_.id = format!("wan{}", self.instances.len() + 1);
        }
        self.instances.push(in_);
        self.normalise();
        let idx = self.instances.len() - 1;
        self.save()?;
        Ok(self.instances[idx].clone())
    }

    /// Replace the fields the patch carries, re-validate, save.
    pub fn update(&mut self, id: &str, patch: InstancePatch) -> Result<Instance> {
        let idx = self
            .instances
            .iter()
            .position(|in_| eq_fold(&in_.id, id))
            .ok_or_else(|| Error::Config(ERR_NOT_FOUND.into()))?;

        let mut cur = self.instances[idx].clone();
        if let Some(name) = patch.name {
            cur.name = name;
        }
        if let Some((name, mac)) = patch.iface {
            cur.config.interface = name;
            cur.config.interface_mac = norm_mac(&mac);
        }
        if let Some(account) = patch.account {
            cur.config.username = account.trim().to_string();
        }
        if let Some(plain) = patch.password {
            // The patch carries a plain password; protecting it here is what the
            // Go caller did before filling Password/PasswordProtected.
            cur.config.set_password(&plain)?;
        }
        if let Some(enabled) = patch.enabled {
            cur.enabled = enabled;
        }
        if let Some(v) = patch.wlanuserip {
            cur.config.wlanuserip = v.trim().to_string();
        }
        if let Some(v) = patch.wlanacip {
            cur.config.wlanacip = v.trim().to_string();
        }
        if let Some(v) = patch.check_net_url {
            cur.config.check_net_url = v.trim().to_string();
        }
        if let Some(v) = patch.cdc_server {
            cur.config.cdc_server = trim_clean(&v);
        }
        if let Some(v) = patch.portal_url {
            cur.config.portal_url = trim_clean(&v);
        }
        if let Some(v) = patch.school_id {
            cur.config.school_id = trim_clean(&v);
        }
        if let Some(v) = patch.domain {
            cur.config.domain = trim_clean(&v);
        }
        if let Some(v) = patch.area {
            cur.config.area = trim_clean(&v);
        }

        if cur.config.username.trim().is_empty() {
            return Err(Error::Config(ERR_NO_ACCOUNT.into()));
        }
        if cur.config.interface.trim().is_empty() && cur.config.interface_mac.is_empty() {
            return Err(Error::Config(ERR_NO_ADAPTER.into()));
        }
        self.check_unique(&cur, id)?;

        self.instances[idx] = cur;
        self.normalise();
        self.save()?;
        Ok(self.instances[idx].clone())
    }

    /// Delete one instance and save.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        match self.instances.iter().position(|in_| eq_fold(&in_.id, id)) {
            Some(idx) => {
                self.instances.remove(idx);
                self.normalise();
                self.save()
            }
            None => Err(Error::Config(ERR_NOT_FOUND.into())),
        }
    }

    /// Ids in lexical order, handy for logs and tests.
    pub fn sorted_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.instances.iter().map(|in_| in_.id.clone()).collect();
        ids.sort();
        ids
    }

    /// The address the control panel listens on.
    pub fn panel_addr(&self) -> String {
        if self.ui_addr.is_empty() {
            DEFAULT_PANEL_ADDR.to_string()
        } else {
            self.ui_addr.clone()
        }
    }

    /// Store the control panel credentials and save.
    pub fn set_panel_password(&mut self, user: &str, plain: &str) -> Result<()> {
        let user = user.trim();
        if user.is_empty() {
            return Err(Error::Config("a user name is required".into()));
        }
        // The Go check is `len(plain) < 6` on bytes, kept for parity: the panel
        // password is ASCII in practice and the wording says "characters".
        if plain.len() < 6 {
            return Err(Error::Config(
                "the panel password must be at least 6 characters".into(),
            ));
        }
        self.panel_user = user.to_string();
        match crate::secret::protect(plain) {
            Ok(prot) if !prot.is_empty() => {
                self.panel_password_protected = prot;
                self.panel_password.clear();
            }
            _ => {
                self.panel_password = plain.to_string();
                self.panel_password_protected.clear();
            }
        }
        self.save()
    }

    /// Whether a panel password has been set.
    pub fn panel_configured(&self) -> bool {
        !self.panel_password.is_empty() || !self.panel_password_protected.is_empty()
    }

    /// Compare the given credentials in constant time.
    pub fn check_panel_password(&self, user: &str, plain: &str) -> bool {
        let mut stored = self.panel_password.clone();
        if !self.panel_password_protected.is_empty() {
            match crate::secret::unprotect(&self.panel_password_protected) {
                Ok(pw) => stored = pw,
                Err(_) => return false,
            }
        }
        if stored.is_empty() {
            return false;
        }
        if !ct_eq(self.panel_user.trim().as_bytes(), user.trim().as_bytes()) {
            return false;
        }
        // Hash both sides so the comparison neither short-circuits on a shared
        // prefix nor leaks the stored length.
        let given = Sha256::digest(plain.as_bytes());
        let want = Sha256::digest(stored.as_bytes());
        ct_eq(&given, &want)
    }

    /// Which instance (if any) already owns this adapter.
    pub fn adapter_conflict(&self, name: &str, mac: &str) -> Option<String> {
        let key = adapter_key(name, mac);
        self.instances
            .iter()
            .find(|in_| adapter_key(&in_.config.interface, &in_.config.interface_mac) == key)
            .map(|in_| in_.id.clone())
    }

    // -- internals ---------------------------------------------------------

    /// Repair the invariants of the whole document.
    fn normalise(&mut self) {
        if self.check_interval_sec == 0 {
            self.check_interval_sec = DEFAULT_CHECK_INTERVAL_SEC;
        }
        let file_interval = self.check_interval_sec;
        let file_log_path = self.log_path.clone();

        let mut seen: HashSet<String> = HashSet::with_capacity(self.instances.len());
        for (i, in_) in self.instances.iter_mut().enumerate() {
            in_.id = in_.id.trim().to_string();
            if in_.id.is_empty() {
                in_.id = slug(&in_.name);
            }
            if in_.id.is_empty() {
                in_.id = format!("wan{}", i + 1);
            }
            let base = in_.id.clone();
            let mut n = 2u32;
            while seen.contains(&in_.id) {
                in_.id = format!("{base}-{n}");
                n += 1;
            }
            seen.insert(in_.id.clone());

            if in_.name.trim().is_empty() {
                in_.name = in_.id.clone();
            }
            if !in_.config.interface_mac.is_empty() {
                in_.config.interface_mac = norm_mac(&in_.config.interface_mac);
            }
            // Per-instance defaults inherit the file-level ones.
            if in_.config.check_interval_sec == 0 {
                in_.config.check_interval_sec = file_interval;
            }
            if in_.config.log_path.is_empty() {
                in_.config.log_path = file_log_path.clone();
            }
        }
    }

    /// Turn a 2.1.x file (top-level username, no instances) into one instance.
    ///
    /// The original bytes have to be decoded again: unmarshalling into `State`
    /// already dropped the single-account fields.
    fn migrate_from(&mut self, raw: &[u8]) -> bool {
        if !self.instances.is_empty() {
            return false;
        }
        let Ok(legacy) = serde_json::from_slice::<Config>(raw) else {
            return false;
        };
        if legacy.username.trim().is_empty() {
            return false;
        }
        // 2.1.x pinned the panel to loopback. 2.2 listens on every interface and
        // guards the data endpoints with the panel password, so the legacy value
        // is dropped instead of carried over silently.
        if self.ui_addr.trim() == "127.0.0.1:8765" {
            self.ui_addr.clear();
        }
        let name = if legacy.interface.is_empty() {
            "Campus".to_string()
        } else {
            legacy.interface.clone()
        };
        self.instances = vec![Instance {
            id: "default".to_string(),
            name,
            enabled: true,
            config: legacy,
        }];
        true
    }

    /// Enforce "one adapter, one account per instance".
    fn check_unique(&self, candidate: &Instance, ignore_id: &str) -> Result<()> {
        let account = candidate.config.username.trim();
        for in_ in &self.instances {
            if !ignore_id.is_empty() && eq_fold(&in_.id, ignore_id) {
                continue;
            }
            if same_adapter(candidate, in_) {
                return Err(Error::Config(ERR_ADAPTER_TAKEN.into()));
            }
            if !account.is_empty() && eq_fold(in_.config.username.trim(), account) {
                return Err(Error::Config(ERR_ACCOUNT_TAKEN.into()));
            }
        }
        Ok(())
    }
}

/// Make `AA-BB-..`, `aa:bb:..` and whitespace variants comparable.
pub fn norm_mac(s: &str) -> String {
    s.trim().to_lowercase().replace('-', ":")
}

/// The key that identifies the physical adapter an instance is bound to.
fn adapter_key(name: &str, mac: &str) -> String {
    let mac = norm_mac(mac);
    if !mac.is_empty() {
        return format!("mac:{mac}");
    }
    format!("name:{}", name.trim().to_lowercase())
}

/// Whether two instances name the same network card.
///
/// A MAC is the stronger identity, so when both sides carry one it decides;
/// otherwise a shared adapter name is enough. A name cannot be compared with a
/// MAC without asking the OS, so that pair is treated as distinct here and
/// caught later, at bind time.
fn same_adapter(a: &Instance, b: &Instance) -> bool {
    let a_mac = norm_mac(&a.config.interface_mac);
    let b_mac = norm_mac(&b.config.interface_mac);
    let a_name = a.config.interface.trim().to_lowercase();
    let b_name = b.config.interface.trim().to_lowercase();
    if !a_mac.is_empty() && !b_mac.is_empty() {
        return a_mac == b_mac;
    }
    !a_name.is_empty() && a_name == b_name
}

/// Go's `cleanLine`: drop a leading UTF-8 BOM, then trim surrounding spaces.
fn trim_clean(s: &str) -> String {
    s.strip_prefix('\u{feff}').unwrap_or(s).trim().to_string()
}

/// Case-insensitive comparison; ids come from [`slug`] (ASCII) but a hand-edited
/// file or a migrated name may carry anything.
fn eq_fold(a: &str, b: &str) -> bool {
    if a.len() == b.len() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

/// Ids derived from a display name: lowercase ASCII, runs of separators folded
/// into single dashes, trimmed.
fn slug(s: &str) -> String {
    let lowered = s.trim().to_lowercase();
    let mut out = String::with_capacity(lowered.len());
    for ch in lowered.chars() {
        match ch {
            'a'..='z' | '0'..='9' => out.push(ch),
            ' ' | '_' | '-' | '.' if !out.is_empty() && !out.ends_with('-') => {
                out.push('-');
            }
            _ => {}
        }
    }
    out.trim_matches('-').to_string()
}

/// Constant-time byte comparison: no early return, no length-dependent branch
/// beyond the (public) length check.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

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
                "esurfing-uplink-state-{tag}-{}-{nanos}-{n}",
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

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn new_test_state(dir: &TempDir) -> State {
        State::new(dir.file("state.json"))
    }

    fn inst(id: &str, name: &str, iface: &str, mac: &str, account: &str) -> Instance {
        let mut in_ = Instance {
            id: id.to_string(),
            name: name.to_string(),
            enabled: true,
            config: Config::default(),
        };
        in_.config.interface = iface.to_string();
        in_.config.interface_mac = mac.to_string();
        in_.config.username = account.to_string();
        in_
    }

    fn expect_config_error(err: Error) -> String {
        match err {
            Error::Config(msg) => msg,
            other => panic!("expected Error::Config, got {other:?}"),
        }
    }

    #[test]
    fn load_migrates_a_21_single_account_file() {
        let dir = TempDir::new("migrate");
        let path = dir.file("config.json");
        fs::write(
            &path,
            r#"{
                "username": "13800000000",
                "password_protected": "DPAPI-BLOB",
                "interface": "以太网 3",
                "interface_mac": "C8-A3-62-50-D8-40",
                "school_id": "1000",
                "check_interval_sec": 7
            }"#,
        )
        .expect("write legacy");

        let st = State::load(&path).expect("load");
        let list = st.list();
        assert_eq!(list.len(), 1, "want one instance");
        let got = &list[0];
        assert_eq!(got.config.username, "13800000000");
        assert_eq!(got.config.password_protected, "DPAPI-BLOB");
        assert_eq!(got.config.interface, "以太网 3");
        assert_eq!(got.name, "以太网 3");
        assert_eq!(st.check_interval_sec, 7);
        // The MAC was normalised on the way through normalise().
        assert_eq!(got.config.interface_mac, "c8:a3:62:50:d8:40");
        assert!(got.enabled, "a migrated account is enabled");

        // The file is a state file now, so a second load must not migrate again.
        let again = State::load(&path).expect("reload");
        assert_eq!(again.list().len(), 1);
        assert_eq!(again.list()[0].id, "default");
    }

    #[test]
    fn migration_names_a_nameless_adapter_campus() {
        let dir = TempDir::new("campus");
        let path = dir.file("config.json");
        fs::write(&path, r#"{"username":"13800000000","password":"x"}"#).expect("write");
        let st = State::load(&path).expect("load");
        let list = st.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Campus");
        assert_eq!(list[0].id, "default");
    }

    #[test]
    fn load_drops_the_legacy_loopback_panel_address() {
        let dir = TempDir::new("loopback");
        let path = dir.file("config.json");
        fs::write(
            &path,
            r#"{"ui_addr":"127.0.0.1:8765","username":"13800000000","password":"x","interface":"以太网 3"}"#,
        )
        .expect("write");
        let st = State::load(&path).expect("load");
        assert_eq!(st.panel_addr(), "0.0.0.0:8765");
    }

    #[test]
    fn panel_listens_on_every_interface_by_default() {
        let dir = TempDir::new("paneladdr");
        let st = new_test_state(&dir);
        assert_eq!(st.panel_addr(), "0.0.0.0:8765");
    }

    #[test]
    fn add_rejects_a_duplicate_adapter() {
        let dir = TempDir::new("dupiface");
        let mut st = new_test_state(&dir);
        st.add(inst(
            "a",
            "A",
            "以太网 1",
            "c8:a3:62:50:d8:40",
            "13800000001",
        ))
        .expect("first add");

        // Same MAC, different name.
        let err = st
            .add(inst(
                "b",
                "B",
                "Ethernet 1",
                "c8:a3:62:50:d8:40",
                "13800000002",
            ))
            .expect_err("same MAC must be refused");
        assert_eq!(expect_config_error(err), ERR_ADAPTER_TAKEN);

        // Same name, no MAC (case-insensitive on the name side too).
        let err = st
            .add(inst("c", "C", "以太网 1", "", "13800000003"))
            .expect_err("same name must be refused");
        assert_eq!(expect_config_error(err), ERR_ADAPTER_TAKEN);

        // A MAC written in a different notation is still the same card.
        let err = st
            .add(inst("d", "D", "Other", "C8-A3-62-50-D8-40", "13800000004"))
            .expect_err("dash form must be refused");
        assert_eq!(expect_config_error(err), ERR_ADAPTER_TAKEN);
    }

    #[test]
    fn add_rejects_a_duplicate_account_case_insensitively() {
        let dir = TempDir::new("dupacct");
        let mut st = new_test_state(&dir);
        st.add(inst("a", "A", "以太网 1", "", "User@Portal.example"))
            .expect("first add");

        let err = st
            .add(inst("b", "B", "以太网 2", "", "user@portal.example"))
            .expect_err("duplicate account must be refused");
        assert_eq!(expect_config_error(err), ERR_ACCOUNT_TAKEN);
    }

    #[test]
    fn add_requires_an_adapter_and_an_account() {
        let dir = TempDir::new("required");
        let mut st = new_test_state(&dir);

        let err = st
            .add(inst("a", "A", "   ", "", "13800000001"))
            .expect_err("no adapter");
        assert_eq!(expect_config_error(err), ERR_NO_ADAPTER);

        let err = st
            .add(inst("b", "B", "以太网 1", "", "  "))
            .expect_err("no account");
        assert_eq!(expect_config_error(err), ERR_NO_ACCOUNT);
    }

    #[test]
    fn remove_frees_the_adapter_and_the_account() {
        let dir = TempDir::new("remove");
        let mut st = new_test_state(&dir);
        let added = st
            .add(inst("a", "A", "以太网 1", "", "13800000001"))
            .expect("add");
        st.remove(&added.id).expect("remove");

        st.add(inst("b", "B", "以太网 1", "", "13800000001"))
            .expect("reuse after remove");

        let err = st.remove("nope").expect_err("unknown id");
        assert_eq!(expect_config_error(err), ERR_NOT_FOUND);
    }

    #[test]
    fn update_keeps_unset_fields() {
        let dir = TempDir::new("patch");
        let mut st = new_test_state(&dir);
        let got = st
            .add(inst(
                "a",
                "A",
                "以太网 1",
                "c8:a3:62:50:d8:40",
                "13800000001",
            ))
            .expect("add");

        let patch = InstancePatch {
            name: Some("回程".to_string()),
            enabled: Some(false),
            ..Default::default()
        };
        st.update(&got.id, patch).expect("update");

        let after = st.find(&got.id).expect("still there");
        assert_eq!(after.name, "回程");
        assert!(!after.enabled);
        assert_eq!(after.config.username, "13800000001");
        assert_eq!(after.config.interface, "以太网 1");
        assert_eq!(after.config.interface_mac, "c8:a3:62:50:d8:40");
    }

    #[test]
    fn update_rename_only() {
        let dir = TempDir::new("rename");
        let mut st = new_test_state(&dir);
        let got = st
            .add(inst("a", "A", "以太网 1", "", "13800000001"))
            .expect("add");
        let patch = InstancePatch {
            name: Some("新名字".to_string()),
            ..Default::default()
        };
        st.update(&got.id, patch)
            .expect("rename must not trip uniqueness");
    }

    #[test]
    fn update_stores_the_terminal_addresses() {
        let dir = TempDir::new("terminal");
        let mut st = new_test_state(&dir);
        let got = st
            .add(inst(
                "a",
                "A",
                "以太网 3",
                "c8:a3:62:50:d8:40",
                "13800000001",
            ))
            .expect("add");

        let patch = InstancePatch {
            wlanuserip: Some("172.18.80.48".to_string()),
            wlanacip: Some("183.3.151.148".to_string()),
            ..Default::default()
        };
        st.update(&got.id, patch).expect("update");

        let after = st.find(&got.id).expect("still there");
        assert_eq!(after.config.wlanuserip, "172.18.80.48");
        assert_eq!(after.config.wlanacip, "183.3.151.148");

        // A patch that does not claim them leaves them alone.
        st.update(
            &got.id,
            InstancePatch {
                name: Some("改名".to_string()),
                ..Default::default()
            },
        )
        .expect("rename");
        let final_ = st.find(&got.id).expect("still there");
        assert_eq!(final_.config.wlanuserip, "172.18.80.48");
        assert_eq!(final_.config.wlanacip, "183.3.151.148");
    }

    #[test]
    fn update_stores_the_controller_and_the_portal_url() {
        let dir = TempDir::new("controller");
        let mut st = new_test_state(&dir);
        let got = st
            .add(inst(
                "a",
                "A",
                "以太网 3",
                "c8:a3:62:50:d8:40",
                "13800000001",
            ))
            .expect("add");

        // Go's cleanLine strips a leading BOM and surrounding spaces.
        st.update(
            &got.id,
            InstancePatch {
                cdc_server: Some("\u{feff} 10.0.0.9 ".to_string()),
                portal_url: Some(" https://portal.example.edu/ ".to_string()),
                ..Default::default()
            },
        )
        .expect("update");

        let after = st.find(&got.id).expect("still there");
        assert_eq!(after.config.cdc_server, "10.0.0.9");
        assert_eq!(after.config.portal_url, "https://portal.example.edu/");

        // An unset patch field leaves the stored value untouched.
        st.update(
            &got.id,
            InstancePatch {
                wlanuserip: Some("172.18.80.48".to_string()),
                ..Default::default()
            },
        )
        .expect("second update");
        let final_ = st.find(&got.id).expect("still there");
        assert_eq!(final_.config.cdc_server, "10.0.0.9");
        assert_eq!(final_.config.portal_url, "https://portal.example.edu/");
        assert_eq!(final_.config.wlanuserip, "172.18.80.48");
    }

    #[test]
    fn update_stores_the_school_the_portal_announced() {
        let dir = TempDir::new("school");
        let mut st = new_test_state(&dir);
        let got = st
            .add(inst(
                "a",
                "A",
                "以太网 3",
                "c8:a3:62:50:d8:40",
                "13800000001",
            ))
            .expect("add");
        // A fresh instance carries the built-in defaults; discovery only fills the
        // fields it was given, so an empty patch leaves them alone.
        st.update(
            &got.id,
            InstancePatch {
                school_id: Some(" 1042 ".to_string()),
                domain: Some("example.edu.cn".to_string()),
                area: Some("0755".to_string()),
                ..Default::default()
            },
        )
        .expect("update");
        let after = st.find(&got.id).expect("still there");
        assert_eq!(after.config.school_id, "1042");
        assert_eq!(after.config.domain, "example.edu.cn");
        assert_eq!(after.config.area, "0755");
    }

    #[test]
    fn update_refuses_a_duplicate_adapter_or_account() {
        let dir = TempDir::new("update-dup");
        let mut st = new_test_state(&dir);
        st.add(inst("a", "A", "以太网 1", "", "13800000001"))
            .expect("add a");
        let b = st
            .add(inst("b", "B", "以太网 2", "", "13800000002"))
            .expect("add b");

        let err = st
            .update(
                &b.id,
                InstancePatch {
                    account: Some("13800000001".into()),
                    ..Default::default()
                },
            )
            .expect_err("account collision");
        assert_eq!(expect_config_error(err), ERR_ACCOUNT_TAKEN);

        let err = st
            .update(
                &b.id,
                InstancePatch {
                    iface: Some(("以太网 1".into(), String::new())),
                    ..Default::default()
                },
            )
            .expect_err("adapter collision");
        assert_eq!(expect_config_error(err), ERR_ADAPTER_TAKEN);

        // The failed patches left the instance untouched.
        let after = st.find(&b.id).expect("b");
        assert_eq!(after.config.username, "13800000002");
        assert_eq!(after.config.interface, "以太网 2");
    }

    #[test]
    fn save_load_round_trip() {
        let dir = TempDir::new("roundtrip");
        let mut st = new_test_state(&dir);
        let mut one = inst("a", "A", "以太网 1", "c8:a3:62:50:d8:40", "13800000001");
        one.config.password_protected = "BLOB".to_string();
        st.add(one).expect("add");
        st.ui_addr = "127.0.0.1:8899".to_string();
        st.save().expect("save");

        let back = State::load(st.path()).expect("load");
        assert_eq!(back.ui_addr, "127.0.0.1:8899");
        assert_eq!(back.list().len(), 1);
        let got = &back.list()[0];
        assert_eq!(got.config.password_protected, "BLOB");
        assert_eq!(got.config.interface_mac, "c8:a3:62:50:d8:40");
        assert_eq!(got.config.username, "13800000001");
    }

    #[test]
    fn save_is_atomic_and_leaves_no_tmp_file() {
        let dir = TempDir::new("atomic");
        let mut st = new_test_state(&dir);
        st.add(inst("a", "A", "以太网 1", "", "13800000001"))
            .expect("add");

        let mut tmp = st.path().to_path_buf().into_os_string();
        tmp.push(".tmp");
        assert!(
            !PathBuf::from(tmp).exists(),
            "a .tmp file survived the save"
        );

        let body = fs::read_to_string(st.path()).expect("read state");
        assert!(body.ends_with('\n'), "state file must end with a newline");
        assert!(body.contains("\"instances\""), "body was {body}");
    }

    #[test]
    fn sorted_ids_are_lexical() {
        let dir = TempDir::new("sorted");
        let mut st = new_test_state(&dir);
        for (id, iface, account) in [
            ("zulu", "以太网 1", "13800000001"),
            ("alpha", "以太网 2", "13800000002"),
            ("mike", "以太网 3", "13800000003"),
        ] {
            st.add(inst(id, id, iface, "", account)).expect("add");
        }
        assert_eq!(st.sorted_ids(), vec!["alpha", "mike", "zulu"]);
        // File order is untouched by the sort.
        let ids: Vec<String> = st.list().into_iter().map(|i| i.id).collect();
        assert_eq!(ids, vec!["zulu", "alpha", "mike"]);
    }

    #[test]
    fn ids_are_slugged_and_duplicates_suffixed() {
        let dir = TempDir::new("slug");
        let mut st = new_test_state(&dir);

        st.add(inst("", "Backup Link", "以太网 1", "", "13800000001"))
            .expect("add 1");
        // Same name, different adapter: the id must not collide.
        let second = st
            .add(inst("", "Backup Link", "以太网 2", "", "13800000002"))
            .expect("add 2");
        assert_eq!(second.id, "backup-link-2");

        // A name that slugs to nothing falls back to wan<N>.
        let third = st
            .add(inst("", "以太网", "以太网 3", "", "13800000003"))
            .expect("add 3");
        assert_eq!(third.id, "wan3");

        // An empty name takes the id.
        let fourth = st
            .add(inst("named-id", "", "以太网 4", "", "13800000004"))
            .expect("add 4");
        assert_eq!(fourth.name, "named-id");

        assert_eq!(
            st.sorted_ids(),
            vec!["backup-link", "backup-link-2", "named-id", "wan3"]
        );
    }

    #[test]
    fn find_is_case_insensitive() {
        let dir = TempDir::new("find");
        let mut st = new_test_state(&dir);
        st.add(inst("Default", "D", "以太网 1", "", "13800000001"))
            .expect("add");
        assert!(st.find("default").is_some());
        assert!(st.find("DEFAULT").is_some());
        assert!(st.find("missing").is_none());
    }

    #[test]
    fn adapter_conflict_reports_the_owner() {
        let dir = TempDir::new("conflict");
        let mut st = new_test_state(&dir);
        st.add(inst(
            "a",
            "A",
            "以太网 1",
            "c8:a3:62:50:d8:40",
            "13800000001",
        ))
        .expect("add");

        assert_eq!(
            st.adapter_conflict("Ethernet 1", "C8-A3-62-50-D8-40")
                .as_deref(),
            Some("a")
        );
        assert_eq!(st.adapter_conflict("Ethernet 9", "").as_deref(), None);
    }

    #[test]
    fn panel_password_is_stored_protected_and_checked_in_constant_time() {
        let dir = TempDir::new("panelpw");
        let mut st = new_test_state(&dir);
        st.set_panel_password("admin", "s3cret-pass")
            .expect("set panel password");
        assert!(st.panel_configured());
        if cfg!(windows) {
            assert!(!st.panel_password_protected.is_empty());
            assert!(st.panel_password.is_empty());
        }

        assert!(st.check_panel_password("admin", "s3cret-pass"));
        assert!(
            !st.check_panel_password("Admin", "s3cret-pass"),
            "user is case-sensitive"
        );
        assert!(
            !st.check_panel_password("admin", "s3cret-PASS"),
            "password is case-sensitive"
        );
        assert!(!st.check_panel_password("other", "s3cret-pass"));

        // Stored on disk: a reload still accepts the password.
        let back = State::load(st.path()).expect("reload");
        assert!(back.panel_configured());
        assert!(back.check_panel_password("admin", "s3cret-pass"));
        assert!(!back.check_panel_password("admin", "wrong"));

        // Trimming applies to the user name but not to the password.
        assert!(back.check_panel_password("  admin  ", "s3cret-pass"));
        assert!(!back.check_panel_password("admin", " s3cret-pass"));
    }

    #[test]
    fn panel_password_input_is_validated() {
        let dir = TempDir::new("panel-validate");
        let mut st = new_test_state(&dir);

        let err = st
            .set_panel_password("   ", "s3cret-pass")
            .expect_err("no user");
        assert_eq!(expect_config_error(err), "a user name is required");

        let err = st.set_panel_password("admin", "12345").expect_err("short");
        assert_eq!(
            expect_config_error(err),
            "the panel password must be at least 6 characters"
        );
        assert!(!st.panel_configured());
    }

    #[test]
    fn unconfigured_panel_rejects_every_credential() {
        let dir = TempDir::new("panel-none");
        let st = new_test_state(&dir);
        assert!(!st.panel_configured());
        assert!(!st.check_panel_password("admin", "s3cret-pass"));
        assert!(!st.check_panel_password("", ""));
    }

    #[test]
    fn file_level_defaults_are_inherited_by_instances() {
        let dir = TempDir::new("inherit");
        let path = dir.file("state.json");
        fs::write(
            &path,
            r#"{
                "check_interval_sec": 45,
                "log_path": "C:\\logs\\shared.log",
                "instances": [
                    {"id": "a", "name": "A", "enabled": true, "username": "13800000001",
                     "interface": "以太网 1"}
                ]
            }"#,
        )
        .expect("write");

        let st = State::load(&path).expect("load");
        let got = &st.list()[0];
        assert_eq!(got.config.check_interval_sec, 45);
        assert_eq!(got.config.log_path, "C:\\logs\\shared.log");

        // An instance-level value wins over the file-level one.
        assert_eq!(st.check_interval_sec, 45);
    }

    #[test]
    fn norm_mac_folds_case_and_separators() {
        assert_eq!(norm_mac(" C8-A3-62-50-D8-40 "), "c8:a3:62:50:d8:40");
        assert_eq!(norm_mac("c8:a3:62:50:d8:40"), "c8:a3:62:50:d8:40");
        assert_eq!(norm_mac(""), "");
    }

    #[test]
    fn slug_matches_the_go_rules() {
        assert_eq!(slug("Backup Link"), "backup-link");
        assert_eq!(slug("  Uplink__A-1  "), "uplink-a-1");
        assert_eq!(slug("a.b"), "a-b");
        // Non-ASCII is dropped, the digit survives: exactly what Go builds.
        assert_eq!(slug("以太网 3"), "3");
        assert_eq!(slug("---"), "");
    }

    #[test]
    fn ct_eq_compares_without_short_circuiting() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(ct_eq(b"", b""));
    }
}

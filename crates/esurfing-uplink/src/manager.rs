//! The manager owns one worker per instance and keeps them in sync with the
//! configuration file. Port of cmd/esurfing-uplink/manager.go.
//!
//! Threading model: the manager itself is immutable behind an `Arc`; the state
//! file, the worker map and the campus-verdict cache each sit behind their own
//! mutex, and worker methods never take more than one lock at a time. `reconcile`
//! is serialised by `reconciling` so the watch loop and a panel request cannot
//! interleave worker creation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use esurfing_uplink_core::cfg::Config;
use esurfing_uplink_core::error::{Error, Result};
use esurfing_uplink_core::netif;
use esurfing_uplink_core::portal;
use esurfing_uplink_core::state::{Instance, InstancePatch, State};
use esurfing_uplink_core::Logger;

use crate::worker::Worker;

/// A one-slot wakeup signal: `notify` bumps a counter, `wait` sleeps until the
/// counter moves past the value the caller saw. This is the Rust spelling of the
/// worker's buffered `wake chan struct{}`.
#[derive(Default)]
pub struct Signal {
    seq: Mutex<u64>,
    cv: Condvar,
}

impl Signal {
    pub fn new() -> Signal {
        Signal::default()
    }

    pub fn mark(&self) -> u64 {
        *self.seq.lock().unwrap()
    }

    pub fn notify(&self) {
        let mut g = self.seq.lock().unwrap();
        *g = g.wrapping_add(1);
        drop(g);
        self.cv.notify_all();
    }

    /// Sleeps up to `dur`; true means the signal fired.
    pub fn wait(&self, seen: u64, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        let mut g = self.seq.lock().unwrap();
        while *g == seen {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, timeout) = self.cv.wait_timeout(g, deadline - now).unwrap();
            g = next;
            if timeout.timed_out() && *g == seen {
                return false;
            }
        }
        true
    }
}

/// A snapshot of the state file: everything the panel and the CLI need to read
/// without holding the manager's lock. `State` itself is not `Clone` (it owns the
/// file lock), so the manager hands out this view instead.
#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // mirrors the state file; the panel reads the fields it needs
pub struct StateView {
    pub ui_addr: String,
    pub check_interval_sec: u64,
    pub log_path: String,
    pub panel_configured: bool,
    pub panel_user: String,
    pub instances: Vec<Instance>,
    pub path: PathBuf,
}

impl StateView {
    pub fn list(&self) -> Vec<Instance> {
        self.instances.clone()
    }

    pub fn find(&self, id: &str) -> Option<Instance> {
        self.instances
            .iter()
            .find(|i| i.id.eq_ignore_ascii_case(id))
            .cloned()
    }

    /// The panel address: the configured one, else the vendor default.
    pub fn panel_addr(&self) -> String {
        if self.ui_addr.trim().is_empty() {
            "0.0.0.0:8765".to_string()
        } else {
            self.ui_addr.clone()
        }
    }
}

pub struct Manager {
    pub path: String,
    pub log: Logger,
    pub started: Instant,
    inner: Mutex<Inner>,
    stop: AtomicBool,
    stopped: Signal,
    campus: Mutex<CampusCache>,
    reconciling: Mutex<()>,
}

struct Inner {
    st: State,
    workers: HashMap<String, Arc<Worker>>,
    keep_sessions: bool,
}

#[derive(Default)]
struct CampusCache {
    verdicts: HashMap<String, (portal::Verdict, Instant)>,
    reference: String,
    check_url: String,
}

const CAMPUS_VERDICT_TTL: Duration = Duration::from_secs(10);

impl Manager {
    pub fn new(path: String, log: Logger) -> Result<Manager> {
        let p = PathBuf::from(&path);
        let st = match State::load(&p) {
            Ok(st) => st,
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => State::new(p.clone()),
            Err(e) => return Err(e),
        };
        Ok(Manager {
            path,
            log,
            started: Instant::now(),
            inner: Mutex::new(Inner {
                st,
                workers: HashMap::new(),
                keep_sessions: false,
            }),
            stop: AtomicBool::new(false),
            stopped: Signal::new(),
            campus: Mutex::new(CampusCache::default()),
            reconciling: Mutex::new(()),
        })
    }

    pub fn set_keep_sessions(&self, v: bool) {
        self.inner.lock().unwrap().keep_sessions = v;
    }

    pub fn state(&self) -> StateView {
        let g = self.inner.lock().unwrap();
        StateView {
            ui_addr: g.st.ui_addr.clone(),
            check_interval_sec: g.st.check_interval_sec,
            log_path: g.st.log_path.clone(),
            panel_configured: g.st.panel_configured(),
            panel_user: g.st.panel_user.clone(),
            instances: g.st.list(),
            path: g.st.path().to_path_buf(),
        }
    }

    pub fn ui_addr(&self) -> String {
        self.state().panel_addr()
    }

    /// The log file the daemon writes: the configured one when set, else the
    /// state file's own directory (`esurfing-uplink.log`), else the machine default.
    pub fn log_path_for(&self) -> String {
        let st = self.state();
        if !st.log_path.is_empty() {
            return st.log_path;
        }
        let parent = st
            .path
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if !parent.is_empty() && parent != "." {
            return std::path::Path::new(&parent)
                .join("esurfing-uplink.log")
                .to_string_lossy()
                .to_string();
        }
        esurfing_uplink_core::cfg::default_log_path()
            .to_string_lossy()
            .to_string()
    }

    #[allow(dead_code)] // kept alongside log_path_for for callers that spell it the Go way
    pub fn log_path(&self) -> String {
        self.log_path_for()
    }

    pub fn panel_configured(&self) -> bool {
        self.inner.lock().unwrap().st.panel_configured()
    }

    pub fn panel_user(&self) -> String {
        self.inner.lock().unwrap().st.panel_user.clone()
    }

    pub fn check_panel_password(&self, user: &str, plain: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .st
            .check_panel_password(user, plain)
    }

    /// Store new panel credentials and persist them. Go: `State.SetPanelPassword`
    /// followed by `Save`.
    pub fn set_panel_password(&self, user: &str, plain: &str) -> Result<()> {
        let mut g = self.inner.lock().unwrap();
        g.st.set_panel_password(user, plain)?;
        g.st.save()
    }

    pub fn workers(&self) -> Vec<Arc<Worker>> {
        self.inner
            .lock()
            .unwrap()
            .workers
            .values()
            .cloned()
            .collect()
    }

    pub fn worker(&self, id: &str) -> Option<Arc<Worker>> {
        self.inner.lock().unwrap().workers.get(id).cloned()
    }

    pub fn logf(&self, id: Option<&str>, msg: &str) {
        match id {
            Some(i) if !i.is_empty() => (self.log)(&format!("[{i}] {msg}")),
            _ => (self.log)(msg),
        }
    }

    pub fn check_interval(&self) -> Duration {
        let n = self.inner.lock().unwrap().st.check_interval_sec;
        Duration::from_secs(if n == 0 { 20 } else { n })
    }

    #[allow(dead_code)]
    pub fn session_count(&self) -> usize {
        self.workers().iter().filter(|w| w.has_session()).count()
    }

    #[allow(dead_code)]
    fn persist(&self) -> Result<()> {
        self.inner.lock().unwrap().st.save()
    }

    /// `state.Add` + save + reconcile. Returns the id the state file assigned.
    pub fn add_instance(self: &Arc<Self>, in_: Instance) -> Result<String> {
        let added = {
            let mut g = self.inner.lock().unwrap();
            let added = g.st.add(in_)?;
            g.st.save()?;
            added
        };
        self.reconcile();
        Ok(added.id)
    }

    pub fn update_instance(self: &Arc<Self>, id: &str, patch: InstancePatch) -> Result<()> {
        {
            let mut g = self.inner.lock().unwrap();
            g.st.update(id, patch)?;
            g.st.save()?;
        }
        self.reconcile();
        Ok(())
    }

    pub fn remove_instance(self: &Arc<Self>, id: &str) -> Result<()> {
        {
            let mut g = self.inner.lock().unwrap();
            g.st.remove(id)?;
            g.st.save()?;
        }
        self.reconcile();
        Ok(())
    }

    /// Starts workers for new instances, stops removed ones, and applies edits to
    /// the ones that stayed.
    pub fn reconcile(self: &Arc<Self>) {
        let _serial = self.reconciling.lock().unwrap();
        let list = self.state().list();
        let want: HashMap<String, Instance> = list.into_iter().map(|i| (i.id.clone(), i)).collect();
        let existing = self.workers();

        for w in &existing {
            if !want.contains_key(&w.id) {
                self.logf(Some(&w.id), "instance removed; stopping its worker");
                w.close();
                self.inner.lock().unwrap().workers.remove(&w.id);
            }
        }

        for (id, in_) in want {
            if let Some(w) = existing.iter().find(|w| w.id == id) {
                // Compare the whole config: an edit to cdc_server, wlanacip or the
                // probe list matters as much as a new password, and a field-by-field
                // list silently ignored it (a test config once kept talking to the
                // real portal this way).
                let changed = config_changed(&w.config(), &in_.config);
                if changed {
                    w.set_config(in_.config.clone());
                }
                let was_enabled = w.is_enabled();
                w.set_enabled(in_.enabled);
                if changed {
                    w.logf("instance settings changed; re-authenticating");
                    w.reload_after_config_change();
                } else if in_.enabled && !was_enabled {
                    w.set_paused(false);
                    w.kick();
                }
                continue;
            }
            let w = Worker::new(Arc::clone(self), in_.clone());
            self.inner
                .lock()
                .unwrap()
                .workers
                .insert(id.clone(), Arc::clone(&w));
            self.logf(
                Some(&id),
                &format!("instance started ({})", display_iface(&in_)),
            );
            let runner = Arc::clone(&w);
            std::thread::Builder::new()
                .name(format!("worker-{id}"))
                .spawn(move || runner.loop_())
                .ok();
        }
    }

    /// Blocks until `stop()` is called; mirrors `m.watch(ctx)`.
    pub fn watch(self: &Arc<Self>) {
        self.reconcile();
        let mut modtime = modified(&self.path);
        loop {
            let seen = self.stopped.mark();
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            // A two second poll, woken early when stop() is called.
            if self.stopped.wait(seen, Duration::from_secs(2)) {
                break;
            }
            let now = modified(&self.path);
            let newer = match (now, modtime) {
                (Some(n), Some(m)) => n > m,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if !newer {
                continue;
            }
            modtime = now;
            match State::load(std::path::Path::new(&self.path)) {
                Ok(fresh) => {
                    self.inner.lock().unwrap().st = fresh;
                    self.reconcile();
                }
                Err(e) => self.logf(None, &format!("configuration reload failed: {e}")),
            }
        }
        let keep = self.inner.lock().unwrap().keep_sessions;
        self.shutdown(keep);
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stopped.notify();
    }

    /// Asks the daemon to shut down, reporting whether this call was the one
    /// that armed the stop. The panel maps `false` onto its 409 answer: the
    /// daemon is already going away, so it cannot stop itself "from here".
    pub fn request_stop(&self) -> bool {
        if self.stop.load(Ordering::SeqCst) {
            return false;
        }
        self.stop();
        true
    }

    #[allow(dead_code)]
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Ends every session this process holds before the workers stop. A graceful
    /// exit has to tell the gateway the session is over: our client never sends a
    /// term on its own, so a killed daemon leaves the terminal bound until the
    /// gateway times the session out (about three minutes).
    pub fn shutdown(&self, keep_sessions: bool) {
        let ws = self.workers();
        if !keep_sessions {
            let (ended, failed) = self.terminate_workers(&ws, Duration::from_secs(8));
            if ended + failed > 0 {
                self.logf(
                    None,
                    &format!("exit: ended {ended} session(s); {failed} could not be ended"),
                );
            }
        }
        for w in ws {
            self.logf(Some(&w.id), "stopping");
            w.close();
        }
    }

    fn terminate_workers(&self, ws: &[Arc<Worker>], timeout: Duration) -> (usize, usize) {
        if ws.is_empty() {
            return (0, 0);
        }
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        for w in ws {
            let w = Arc::clone(w);
            let tx = tx.clone();
            std::thread::spawn(move || {
                let ok = match w.terminate_for_shutdown() {
                    Ok(ok) => ok,
                    Err(e) if w.is_no_own_session(&e) => false,
                    Err(e) => {
                        w.logf(&format!("could not end the session on exit: {e}"));
                        false
                    }
                };
                let _ = tx.send(ok);
            });
        }
        drop(tx);
        let deadline = Instant::now() + timeout;
        let (mut ended, mut failed) = (0, 0);
        for i in 0..ws.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(true) => ended += 1,
                Ok(false) => failed += 1,
                Err(_) => {
                    failed += ws.len() - i;
                    break;
                }
            }
        }
        (ended, failed)
    }

    /// The panel's `/api/state` document.
    pub fn snapshot(&self) -> serde_json::Value {
        let st = self.state();
        // State-file order, every instance: a worker that has not started yet
        // (or was replaced mid-reconcile) still has to appear, as an idle view.
        let mut views: Vec<serde_json::Value> = Vec::with_capacity(st.instances.len());
        for in_ in st.instances.iter() {
            match self.worker(&in_.id) {
                Some(w) => views.push(w.view()),
                None => views.push(Worker::idle_view(in_)),
            }
        }
        let adapters = self.adapter_views();
        let (mut down, mut up, mut online) = (0u64, 0u64, 0usize);
        for v in &views {
            down += v
                .pointer("/speed/rx_bps")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            up += v
                .pointer("/speed/tx_bps")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            if v.get("online").and_then(|x| x.as_bool()).unwrap_or(false) {
                online += 1;
            }
        }
        serde_json::json!({
            "version": crate::cli::VERSION,
            "build": crate::cli::BUILD_STAMP,
            "uptime_sec": self.started.elapsed().as_secs(),
            "host": hostname(),
            "instances": views,
            "adapters": adapters,
            "totals": {
                "down_bps": down,
                "up_bps": up,
                "instances": st.instances.len(),
                "online": online,
            },
            "log_path": self.log_path_for(),
        })
    }

    /// Lists the machine's adapters, marking the ones already bound.
    pub fn adapter_views(&self) -> Vec<serde_json::Value> {
        let ifaces = match netif::list() {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };
        let st = self.state();
        let mut out = Vec::with_capacity(ifaces.len());
        for ifc in ifaces {
            let owner = st
                .instances
                .iter()
                .find(|in_| pin_matches(&ifc, in_))
                .map(|in_| in_.id.clone())
                .unwrap_or_default();
            let v = self.campus_verdict(&ifc);
            out.push(serde_json::json!({
                "name": ifc.interface,
                "ipv4": ifc.ipv4,
                "mac": ifc.mac,
                "campus": v.value(),
                "campus_known": v.known,
                "campus_reachable": v.reachable,
                "campus_source": v.source,
                "bound_to": owner,
                "usable": owner.is_empty(),
            }));
        }
        out
    }

    /// The address the campus subnet is derived from: the terminal address any
    /// instance has configured or learned.
    pub fn campus_ref(&self) -> String {
        for in_ in self.state().list() {
            if !in_.config.wlanuserip.is_empty() {
                return in_.config.wlanuserip;
            }
        }
        String::new()
    }

    /// The probe list for a campus verdict: the controller this machine signs in
    /// to first, the two known Guangdong controllers otherwise.
    pub fn campus_hosts(&self) -> Vec<String> {
        for in_ in self.state().list() {
            if !in_.config.cdc_server.is_empty() {
                return portal::campus_hosts(&in_.config.cdc_server);
            }
        }
        portal::campus_hosts("")
    }

    /// The redirect probe address: an instance override wins, then the vendor default.
    pub fn campus_check_url(&self) -> String {
        for in_ in self.state().list() {
            let v = in_.config.check_net_url.trim();
            if !v.is_empty() {
                return v.to_string();
            }
        }
        portal::DEFAULT_CHECK_URL.to_string()
    }

    /// `CampusVerdictWithRedirect` with a short cache: `/api/state` is polled every
    /// second and probing three controllers per adapter per poll would be rude.
    pub fn campus_verdict(&self, ifc: &netif::Info) -> portal::Verdict {
        let reference = self.campus_ref();
        let check_url = self.campus_check_url();
        let now = Instant::now();
        {
            let mut c = self.campus.lock().unwrap();
            if c.reference != reference || c.check_url != check_url {
                c.reference = reference.clone();
                c.check_url = check_url.clone();
                c.verdicts.clear();
            }
            if let Some((v, at)) = c.verdicts.get(&ifc.interface) {
                if now.saturating_duration_since(*at) < CAMPUS_VERDICT_TTL {
                    return v.clone();
                }
            }
        }
        let hosts = self.campus_hosts();
        let (v, redir) = portal::campus_verdict_with_redirect(
            ifc,
            &reference,
            &hosts,
            &check_url,
            Duration::from_millis(1200),
        );
        self.campus
            .lock()
            .unwrap()
            .verdicts
            .insert(ifc.interface.clone(), (v.clone(), now));
        if redir.known() {
            self.learn_terminal_for_adapter(ifc, &redir.wlan_user_ip, &redir.wlan_ac_ip);
        }
        v
    }

    /// Stores terminal addresses the redirect probe recovered onto every instance
    /// pinned to that adapter.
    pub fn learn_terminal_for_adapter(&self, ifc: &netif::Info, user_ip: &str, acip: &str) {
        if user_ip.is_empty() && acip.is_empty() {
            return;
        }
        for in_ in self.state().list() {
            if !pin_matches(ifc, &in_) {
                continue;
            }
            self.learn_terminal(&in_.id, user_ip, acip);
        }
    }

    /// Stores the addresses discovery worked out. Without it the campus verdict
    /// depends on the vendor ini for ever, which only Windows has.
    pub fn learn_terminal(&self, id: &str, user_ip: &str, acip: &str) {
        let (user_ip, acip) = (user_ip.trim(), acip.trim());
        if user_ip.is_empty() && acip.is_empty() {
            return;
        }
        let Some(in_) = self.state().find(id) else {
            return;
        };
        let mut patch = InstancePatch::default();
        if !user_ip.is_empty() && in_.config.wlanuserip != user_ip {
            patch.wlanuserip = Some(user_ip.to_string());
        }
        if !acip.is_empty() && in_.config.wlanacip != acip {
            patch.wlanacip = Some(acip.to_string());
        }
        if patch.wlanuserip.is_none() && patch.wlanacip.is_none() {
            return;
        }
        let res = (|| -> Result<()> {
            let mut g = self.inner.lock().unwrap();
            g.st.update(id, patch)?;
            g.st.save()
        })();
        match res {
            Err(e) => self.logf(
                Some(id),
                &format!("could not store the discovered terminal addresses: {e}"),
            ),
            Ok(()) => self.logf(
                Some(id),
                &format!("stored terminal addresses wlanuserip={user_ip} wlanacip={acip}"),
            ),
        }
    }

    /// Stores the school the portal announced in its redirect. Only empty fields
    /// are filled: a configured school always wins, so a shared config file is not
    /// rewritten under someone else's portal.
    pub fn learn_school(&self, id: &str, school_id: &str, domain: &str, area: &str) {
        let (school_id, domain, area) = (school_id.trim(), domain.trim(), area.trim());
        if school_id.is_empty() || domain.is_empty() || area.is_empty() {
            return;
        }
        let Some(in_) = self.state().find(id) else {
            return;
        };
        let mut patch = InstancePatch::default();
        if in_.config.school_id.trim().is_empty() {
            patch.school_id = Some(school_id.to_string());
        }
        if in_.config.domain.trim().is_empty() {
            patch.domain = Some(domain.to_string());
        }
        if in_.config.area.trim().is_empty() {
            patch.area = Some(area.to_string());
        }
        if patch.school_id.is_none() && patch.domain.is_none() && patch.area.is_none() {
            return;
        }
        let res = (|| -> Result<()> {
            let mut g = self.inner.lock().unwrap();
            g.st.update(id, patch)?;
            g.st.save()
        })();
        match res {
            Err(e) => self.logf(
                Some(id),
                &format!("could not store the school the portal announced: {e}"),
            ),
            Ok(()) => self.logf(
                Some(id),
                &format!(
                    "stored the school the portal announced (school_id={school_id} domain={domain} area={area})"
                ),
            ),
        }
    }
}

fn modified(path: &str) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default()
}

fn pin_matches(ifc: &netif::Info, in_: &Instance) -> bool {
    portal::pin(ifc, &in_.config.interface, &in_.config.interface_mac)
}

pub fn display_iface(in_: &Instance) -> String {
    if !in_.config.interface.is_empty() {
        return in_.config.interface.clone();
    }
    in_.config.interface_mac.clone()
}

/// Shared config equality test used by `reconcile`. Go compares the whole
/// `cfg.Config` with reflect.DeepEqual; `Config` is compared through its JSON
/// shape here so that every field — cdc_server, wlanacip and the probe list
/// included — counts as a change, not just the password.
pub fn config_changed(a: &Config, b: &Config) -> bool {
    match (serde_json::to_value(a), serde_json::to_value(b)) {
        (Ok(x), Ok(y)) => x != y,
        _ => true,
    }
}

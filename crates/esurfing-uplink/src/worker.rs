//! One worker per instance: it holds the adapter pin, the CDC session and the
//! keepalive thread. Port of the `worker` type in cmd/esurfing-uplink/manager.go.
//!
//! Threading: the worker state sits behind one mutex. The `CdcClient` of the
//! current session is shared with its own keepalive thread through a second
//! mutex that no other code path takes while a new client is being built, so a
//! re-login never waits for a sleeping keepalive.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use esurfing_uplink_core::cfg::Config;
use esurfing_uplink_core::error::{Error, Result};
use esurfing_uplink_core::netif;
use esurfing_uplink_core::netspeed::Sampler;
use esurfing_uplink_core::portal::{self, CdcClient, NetParams, Uplink};
use esurfing_uplink_core::state::Instance;

use crate::manager::{Manager, Signal};
use crate::support;

/// The Go sentinel `errNoOwnSession`, verbatim: the panel and the CLI print it.
pub const ERR_NO_OWN_SESSION: &str = "this client has no session of its own to end; the gateway still holds one for this terminal and it expires about three minutes after the other client stopped";

/// How long the loop waits before it tries to sign in again after a keepalive
/// died on its own, and the minimum spacing between two attempts.
const MIN_RELOGIN_GAP: Duration = Duration::from_secs(15);

/// `Error-Code 102` only says "this terminal already has a session". Whether that
/// session is usable is the link's business, so the panel gets one of these two
/// sentences when it is not.
pub const ALREADY_ONLINE_OFFLINE: &str = "the portal refused this account although the internet is not reachable: the gateway still has this terminal bound to another account and answers that before it looks at a password; the account that holds the terminal signs in at once, and otherwise the binding expires about three minutes after the previous session stopped";

/// The same sentence with the account that still holds the terminal named.
pub const ALREADY_ONLINE_OFFLINE_BOUND: &str = "the portal refused this account although the internet is not reachable: the gateway still has this terminal bound to {}, the account from before the last edit, and answers that before it looks at a password; that account signs in at once, and otherwise the binding expires about three minutes after the previous session stopped";
pub const SESSION_PROBE_LOST: &str = "the internet is not reachable although this client still holds a session; the gateway may have ended it";

/// How many probes in a row may fail before a session of our own is questioned.
const PROBE_FAIL_LIMIT: u32 = 3;

/// A 102 may be read as "online" only when the link answers. The portal says
/// nothing about whether the session is ours, so the probe decides.
fn already_online_verdict(internet: bool, prev_account: &str) -> (bool, Option<String>) {
    if internet {
        return (true, None);
    }
    let prev = prev_account.trim();
    if prev.is_empty() {
        (false, Some(ALREADY_ONLINE_OFFLINE.to_string()))
    } else {
        (
            false,
            Some(ALREADY_ONLINE_OFFLINE_BOUND.replace("{}", &support::mask_account(prev))),
        )
    }
}

/// A session of our own whose probes keep failing is worth reporting; the
/// keepalive still owns it, so this never drops the session by itself.
fn probe_verdict(fails: u32) -> Option<String> {
    if fails >= PROBE_FAIL_LIMIT {
        Some(SESSION_PROBE_LOST.to_string())
    } else {
        None
    }
}

/// The Go monitor samples once a second and keeps the last minute of history,
/// which is what the panel's sparkline draws.
const SPEED_INTERVAL: Duration = Duration::from_secs(1);
const SPEED_HISTORY: usize = 60;

pub struct Worker {
    pub id: String,
    pub name: String,
    pub mgr: Arc<Manager>,
    inner: Mutex<W>,
    wake: Signal,
    stop: AtomicBool,
}

struct W {
    icfg: Config,
    paused: bool,
    enabled: bool,
    campus: Option<bool>,
    campus_known: bool,
    campus_reach: bool,
    internet: bool,
    internet_at: Option<Instant>,
    uplink: Option<Uplink>,
    last_attempt: Option<Instant>,
    logged_in: bool,
    gateway: bool,
    last_ok: Option<String>,
    last_err: String,
    /// The account this instance used before the last edit: the gateway keeps
    /// the terminal bound to it, and the 102 we then get names it for the user.
    prev_account: String,
    algo: String,
    keep_every: u64,
    adapter_ok: bool,
    last_link_note: String,
    acip_hinted: bool,
    /// Probes that failed in a row while a session of ours is open.
    probe_fails: u32,
    cdc: Option<Arc<Mutex<CdcClient>>>,
    ticket: String,
    keep_stop: Option<Arc<AtomicBool>>,
    /// Set while the sampler thread for `speed_iface` runs.
    speed_stop: Option<Arc<AtomicBool>>,
    speed_iface: String,
    speed_sample: Option<esurfing_uplink_core::netspeed::Sample>,
    /// Wall-clock time of the last sample: the panel shows it as "采样于 …",
    /// and the Go snapshot formats its own sample time the same way.
    speed_wall: Option<esurfing_uplink_core::clock::Stamp>,
    speed_link: esurfing_uplink_core::netspeed::Sample,
    speed_totals: esurfing_uplink_core::netspeed::Sample,
    speed_hist: Vec<(u64, u64)>,
}

impl Worker {
    pub fn new(mgr: Arc<Manager>, in_: Instance) -> Arc<Worker> {
        let name = if in_.name.is_empty() {
            in_.config.username.clone()
        } else {
            in_.name.clone()
        };
        Arc::new(Worker {
            id: in_.id.clone(),
            name,
            mgr,
            inner: Mutex::new(W {
                icfg: in_.config,
                paused: false,
                enabled: in_.enabled,
                campus: None,
                campus_known: false,
                campus_reach: false,
                internet: false,
                internet_at: None,
                uplink: None,
                last_attempt: None,
                logged_in: false,
                gateway: false,
                last_ok: None,
                last_err: String::new(),
                prev_account: String::new(),
                algo: String::new(),
                keep_every: 0,
                adapter_ok: true,
                last_link_note: String::new(),
                acip_hinted: false,
                probe_fails: 0,
                cdc: None,
                ticket: String::new(),
                keep_stop: None,
                speed_stop: None,
                speed_iface: String::new(),
                speed_sample: None,
                speed_wall: None,
                speed_link: esurfing_uplink_core::netspeed::Sample::default(),
                speed_totals: esurfing_uplink_core::netspeed::Sample::default(),
                speed_hist: Vec::new(),
            }),
            wake: Signal::new(),
            stop: AtomicBool::new(false),
        })
    }

    // ---- small accessors -------------------------------------------------

    pub fn is_enabled(&self) -> bool {
        self.inner.lock().unwrap().enabled
    }

    pub fn set_enabled(&self, v: bool) {
        self.inner.lock().unwrap().enabled = v;
    }

    pub fn set_paused(&self, v: bool) {
        let changed = {
            let mut g = self.inner.lock().unwrap();
            if g.paused == v {
                return;
            }
            g.paused = v;
            if v {
                g.logged_in = false;
                g.gateway = false;
            }
            true
        };
        if v {
            self.drop_session();
        }
        if changed {
            self.logf(if v {
                "automatic login paused"
            } else {
                "automatic login resumed"
            });
        }
    }

    pub fn kick(&self) {
        self.wake.notify();
    }

    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.notify();
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn config(&self) -> Config {
        self.inner.lock().unwrap().icfg.clone()
    }

    pub fn set_config(&self, c: Config) {
        let mut g = self.inner.lock().unwrap();
        if g.icfg.username != c.username {
            // The 102 that follows names this account, so keep it.
            g.prev_account = g.icfg.username.clone();
        }
        g.icfg = c;
    }

    #[allow(dead_code)] // part of the worker surface the panel may query
    pub fn has_session(&self) -> bool {
        let g = self.inner.lock().unwrap();
        !g.ticket.is_empty() || g.logged_in
    }

    pub fn is_no_own_session(&self, e: &Error) -> bool {
        e.to_string() == ERR_NO_OWN_SESSION
    }

    /// The account this instance used before the last edit, or "" if none.
    fn previous_account(&self) -> String {
        self.inner.lock().unwrap().prev_account.clone()
    }

    pub fn logf(&self, msg: &str) {
        self.mgr.logf(Some(&self.id), msg);
    }

    // ---- state transitions ----------------------------------------------

    fn set_online(&self, v: bool) {
        let mut g = self.inner.lock().unwrap();
        g.logged_in = v;
        g.gateway = false;
    }

    fn set_gateway(&self, v: bool) {
        let mut g = self.inner.lock().unwrap();
        g.gateway = v;
        if v {
            g.probe_fails = 0;
            g.logged_in = false;
        }
    }

    fn note(&self, err: Option<&Error>) {
        let mut g = self.inner.lock().unwrap();
        match err {
            None => {
                g.last_ok = Some(now_stamp());
                g.last_err.clear();
            }
            Some(e) => g.last_err = support::first_line(&e.to_string()),
        }
    }

    /// The online arm's bookkeeping: one probe, three chances before the panel
    /// hears about it, and a recovery line when the link comes back.
    fn note_probe(&self, ok: bool) {
        if ok {
            let recovered = {
                let mut g = self.inner.lock().unwrap();
                g.probe_fails = 0;
                let recovered = g.last_err == SESSION_PROBE_LOST;
                if recovered {
                    g.last_err.clear();
                }
                recovered
            };
            if recovered {
                self.logf("the internet is reachable again");
            }
            return;
        }
        let (fails, verdict, lost_gateway) = {
            let mut g = self.inner.lock().unwrap();
            g.probe_fails = g.probe_fails.saturating_add(1);
            // A 102 session has no local keepalive thread to wake us when
            // the gateway drops it. Recheck by logging in after three misses.
            let lost_gateway = g.gateway && g.probe_fails >= PROBE_FAIL_LIMIT;
            if lost_gateway {
                g.gateway = false;
                g.last_link_note.clear();
            }
            (g.probe_fails, probe_verdict(g.probe_fails), lost_gateway)
        };
        if lost_gateway {
            self.logf("the gateway session failed three probes; retrying login on this adapter");
            return;
        }
        if fails == 1 {
            self.logf("the reachability probe failed; keeping the session");
        }
        if let Some(text) = verdict {
            let changed = {
                let mut g = self.inner.lock().unwrap();
                let changed = g.last_err != text;
                g.last_err = text;
                changed
            };
            if changed {
                self.logf("the internet is not reachable; the session is still open");
            }
        }
    }

    fn set_campus(&self, campus: bool, internet: bool) {
        let mut g = self.inner.lock().unwrap();
        g.campus = Some(campus);
        g.campus_known = true;
        g.campus_reach = campus;
        g.internet = internet;
    }

    fn set_campus_verdict(&self, v: &portal::Verdict, internet: bool) {
        let mut g = self.inner.lock().unwrap();
        g.campus = Some(v.campus);
        g.campus_known = v.known;
        g.campus_reach = v.reachable;
        g.internet = internet;
    }

    fn set_adapter_ok(&self, ok: bool) {
        let changed = {
            let mut g = self.inner.lock().unwrap();
            if g.adapter_ok == ok {
                return;
            }
            g.adapter_ok = ok;
            true
        };
        if changed {
            self.logf(if ok {
                "the locked adapter is back"
            } else {
                "the locked adapter is offline; waiting for it to come back"
            });
        }
    }

    fn drop_session(&self) {
        let mut g = self.inner.lock().unwrap();
        if let Some(f) = g.keep_stop.take() {
            f.store(true, Ordering::SeqCst);
        }
        g.cdc = None;
        g.ticket.clear();
    }

    /// Applies a configuration edit to a live worker: the old session belongs to
    /// the old settings, so end it and sign in again.
    pub fn reload_after_config_change(&self) {
        let (cdc, ticket) = {
            let mut g = self.inner.lock().unwrap();
            if let Some(f) = g.keep_stop.take() {
                f.store(true, Ordering::SeqCst);
            }
            let old = (g.cdc.take(), std::mem::take(&mut g.ticket));
            g.logged_in = false;
            g.gateway = false;
            g.internet_at = None;
            g.last_attempt = None;
            old
        };
        let (Some(cdc), false) = (cdc, ticket.is_empty()) else {
            self.logf("no session of our own was open; signing in with the new settings");
            self.kick();
            return;
        };
        // The watch goroutine must not block on the portal, so end the old
        // session in the background; the login itself is spaced out by the
        // loop, not by this call. Ending it matters: a portal that still holds
        // the previous account's session answers a new account with 102 and
        // never checks the credentials, so the user never learns the account
        // is wrong. With the old session gone the portal returns 140100.
        let mgr = self.mgr.clone();
        let id = self.id.clone();
        std::thread::spawn(move || {
            let ended = match cdc.lock() {
                Ok(mut c) => c.term(&ticket),
                Err(_) => Err(Error::msg("the portal session lock was poisoned")),
            };
            match ended {
                Ok(()) => mgr.logf(
                    Some(&id),
                    "ended the old session; signing in again with the new settings",
                ),
                Err(e) => mgr.logf(Some(&id), &format!("could not end the old session: {e}")),
            }
        });
        self.kick();
    }

    /// Ends the session this client opened, and pauses automatic login.
    ///
    /// `Ok(true)` means a session of ours was terminated; `Ok(false)` means
    /// there was nothing of ours to end but the instance is now paused anyway.
    /// The "no session of our own" case is an error, as in Go, because the
    /// operator needs to read the explanation rather than a silent success.
    pub fn logout(&self) -> Result<bool> {
        let (cdc, ticket) = {
            let g = self.inner.lock().unwrap();
            (g.cdc.clone(), g.ticket.clone())
        };
        if ticket.is_empty() && cdc.is_none() {
            self.set_paused(true);
            return Err(Error::Msg(ERR_NO_OWN_SESSION.to_string()));
        }
        self.drop_session();
        self.set_paused(true);
        match cdc {
            Some(cdc) => {
                let r = cdc.lock().map(|mut c| c.term(&ticket)).unwrap_or(Ok(()));
                if r.is_ok() {
                    self.logf("ended the session this client had open");
                    Ok(true)
                } else {
                    r.map(|_| true)
                }
            }
            None => Ok(false),
        }
    }

    /// The "other client owns this terminal" escape hatch: discover the portal
    /// from scratch and send a term for the empty ticket.
    pub fn force_logout(&self) -> Result<()> {
        let cfg = self.config();
        let ni = support::campus_link(&cfg)?;
        let local_ip = if cfg.wlanuserip.is_empty() {
            ni.ipv4.clone()
        } else {
            cfg.wlanuserip.clone()
        };
        let np = Uplink::from(&ni).discover_portal(
            &local_ip,
            &cfg.wlanacip,
            &cfg.portal_url,
            &cfg.cdc_server,
            &cfg.probe_urls,
        )?;
        let mut cdc = self.new_client(&cfg, &ni, &np);
        cdc.handshake()?;
        cdc.term("")
    }

    pub fn terminate_for_shutdown(&self) -> Result<bool> {
        let (cdc, ticket, keep_stop) = {
            let g = self.inner.lock().unwrap();
            (g.cdc.clone(), g.ticket.clone(), g.keep_stop.clone())
        };
        if ticket.is_empty() {
            return Err(Error::Msg(ERR_NO_OWN_SESSION.to_string()));
        }
        let Some(cdc) = cdc else {
            return Err(Error::Msg(ERR_NO_OWN_SESSION.to_string()));
        };
        // The keepalive thread holds the client for as long as it beats, so ask
        // it to leave first: a term that only gets the lock after the eight
        // second shutdown budget is the same as no term at all, and the gateway
        // then keeps this terminal for another three minutes.
        if let Some(flag) = keep_stop {
            flag.store(true, Ordering::SeqCst);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match cdc.try_lock() {
                Ok(mut c) => return c.term(&ticket).map(|_| true),
                Err(std::sync::TryLockError::Poisoned(p)) => {
                    return p.into_inner().term(&ticket).map(|_| true)
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(Error::Msg(
                            "the keepalive still holds the client; the session outlives this exit"
                                .to_string(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }

    // ---- probing ---------------------------------------------------------

    fn probe_gap(&self) -> Duration {
        let n = self.inner.lock().unwrap().icfg.probe_interval_sec;
        Duration::from_secs(if n < 2 { 10 } else { n })
    }

    fn probe_internet(&self, force: bool) -> bool {
        let (uplink, urls, last) = {
            let g = self.inner.lock().unwrap();
            (g.uplink.clone(), g.icfg.probe_urls.clone(), g.internet_at)
        };
        let gap = self.probe_gap();
        if !force {
            if let Some(at) = last {
                if at.elapsed() < gap {
                    return self.inner.lock().unwrap().internet;
                }
            }
        }
        // A missing adapter must not borrow another WAN's connectivity.
        let ok = uplink.as_ref().is_some_and(|link| link.online(&urls));
        let mut g = self.inner.lock().unwrap();
        if g.uplink != uplink {
            return g.internet;
        }
        g.internet = ok;
        g.internet_at = Some(Instant::now());
        ok
    }

    fn watch_delay(&self, interval: Duration) -> Duration {
        let probe_gap = self.probe_gap();
        if self.is_online() {
            let triple = interval * 3;
            if triple < probe_gap {
                triple
            } else {
                probe_gap
            }
        } else {
            let five = Duration::from_secs(5);
            if five < interval {
                five
            } else {
                interval
            }
        }
    }

    fn is_online(&self) -> bool {
        let g = self.inner.lock().unwrap();
        g.logged_in || g.gateway
    }

    fn nap(&self, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        let seen = self.wake.mark();
        loop {
            if self.stopped() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let left = deadline - now;
            let slice = if left > Duration::from_millis(250) {
                Duration::from_millis(250)
            } else {
                left
            };
            if self.wake.wait(seen, slice) {
                return true;
            }
        }
    }

    /// Starts the throughput monitor for `iface`, the way the Go build's
    /// netspeed.Start does: one baseline read now, then one read per second on a
    /// thread of its own, so the totals and the history keep filling while
    /// nobody is watching the panel.
    fn ensure_speed(self: &Arc<Self>, iface: &str) {
        let stop = {
            let mut g = self.inner.lock().unwrap();
            if g.speed_stop.is_some() && g.speed_iface == iface {
                return;
            }
            if let Some(old) = g.speed_stop.take() {
                old.store(true, Ordering::Relaxed);
            }
            g.speed_iface = iface.to_string();
            g.speed_sample = None;
            g.speed_wall = None;
            g.speed_link = esurfing_uplink_core::netspeed::Sample::default();
            g.speed_totals = esurfing_uplink_core::netspeed::Sample::default();
            g.speed_hist.clear();
            let stop = Arc::new(AtomicBool::new(false));
            g.speed_stop = Some(Arc::clone(&stop));
            stop
        };
        let me = Arc::clone(self);
        let iface = iface.to_string();
        let _ = std::thread::Builder::new()
            .name(format!("speed-{}", self.id))
            .spawn(move || {
                let mut sampler = Sampler::new();
                // The baseline marks where the totals start, and it already
                // knows the negotiated link speed.
                let _ = sampler.poll(&iface);
                {
                    let mut g = me.inner.lock().unwrap();
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    g.speed_link = sampler.link_speed();
                    g.speed_totals = sampler.totals();
                    g.speed_wall = Some(esurfing_uplink_core::clock::Stamp::now());
                }
                loop {
                    let deadline = Instant::now() + SPEED_INTERVAL;
                    while Instant::now() < deadline {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    let polled = sampler.poll(&iface);
                    let link = sampler.link_speed();
                    let totals = sampler.totals();
                    let now = esurfing_uplink_core::clock::Stamp::now();
                    let mut g = me.inner.lock().unwrap();
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    g.speed_link = link;
                    g.speed_totals = totals;
                    g.speed_wall = Some(now);
                    if let Ok(s) = polled {
                        g.speed_sample = Some(s);
                        g.speed_hist.push((s.rx, s.tx));
                        if g.speed_hist.len() > SPEED_HISTORY {
                            g.speed_hist.remove(0);
                        }
                    }
                }
            });
    }

    // ---- login -----------------------------------------------------------

    fn new_client(&self, cfg: &Config, ni: &netif::Info, np: &NetParams) -> CdcClient {
        let mut cdc = CdcClient::new(
            &np.cdc_server,
            &support::terminal_params(np, ni),
            &cfg.school_id,
            &cfg.domain,
            &cfg.area,
            &support::client_id(),
        );
        cdc.hostname = std::env::var("COMPUTERNAME").unwrap_or_default();
        cdc.set_adapter(ni);
        cdc.ostag = "Windows".to_string();
        cdc.timeout = Duration::from_secs(20);
        cdc
    }

    pub fn login(self: &Arc<Self>) -> Result<()> {
        let mut cfg = self.config();
        let pass = match cfg.plain_password() {
            Ok(p) if !p.is_empty() => p,
            _ => {
                return Err(Error::Config(format!(
                    "esurfing-uplink is not configured: instance {:?} has no password",
                    self.name
                )))
            }
        };

        // The adapter pin is checked before anything else: a login through the
        // wrong uplink is worse than no login at all.
        let ni = match support::campus_link(&cfg) {
            Ok(ni) => ni,
            Err(e) if e.is_not_campus() => {
                // The adapter may still be settling (DHCP, VPN hop): give it ten
                // seconds and try the pin once more before giving up.
                let _ = netif::get_with_retry(5, Duration::from_secs(2));
                match support::campus_link(&cfg) {
                    Ok(ni) => ni,
                    Err(e) => {
                        self.set_campus(false, self.probe_internet(false));
                        return Err(e);
                    }
                }
            }
            Err(e) => {
                if e.is_adapter_gone() {
                    self.set_adapter_ok(false);
                }
                self.set_campus(false, self.probe_internet(false));
                return Err(e);
            }
        };
        let local_ip = if cfg.wlanuserip.is_empty() {
            ni.ipv4.clone()
        } else {
            cfg.wlanuserip.clone()
        };
        let uplink = Uplink::from(&ni);
        self.logf(&format!("campus link up on {} ({})", ni.interface, ni.ipv4));
        self.set_adapter_ok(true);
        {
            let mut g = self.inner.lock().unwrap();
            if g.uplink.as_ref() != Some(&uplink) {
                g.uplink = Some(uplink.clone());
                g.internet_at = None;
                g.probe_fails = 0;
            }
        }

        // The terminal address is what the portal sees; without it the campus
        // subnet cannot be checked at all (Linux never reads the vendor ini).
        if cfg.wlanuserip.is_empty() || cfg.wlanacip.is_empty() {
            let check = if cfg.check_net_url.trim().is_empty() {
                self.mgr.campus_check_url()
            } else {
                cfg.check_net_url.clone()
            };
            let redir = uplink
                .probe_redirect(&check, Duration::from_secs(5))
                .unwrap_or_default();
            if redir.known() {
                if !redir.wlan_user_ip.is_empty() {
                    cfg.wlanuserip = redir.wlan_user_ip.clone();
                }
                if !redir.wlan_ac_ip.is_empty() {
                    cfg.wlanacip = redir.wlan_ac_ip.clone();
                }
                self.mgr
                    .learn_terminal(&self.id, &redir.wlan_user_ip, &redir.wlan_ac_ip);
                self.logf(&format!(
                    "the portal redirect supplied the terminal address (wlanuserip={} wlanacip={})",
                    redir.wlan_user_ip, redir.wlan_ac_ip
                ));
            }
        }

        let hosts = portal::campus_hosts(&cfg.cdc_server);
        let check = if cfg.check_net_url.trim().is_empty() {
            self.mgr.campus_check_url()
        } else {
            cfg.check_net_url.trim().to_string()
        };
        let reference = if cfg.wlanuserip.is_empty() {
            self.mgr.campus_ref()
        } else {
            cfg.wlanuserip.clone()
        };
        let (verdict, _redir) = portal::campus_verdict_with_redirect(
            &ni,
            &reference,
            &hosts,
            &check,
            Duration::from_millis(1200),
        );
        if !verdict.known && verdict.reachable {
            self.logf(&format!(
                "the campus range is still unknown here: {} reached the controller, which is not proof of being on the campus subnet",
                ni.interface
            ));
        }
        let internet = self.probe_internet(false);
        self.set_campus_verdict(&verdict, internet);
        self.ensure_speed(&ni.interface);

        let local_ip = if cfg.wlanuserip.is_empty() {
            local_ip
        } else {
            cfg.wlanuserip.clone()
        };
        let np = uplink.discover_portal(
            &local_ip,
            &cfg.wlanacip,
            &cfg.portal_url,
            &cfg.cdc_server,
            &cfg.probe_urls,
        )?;
        if !np.wlan_ac_ip.is_empty() {
            cfg.wlanacip = np.wlan_ac_ip.clone();
        }
        if !np.portal_base.is_empty() {
            cfg.portal_url = np.portal_base.clone();
        }
        if !np.wlan_user_ip.is_empty() {
            cfg.wlanuserip = np.wlan_user_ip.clone();
        }
        // The portal announces the school it serves in the headers of its redirect,
        // as the official client reads them; use that when the configuration has
        // nothing, so a fresh machine needs no school, domain or area typed in.
        if cfg.school_id.trim().is_empty() && !np.school_id.is_empty() {
            cfg.school_id = np.school_id.clone();
        }
        if cfg.domain.trim().is_empty() && !np.domain.is_empty() {
            cfg.domain = np.domain.clone();
        }
        if cfg.area.trim().is_empty() && !np.area.is_empty() {
            cfg.area = np.area.clone();
        }
        self.mgr
            .learn_terminal(&self.id, &np.wlan_user_ip, &np.wlan_ac_ip);
        self.mgr
            .learn_school(&self.id, &np.school_id, &np.domain, &np.area);
        self.logf(&format!(
            "portal {} (cdc {}), terminal wlanuserip={} wlanacip={}",
            np.portal_base, np.cdc_server, np.wlan_user_ip, np.wlan_ac_ip
        ));

        // The verdict above was taken before the discovery, when the machine may
        // still have had no terminal address to compare the adapter against: with
        // nothing to compare, the campus stays "unknown" even when the adapter is
        // on it, and the instance row kept that answer for the whole session. The
        // portal just told us the address, so ask once more.
        if !cfg.wlanuserip.is_empty() {
            let (settled, _) = portal::campus_verdict_with_redirect(
                &ni,
                &cfg.wlanuserip,
                &hosts,
                &check,
                Duration::from_millis(1200),
            );
            if !verdict.known && settled.known {
                self.logf(&format!(
                    "the terminal address settled the campus question: {} is {} the campus subnet",
                    ni.interface,
                    if settled.campus { "on" } else { "not on" }
                ));
            }
            let internet = self.probe_internet(false);
            self.set_campus_verdict(&settled, internet);
        }

        let mut cdc = self.new_client(&cfg, &ni, &np);
        cdc.handshake()
            .map_err(|e| Error::Msg(format!("handshake: {e}")))?;
        // A ticket is always worth having; an already-live session shows up at the
        // login call, and must not be reported as an account rejection.
        let ticket = cdc.get_ticket()?;
        let algo = cdc.algo_id.clone();
        let client_id = cdc.client_id.clone();
        self.logf(&format!(
            "portal issued ticket {} (client-id {}, algo {})",
            support::mask_secret(&ticket),
            client_id,
            algo
        ));
        cdc.login(&cfg.username, &pass, &ticket)?;
        self.logf(&format!(
            "portal accepted the login (keep every {}s)",
            cdc.keep_retry.max(20)
        ));
        self.set_session(Arc::new(Mutex::new(cdc)), &ticket);
        self.set_online(true);
        self.probe_internet(true);
        self.inner.lock().unwrap().probe_fails = 0;
        self.note(None);
        Ok(())
    }

    fn set_session(self: &Arc<Self>, cdc: Arc<Mutex<CdcClient>>, ticket: &str) {
        let (algo, keep_every) = {
            let c = match cdc.lock() {
                Ok(c) => c,
                Err(_) => return,
            };
            (c.algo_id.clone(), c.keep_retry)
        };
        {
            let mut g = self.inner.lock().unwrap();
            if let Some(f) = g.keep_stop.take() {
                f.store(true, Ordering::SeqCst);
            }
            g.cdc = Some(Arc::clone(&cdc));
            g.ticket = ticket.to_string();
            g.algo = algo;
            g.keep_every = keep_every;
        }
        self.start_keepalive(cdc, ticket.to_string());
    }

    fn start_keepalive(self: &Arc<Self>, cdc: Arc<Mutex<CdcClient>>, ticket: String) {
        let stopflag = Arc::new(AtomicBool::new(false));
        {
            let mut g = self.inner.lock().unwrap();
            g.keep_stop = Some(Arc::clone(&stopflag));
        }
        let w = Arc::clone(self);
        std::thread::Builder::new()
            .name(format!("keepalive-{}", self.id))
            .spawn(move || {
                let r = match cdc.lock() {
                    Ok(mut c) => c.keep_alive(&ticket, &stopflag),
                    Err(_) => Ok(()),
                };
                if stopflag.load(Ordering::SeqCst) || w.stopped() {
                    return;
                }
                w.after_keepalive(r);
            })
            .ok();
    }

    /// The keepalive ended on its own: the session is gone, so mark the instance
    /// offline and wake the loop after the minimum re-login gap (doubled when the
    /// link itself still works, which means the gateway dropped us and the other
    /// client is not the reason).
    fn after_keepalive(&self, r: Result<()>) {
        let msg = match r {
            Ok(()) => "keepalive stopped".to_string(),
            Err(e) => support::first_line(&e.to_string()),
        };
        self.logf(&format!("keepalive ended: {msg}"));
        {
            let mut g = self.inner.lock().unwrap();
            g.logged_in = false;
            g.last_err = msg;
        }
        let mut gap = MIN_RELOGIN_GAP;
        if self.probe_internet(true) {
            gap *= 2;
        }
        self.nap(gap);
        self.kick();
    }

    // ---- the loop --------------------------------------------------------

    pub fn loop_(self: &Arc<Self>) {
        let mut fails: u32 = 0;
        loop {
            if self.stopped() {
                self.drop_session();
                return;
            }
            let interval = self.mgr.check_interval();
            let (enabled, paused) = {
                let g = self.inner.lock().unwrap();
                (g.enabled, g.paused)
            };
            if !enabled || paused {
                self.set_online(false);
                let _ = self.probe_internet(false);
                if self.nap(interval) {
                    continue;
                }
                continue;
            }
            if self.is_online() {
                if self.nap(self.watch_delay(interval)) {
                    continue;
                }
                let ok = self.probe_internet(true);
                self.note_probe(ok);
                continue;
            }
            // Space two attempts out: the gateway needs a moment between them.
            let last = self.inner.lock().unwrap().last_attempt;
            if let Some(at) = last {
                let elapsed = at.elapsed();
                if elapsed < MIN_RELOGIN_GAP && self.nap(MIN_RELOGIN_GAP - elapsed) {
                    continue;
                }
            }
            if self.stopped() {
                self.drop_session();
                return;
            }
            self.inner.lock().unwrap().last_attempt = Some(Instant::now());
            match self.login() {
                Ok(()) => {
                    fails = 0;
                }
                Err(Error::AlreadyOnline(_)) => {
                    fails = 0;
                    // The portal only says the terminal already has a session; the
                    // link decides whether that session is worth anything.
                    let internet = self.probe_internet(true);
                    {
                        let known = !self.mgr.campus_ref().is_empty();
                        let mut g = self.inner.lock().unwrap();
                        g.campus = Some(true);
                        g.campus_known = known;
                        g.campus_reach = true;
                        g.internet = internet;
                    }
                    let (gateway, verdict) =
                        already_online_verdict(internet, &self.previous_account());
                    self.set_gateway(gateway);
                    let verdict_text = verdict.clone();
                    match verdict {
                        None => self.note(None),
                        Some(text) => {
                            self.set_online(false);
                            self.note(Some(&Error::Msg(text)));
                        }
                    }
                    let key = if internet {
                        "already-online"
                    } else {
                        "already-online-offline"
                    };
                    let first = {
                        let mut g = self.inner.lock().unwrap();
                        let first = g.last_link_note != key;
                        g.last_link_note = key.to_string();
                        first
                    };
                    if first {
                        if internet {
                            self.logf(
                                "the portal still has a session for this terminal; not logging in",
                            );
                        } else {
                            self.logf(verdict_text.as_deref().unwrap_or(ALREADY_ONLINE_OFFLINE));
                        }
                    }
                    continue;
                }
                Err(e) if e.is_adapter_gone() => {
                    fails = 0;
                    self.note(Some(&e));
                    self.set_adapter_ok(false);
                    self.set_online(false);
                    if self.nap(Duration::from_secs(2)) {
                        continue;
                    }
                    continue;
                }
                Err(e) if e.is_not_campus() => {
                    fails = fails.saturating_add(1);
                    self.note(Some(&e));
                    let first = {
                        let mut g = self.inner.lock().unwrap();
                        let first = g.last_link_note != "not-campus";
                        g.last_link_note = "not-campus".to_string();
                        first
                    };
                    if first {
                        self.logf(&format!("not on the campus network: {e}"));
                    }
                    self.backoff(Some(&e), fails, interval);
                    continue;
                }
                Err(e) => {
                    fails = fails.saturating_add(1);
                    self.note(Some(&e));
                    self.logf(&format!("login failed: {e}"));
                    let hint = {
                        let mut g = self.inner.lock().unwrap();
                        let hint = g.icfg.wlanacip.is_empty() && !g.acip_hinted;
                        if hint {
                            g.acip_hinted = true;
                        }
                        hint
                    };
                    if hint {
                        self.logf(&format!(
                            "note: the campus controller address is unknown on this machine; if the portal keeps refusing, pin it with `esurfing-uplink instance set {} --wlanacip <address>`",
                            self.id
                        ));
                    }
                    self.backoff(Some(&e), fails, interval);
                    continue;
                }
            }
            // A successful login leaves the loop online; the next iteration naps.
        }
    }

    fn backoff(&self, err: Option<&Error>, fails: u32, interval: Duration) {
        let delay = support::backoff_for(err, fails, interval);
        self.nap(delay);
    }

    // ---- views -----------------------------------------------------------

    /// Reads what the sampler thread last recorded. Nothing here samples: the
    /// monitor does that on its own schedule, like the Go build.
    fn speed_snapshot(&self) -> Option<serde_json::Value> {
        let g = self.inner.lock().unwrap();
        let wall = g.speed_wall?;
        let sample = g.speed_sample.unwrap_or_default();
        Some(speed_json(
            &sample,
            &g.speed_hist,
            g.speed_link,
            g.speed_totals,
            Some(wall),
        ))
    }

    pub fn view(&self) -> serde_json::Value {
        let speed = self.speed_snapshot().unwrap_or_else(empty_speed);
        let g = self.inner.lock().unwrap();
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "enabled": g.enabled,
            "paused": g.paused,
            "account": support::mask_account(&g.icfg.username),
            "iface": g.icfg.interface,
            "iface_mac": g.icfg.interface_mac,
            "campus": g.campus,
            "campus_known": g.campus_known,
            "campus_reachable": g.campus_reach,
            "internet": g.internet,
            "logged_in": g.logged_in,
            "gateway": g.gateway,
            "online": g.logged_in || g.gateway,
            "last_ok": g.last_ok.clone().unwrap_or_default(),
            "last_error": g.last_err,
            "adapter_ok": g.adapter_ok,
            "speed": speed,
        })
    }

    /// The row for an instance that has no worker yet, with the same keys the
    /// Go `idleView` emits: no gateway or adapter verdict (nothing is known), a
    /// paused flag that mirrors `enabled`, and an empty speed object rather than
    /// a full set of zeroes, so the panel can tell "no samples" from "zero".
    pub fn idle_view(in_: &Instance) -> serde_json::Value {
        let name = if in_.name.is_empty() {
            if in_.config.interface.is_empty() {
                in_.config.interface_mac.clone()
            } else {
                in_.config.interface.clone()
            }
        } else {
            in_.name.clone()
        };
        serde_json::json!({
            "id": in_.id,
            "name": name,
            "enabled": in_.enabled,
            "paused": !in_.enabled,
            "account": support::mask_account(&in_.config.username),
            "iface": in_.config.interface,
            "iface_mac": in_.config.interface_mac,
            "campus": serde_json::Value::Null,
            "campus_known": false,
            "campus_reachable": false,
            "internet": false,
            "logged_in": false,
            "online": false,
            "last_ok": "",
            "last_error": "",
            "speed": serde_json::Map::<String, serde_json::Value>::new(),
        })
    }
}

fn now_stamp() -> String {
    esurfing_uplink_core::clock::now_text()
}

fn empty_speed() -> serde_json::Value {
    serde_json::json!({
        "rx_bps": 0,
        "tx_bps": 0,
        "rx_total": 0,
        "tx_total": 0,
        "link_rx_bps": 0,
        "link_tx_bps": 0,
        "hist_rx": Vec::<u64>::new(),
        "hist_tx": Vec::<u64>::new(),
        "sampled_at": sampled_at_json(None),
    })
}

/// The `speed` object of one instance, shaped like the Go snapshot.
///
/// `link_rx_bps` / `link_tx_bps` are the negotiated link speed of the adapter in
/// bits per second (the cable's property, which the panel prints as
/// "链路 100 Mbps"), not the live rate; the rates and the totals are separate
/// fields. Reading the live sample into the link fields made the panel show the
/// current throughput where the Go build shows the link.
fn speed_json(
    s: &esurfing_uplink_core::netspeed::Sample,
    hist: &[(u64, u64)],
    link: esurfing_uplink_core::netspeed::Sample,
    totals: esurfing_uplink_core::netspeed::Sample,
    sampled_at: Option<esurfing_uplink_core::clock::Stamp>,
) -> serde_json::Value {
    serde_json::json!({
        "rx_bps": s.rx,
        "tx_bps": s.tx,
        "rx_total": totals.rx,
        "tx_total": totals.tx,
        "link_rx_bps": link.rx,
        "link_tx_bps": link.tx,
        "hist_rx": hist.iter().map(|x| x.0).collect::<Vec<_>>(),
        "hist_tx": hist.iter().map(|x| x.1).collect::<Vec<_>>(),
        "sampled_at": sampled_at_json(sampled_at),
    })
}

/// Go marshals a `time.Time` as RFC 3339 and a zero one as "0001-01-01T00:00:00Z";
/// the panel's formatter reads the leading date and time, so the empty case has
/// to look the same.
fn sampled_at_json(at: Option<esurfing_uplink_core::clock::Stamp>) -> String {
    match at {
        Some(t) => t.rfc3339_nanos(),
        None => "0001-01-01T00:00:00Z".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_only_session_retries_after_three_consecutive_misses() {
        let w = worker_without_a_session();
        w.set_gateway(true);
        w.note_probe(false);
        w.note_probe(true);
        w.note_probe(false);
        w.note_probe(false);
        assert!(w.is_online());
        w.note_probe(false);
        assert!(!w.is_online());

        w.set_online(true);
        for _ in 0..3 {
            w.note_probe(false);
        }
        assert!(w.is_online(), "a live local keepalive owns the session");
    }

    #[test]
    fn a_102_is_online_only_when_the_link_answers() {
        assert_eq!(already_online_verdict(true, ""), (true, None));
        let (gateway, note) = already_online_verdict(false, "");
        assert!(!gateway);
        assert_eq!(note.as_deref(), Some(ALREADY_ONLINE_OFFLINE));
    }

    #[test]
    fn the_verdict_names_the_account_that_holds_the_terminal() {
        let (gateway, note) = already_online_verdict(false, " 13800000000 ");
        assert!(!gateway);
        let note = note.expect("a verdict");
        assert_eq!(
            note,
            ALREADY_ONLINE_OFFLINE_BOUND.replace("{}", "138****000")
        );
        assert!(
            !note.contains("13800000000"),
            "the account must stay masked"
        );
        assert!(already_online_verdict(true, "13800000000").1.is_none());
    }

    #[test]
    fn a_worker_without_a_ticket_cannot_end_a_session() {
        let w = worker_without_a_session();
        let err = w.terminate_for_shutdown().unwrap_err();
        assert!(
            w.is_no_own_session(&err),
            "a worker that never logged in has no ticket to end, got: {err}"
        );
    }

    #[test]
    fn a_worker_with_a_ticket_does_ask_the_gateway_to_end_it() {
        let w = worker_without_a_session();
        {
            let mut g = w.inner.lock().unwrap();
            g.ticket = "mockticket".to_string();
            g.cdc = Some(Arc::new(Mutex::new(CdcClient::new(
                "127.0.0.1:1",
                "",
                "",
                "",
                "",
                "TEST-CLIENT",
            ))));
        }
        let err = w.terminate_for_shutdown().unwrap_err();
        // It must have tried: the client is unreachable, which is a different
        // failure from "this worker holds no session of its own".
        assert!(
            !w.is_no_own_session(&err),
            "the term must be attempted, not skipped: {err}"
        );
    }

    fn worker_without_a_session() -> Arc<Worker> {
        let mut cfg = Config::new_at(std::env::temp_dir().join("eu-shutdown-state.json"));
        cfg.username = "13800000000".to_string();
        cfg.interface = "TEST".to_string();
        let in_ = Instance {
            id: "w1".to_string(),
            name: "W1".to_string(),
            enabled: true,
            config: cfg,
        };
        let mgr = Manager::new(
            std::env::temp_dir()
                .join("eu-shutdown-manager.json")
                .to_string_lossy()
                .to_string(),
            esurfing_uplink_core::noop_logger(),
        )
        .expect("a manager over a missing state file");
        Worker::new(Arc::new(mgr), in_)
    }

    #[test]
    fn a_session_of_ours_is_questioned_only_after_three_probes() {
        assert_eq!(probe_verdict(0), None);
        assert_eq!(probe_verdict(1), None);
        assert_eq!(probe_verdict(PROBE_FAIL_LIMIT - 1), None);
        assert_eq!(
            probe_verdict(PROBE_FAIL_LIMIT).as_deref(),
            Some(SESSION_PROBE_LOST)
        );
        assert_eq!(
            probe_verdict(PROBE_FAIL_LIMIT + 5).as_deref(),
            Some(SESSION_PROBE_LOST)
        );
    }
}

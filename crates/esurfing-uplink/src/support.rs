//! Helpers shared by the CLI and the panel: log file wiring, the panel HTTP
//! client, flag parsing and the instance table. Port of `cmd/esurfing-uplink/main.go`
//! and `cmd/esurfing-uplink/support.go`.

use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use esurfing_uplink_core::cfg::{self, Config};
use esurfing_uplink_core::logfile::{RotatingFile, DEFAULT_MAX_LOG_BYTES};
use esurfing_uplink_core::netif;
use esurfing_uplink_core::portal::{self, NetParams};
use esurfing_uplink_core::singleinstance;
use esurfing_uplink_core::state::{self, Instance, InstancePatch, State};
use esurfing_uplink_core::{Error, Logger, Result};
use serde_json::Value;

pub fn noop_log(_msg: &str) {}

/// Logger for a daemon run: the configured log file with stderr mirrored, the
/// same shape as Go's `log.New(io.MultiWriter(rf, os.Stderr), "", log.LstdFlags)`.
pub fn logger_for(path: &str) -> Logger {
    let log_path = log_path_for(path, State::load(Path::new(path)).ok().as_ref());
    let prefix = || esurfing_uplink_core::clock::now_log_text();
    match RotatingFile::open(Path::new(&log_path), DEFAULT_MAX_LOG_BYTES) {
        Ok(rf) => esurfing_uplink_core::logger(move |msg| {
            let line = format!("{} {}", prefix(), msg);
            rf.write_line(&line);
            mirror_stderr(&line);
        }),
        Err(_) => {
            esurfing_uplink_core::logger(move |msg| mirror_stderr(&format!("{} {}", prefix(), msg)))
        }
    }
}

/// Mirror one log line to stderr. A daemon started by a task scheduler has no
/// console, or one whose reader went away: writing there must never end the
/// process, which is exactly how Go's `log` behaves with a broken `os.Stderr`.
fn mirror_stderr(line: &str) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(line.as_bytes());
    let _ = err.write_all(b"\n");
    let _ = err.flush();
}

/// `logPathFor`: whatever the state file says, else the platform default. The
/// panel, the CLI and the daemon must agree or the log page shows an empty file.
pub fn log_path_for(path: &str, st: Option<&State>) -> String {
    if let Some(st) = st {
        if !st.log_path.is_empty() {
            return st.log_path.clone();
        }
    }
    default_log_for(path)
}

/// Keep the log next to the state file: the installed instance writes to
/// `%ProgramData%\esurfing-uplink\esurfing-uplink.log`, a throwaway configuration gets its own.
pub fn default_log_for(path: &str) -> String {
    if !path.is_empty() {
        if let Some(dir) = Path::new(path).parent() {
            let dir = dir.to_string_lossy().to_string();
            if !dir.is_empty() && dir != "." {
                return Path::new(&dir)
                    .join("esurfing-uplink.log")
                    .to_string_lossy()
                    .to_string();
            }
        }
    }
    cfg::default_log_path().to_string_lossy().to_string()
}

/// One daemon per profile, not one per machine: two uplinks can be driven by two
/// profiles of the same binary.
pub fn singleinstance_acquire(state_path: &str) -> Result<Option<singleinstance::Lock>> {
    let name = singleinstance::Lock::name_for_state(Path::new(state_path));
    singleinstance::Lock::try_acquire(&name)
}

/// The address the panel listens on for this state file.
pub fn panel_addr(path: &str) -> String {
    match State::load(Path::new(path)) {
        Ok(st) if !st.ui_addr.is_empty() => st.ui_addr,
        _ => "0.0.0.0:8765".to_string(),
    }
}

/// A wildcard listener is printed as loopback: pasting `0.0.0.0:8765` into a
/// browser works on some machines and not others.
pub fn browser_addr(addr: &str) -> String {
    let (host, port) = match addr.rfind(':') {
        Some(i) => (&addr[..i], &addr[i + 1..]),
        None => (addr, ""),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() || host == "0.0.0.0" || host == "::" {
        return format!("127.0.0.1:{port}");
    }
    addr.to_string()
}

// ---------------------------------------------------------------------------
// campus link

/// Returns the adapter that can actually reach the campus portal.
///
/// The default route is not a reliable answer: on a phone hotspot it is the
/// hotspot, and authenticating there would prove nothing. Each candidate adapter
/// is asked to open a TCP connection to the portal from its own address.
pub fn campus_link(c: &Config) -> Result<netif::Info> {
    let ifaces = netif::list().map_err(|e| Error::Msg(format!("list interfaces: {e}")))?;
    // A lock turns "pick the first campus-capable adapter" into "use exactly this
    // one": with two uplinks the first match would be a coin flip.
    let ifaces = portal::filter_pinned(&ifaces, &c.interface, &c.interface_mac);
    if ifaces.is_empty() {
        // Two very different situations hide behind "no usable adapter": the NIC
        // is gone (unplugged, disabled), or it is up but has no address yet. Only
        // the first one can be waited out cheaply, so name it.
        if !netif::present(&c.interface, &c.interface_mac) {
            let want = if c.interface_mac.is_empty() {
                c.interface.clone()
            } else {
                format!("MAC {}", c.interface_mac)
            };
            return Err(Error::AdapterGone(format!("{want:?}")));
        }
        let all = netif::list()
            .map_err(|e| Error::Msg(format!("the locked adapter is not available: {e}")))?;
        return Err(portal::describe_pin(&all, &c.interface, &c.interface_mac));
    }
    let hosts = portal::campus_hosts(&c.cdc_server);
    // The address range is what separates "attached to the campus LAN" from "a
    // hotspot that can also reach the portal".
    match portal::find_campus_interface(&ifaces, &hosts, &c.wlanuserip, Duration::from_millis(1500))
    {
        Some(mut ifc) => {
            if ifc.gateway.is_empty() {
                if let Ok(default) = netif::get() {
                    if default.ipv4 == ifc.ipv4 {
                        ifc.gateway = default.gateway;
                    }
                }
            }
            Ok(ifc)
        }
        // Never fall back to another adapter when one is locked: authenticating on
        // the wrong NIC would re-bind the terminal on the portal.
        None => Err(portal::describe_campus_error(
            &ifaces,
            &hosts,
            &c.wlanuserip,
        )),
    }
}

/// How long to wait before the next login attempt.
///
/// A credential-level refusal (wrong password, active session elsewhere) must not
/// be retried on the normal cadence, otherwise the account gets locked.
pub fn backoff_for(err: Option<&Error>, fails: u32, interval: Duration) -> Duration {
    if let Some(e) = err {
        let config_level = e.is_rejected() || matches!(e, Error::Config(_));
        if config_level {
            return if interval < Duration::from_secs(30 * 60) {
                Duration::from_secs(30 * 60)
            } else {
                interval
            };
        }
        if fails > 3 && interval < Duration::from_secs(5 * 60) {
            return Duration::from_secs(5 * 60);
        }
    }
    interval
}

// ---------------------------------------------------------------------------
// small formatters

pub fn client_id() -> String {
    // uuid v4 sets the same version/variant bits as the Go helper.
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

/// The urlencoded query the cdc portal expects on its redirect.
///
/// `wlanacname` is the campus access controller the portal named; it is left out
/// when the portal never said it rather than guessed.
pub fn terminal_params(p: &NetParams, ni: &netif::Info) -> String {
    let mut out = String::new();
    if !p.wlan_ac_ip.is_empty() {
        out.push_str(&format!("wlanacip={}&", p.wlan_ac_ip));
    }
    if !p.wlan_user_ip.is_empty() {
        out.push_str(&format!(
            "wlanuserip={}&clientip={}&",
            p.wlan_user_ip, p.wlan_user_ip
        ));
    }
    if !p.wlan_ac_name.is_empty() {
        out.push_str(&format!("wlanacname={}&", p.wlan_ac_name));
    }
    // These four are constants of the portal family this client speaks; the
    // portal echoes the query it wants and ignores nothing it asked for.
    out.push_str(&format!(
        "clientmac={}&paip=10.88.88.88&vlan=100.0&iarmdst=www.189.cn/",
        ni.mac.to_lowercase()
    ));
    out
}

pub fn human_bps(v: f64) -> String {
    if v >= 1024.0 * 1024.0 {
        format!("{:.2} MB/s", v / (1024.0 * 1024.0))
    } else if v >= 1024.0 {
        format!("{:.1} KB/s", v / 1024.0)
    } else {
        format!("{v:.0} B/s")
    }
}

pub fn human_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h{:02}m", secs / 3600, (secs / 60) % 60)
    }
}

pub fn mask_secret(s: &str) -> String {
    if s.len() <= 4 {
        return "****".to_string();
    }
    format!("{}****", &s[..4])
}

pub fn mask_account(a: &str) -> String {
    let a = clean_line(a);
    if a.is_empty() {
        return "(none)".to_string();
    }
    let chars: Vec<char> = a.chars().collect();
    if chars.len() <= 6 {
        return format!("{}****", chars[0]);
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 3..].iter().collect();
    format!("{head}****{tail}")
}

pub fn truncate_str(s: &str, n: usize) -> String {
    let r: Vec<char> = s.chars().collect();
    if r.len() <= n {
        return s.to_string();
    }
    if n <= 1 {
        return r[..n].iter().collect();
    }
    let mut out: String = r[..n - 1].iter().collect();
    out.push('…');
    out
}

/// Keeps an error message to one readable line.
pub fn first_line(s: &str) -> String {
    match s.find(['\r', '\n']) {
        Some(i) => s[..i].to_string(),
        None => s.to_string(),
    }
}

pub fn clean_line(s: &str) -> String {
    s.trim_start_matches('\u{feff}').trim().to_string()
}

pub fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// `--x v` or `--x=v`, case-insensitively.
pub fn arg_value(args: &[String], name: &str) -> String {
    let lower = name.to_lowercase();
    for (i, a) in args.iter().enumerate() {
        if a.to_lowercase() == lower && i + 1 < args.len() {
            return args[i + 1].clone();
        }
        if a.to_lowercase().starts_with(&format!("{lower}=")) {
            if let Some(eq) = a.find('=') {
                return a[eq + 1..].to_string();
            }
        }
    }
    String::new()
}

pub fn looks_like_mac(s: &str) -> bool {
    let s: String = s.chars().filter(|c| *c != ':' && *c != '-').collect();
    s.len() == 12 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Whatever the user typed (adapter name or MAC) becomes a pin carrying both, so
/// a later rename in Windows does not silently unlock it. An unknown name is kept
/// as typed: the daemon will list the adapters when it cannot find it.
pub fn resolve_adapter_pin(spec: &str) -> (String, String) {
    let spec = spec.trim();
    if spec.is_empty() {
        return (String::new(), String::new());
    }
    if looks_like_mac(spec) {
        let mac = state::norm_mac(spec);
        if let Ok(ifaces) = netif::list() {
            for ifc in ifaces {
                if state::norm_mac(&ifc.mac) == mac {
                    return (ifc.interface, mac);
                }
            }
        }
        return (String::new(), mac);
    }
    if let Ok(ifaces) = netif::list() {
        for ifc in ifaces {
            if ifc.interface.eq_ignore_ascii_case(spec) {
                return (ifc.interface, state::norm_mac(&ifc.mac));
            }
        }
    }
    (spec.to_string(), String::new())
}

pub fn read_password_line() -> Result<String> {
    if std::io::stdin().is_terminal() {
        print!("password: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| Error::Msg(format!("read password: {e}")))?;
        return Ok(clean_line(&line));
    }
    let mut buf = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).to_string();
    let line = text.split('\n').next().unwrap_or("");
    Ok(clean_line(line))
}

// ---------------------------------------------------------------------------
// instance flags

/// Which flags the caller actually supplied, as Go's `fields` map.
pub type Fields = HashMap<String, bool>;

/// Reads the flags shared by `instance add` and `instance set`.
pub fn instance_patch(args: &[String]) -> Result<(InstancePatch, Fields)> {
    let mut patch = InstancePatch::default();
    let mut fields = Fields::new();
    let mut read_password_from_stdin = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--name" | "-n" => {
                let v = next_value(args, i, "--name")?;
                patch.name = Some(v.trim().to_string());
                fields.insert("name".into(), true);
                i += 2;
            }
            "--iface" | "--nic" | "--adapter" => {
                let v = next_value(args, i, "--iface")?;
                patch.iface = Some(resolve_adapter_pin(&v));
                fields.insert("iface".into(), true);
                i += 2;
            }
            "--wlanacip" => {
                patch.wlanacip = Some(next_value(args, i, "--wlanacip")?.trim().to_string());
                fields.insert("wlanacip".into(), true);
                i += 2;
            }
            "--check-net-url" => {
                patch.check_net_url =
                    Some(next_value(args, i, "--check-net-url")?.trim().to_string());
                fields.insert("check_net_url".into(), true);
                i += 2;
            }
            "--wlanuserip" => {
                patch.wlanuserip = Some(next_value(args, i, "--wlanuserip")?.trim().to_string());
                fields.insert("wlanuserip".into(), true);
                i += 2;
            }
            "--account" | "-a" => {
                patch.account = Some(clean_line(&next_value(args, i, "--account")?));
                fields.insert("account".into(), true);
                i += 2;
            }
            "--cdc-server" => {
                patch.cdc_server = Some(clean_line(&next_value(args, i, "--cdc-server")?));
                fields.insert("cdc_server".into(), true);
                i += 2;
            }
            "--portal-url" => {
                patch.portal_url = Some(clean_line(&next_value(args, i, "--portal-url")?));
                fields.insert("portal_url".into(), true);
                i += 2;
            }
            "--id" => {
                // handled by the caller
                i += 2;
            }
            "--no-start" => {
                // accepted for symmetry; the daemon watches the file anyway
                i += 1;
            }
            "--password-stdin" => {
                read_password_from_stdin = true;
                i += 1;
            }
            "--enable" => {
                patch.enabled = Some(true);
                fields.insert("enabled".into(), true);
                i += 1;
            }
            "--disable" => {
                patch.enabled = Some(false);
                fields.insert("enabled".into(), true);
                i += 1;
            }
            _ => {
                if let Some(v) = a.strip_prefix("--account=") {
                    patch.account = Some(clean_line(v));
                    fields.insert("account".into(), true);
                } else if let Some(v) = a.strip_prefix("--iface=") {
                    let v = v.trim();
                    patch.iface = Some(if looks_like_mac(v) {
                        (String::new(), state::norm_mac(v))
                    } else {
                        resolve_adapter_pin(v)
                    });
                    fields.insert("iface".into(), true);
                } else if let Some(v) = a.strip_prefix("--name=") {
                    patch.name = Some(v.trim().to_string());
                    fields.insert("name".into(), true);
                } else if let Some(v) = a.strip_prefix("--cdc-server=") {
                    patch.cdc_server = Some(clean_line(v));
                    fields.insert("cdc_server".into(), true);
                } else if let Some(v) = a.strip_prefix("--portal-url=") {
                    patch.portal_url = Some(clean_line(v));
                    fields.insert("portal_url".into(), true);
                } else {
                    return Err(Error::Msg(format!("unknown argument {a:?}")));
                }
                i += 1;
            }
        }
    }

    if read_password_from_stdin {
        let pw = read_password_line()?;
        if pw.is_empty() {
            return Err(Error::Msg("empty password".to_string()));
        }
        patch.password = Some(pw);
        fields.insert("password".into(), true);
    }
    Ok((patch, fields))
}

fn next_value(args: &[String], i: usize, flag: &str) -> Result<String> {
    args.get(i + 1)
        .cloned()
        .ok_or_else(|| Error::Msg(format!("{flag} needs a value")))
}

/// Builds a new instance from CLI flags, for `instance add`.
pub fn instance_from_flags(
    state_path: &str,
    args: &[String],
    require_account: bool,
) -> Result<Instance> {
    let (patch, fields) = instance_patch(args)?;
    // Go builds the new instance from the zero value, not from cfg.Default(), so the
    // file records only what was asked for: school_id/domain/area and the two
    // intervals stay empty until discovery or the state normaliser fills them. Keep
    // that shape, otherwise a state file written here looks different from one the Go
    // build wrote for the same command.
    let mut config = Config::new_at(state_path);
    config.school_id.clear();
    config.domain.clear();
    config.area.clear();
    config.check_interval_sec = 0;
    config.keepalive_sec = 0;
    config.probe_interval_sec = 0;
    let mut in_ = Instance {
        id: arg_value(args, "--id"),
        name: patch.name.clone().unwrap_or_default(),
        enabled: true,
        config,
    };
    if let Some(v) = patch.account {
        in_.config.username = v;
    }
    if let Some((name, mac)) = patch.iface {
        in_.config.interface = name;
        in_.config.interface_mac = mac;
    }
    if let Some(v) = patch.wlanuserip {
        in_.config.wlanuserip = v;
    }
    if let Some(v) = patch.wlanacip {
        in_.config.wlanacip = v;
    }
    if let Some(v) = patch.check_net_url {
        in_.config.check_net_url = v;
    }
    if let Some(v) = patch.cdc_server {
        in_.config.cdc_server = v;
    }
    if let Some(v) = patch.portal_url {
        in_.config.portal_url = v;
    }
    if let Some(pw) = patch.password {
        in_.config.set_password(&pw)?;
    }
    if !fields.contains_key("name") {
        in_.name = in_.config.username.clone();
    }
    if require_account && in_.config.username.is_empty() {
        return Err(Error::Msg("--account is required".to_string()));
    }
    if in_.config.interface.is_empty() && in_.config.interface_mac.is_empty() {
        return Err(Error::Msg(
            "--iface is required (adapter name or MAC)".to_string(),
        ));
    }
    Ok(in_)
}

// ---------------------------------------------------------------------------
// talking to a running daemon

type PanelResponse = ureq::http::Response<ureq::Body>;

/// A tiny cookie-keeping client: the panel answers 401 until a session exists, so
/// every call has to be able to sign in first.
struct Panel {
    agent: ureq::Agent,
    cookie: std::sync::Mutex<Option<String>>,
}

impl Panel {
    fn new(timeout: Duration) -> Panel {
        Panel {
            agent: ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(timeout))
                .build()
                .into(),
            cookie: std::sync::Mutex::new(None),
        }
    }

    fn remember(&self, resp: &PanelResponse) {
        if let Some(raw) = resp
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
        {
            let first = raw.split(';').next().unwrap_or("").trim().to_string();
            if !first.is_empty() {
                if let Ok(mut g) = self.cookie.lock() {
                    *g = Some(first);
                }
            }
        }
    }

    fn with_cookie<B>(&self, req: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        match self.cookie.lock().ok().and_then(|g| g.clone()) {
            Some(c) => req.header("Cookie", c),
            None => req,
        }
    }

    // ureq::Error is the provider's type and is large by value; boxing it would
    // mean restating every call site.
    #[allow(clippy::result_large_err)]
    fn get(&self, url: &str) -> std::result::Result<PanelResponse, ureq::Error> {
        let r = self.with_cookie(self.agent.get(url)).call();
        if let Ok(resp) = &r {
            self.remember(resp);
        }
        r
    }

    #[allow(clippy::result_large_err)]
    fn post_json(
        &self,
        url: &str,
        body: &Value,
    ) -> std::result::Result<PanelResponse, ureq::Error> {
        let r = self
            .with_cookie(self.agent.post(url))
            .header("Content-Type", "application/json")
            .send(body.to_string());
        if let Ok(resp) = &r {
            self.remember(resp);
        }
        r
    }
}

fn read_json(resp: PanelResponse) -> Option<Value> {
    let text = resp.into_body().read_to_string().ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.is_object().then_some(v)
}

/// Signs in with the panel password from the state file. It cannot help when no
/// panel password exists yet, and it never prints the password.
fn panel_sign_in(cl: &Panel, path: &str) -> bool {
    let st = match State::load(Path::new(path)) {
        Ok(st) => st,
        Err(_) => return false,
    };
    if !st.panel_configured() {
        return false;
    }
    let mut plain = st.panel_password.clone();
    if plain.is_empty() && !st.panel_password_protected.is_empty() {
        if let Ok(v) = esurfing_uplink_core::secret::unprotect(&st.panel_password_protected) {
            plain = v;
        }
    }
    if plain.is_empty() || st.panel_user.is_empty() {
        return false;
    }
    let body = serde_json::json!({ "user": st.panel_user, "password": plain });
    let url = format!("http://{}/api/session", browser_addr(&panel_addr(path)));
    match cl.post_json(&url, &body) {
        Ok(resp) => resp.status() == 200,
        Err(_) => false,
    }
}

/// Asks the daemon whether it is alive. `/api/ping` carries no instance data, so it
/// answers without a session; that keeps `status` honest before a password exists.
pub fn panel_ping(path: &str) -> Option<Value> {
    let cl = Panel::new(Duration::from_secs(2));
    let url = format!("http://{}/api/ping", browser_addr(&panel_addr(path)));
    let resp = cl.get(&url).ok()?;
    if resp.status() != 200 {
        return None;
    }
    read_json(resp)
}

/// Waits until the daemon stops answering the panel, or the timeout passes.
/// Returns true when it went away.
///
/// The panel acknowledges a stop before it is done: ending a session is a round
/// trip to the gateway, and the manager gives all of them eight seconds. A
/// caller that kills the process next (the installers used to) cut that short
/// and left the terminal bound to the gateway for about three minutes.
pub fn wait_for_daemon_exit(path: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if panel_ping(path).is_none() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn panel_api(path: &str, suffix: &str) -> Option<Value> {
    let cl = Panel::new(Duration::from_secs(4));
    let url = format!(
        "http://{}/api/state{}",
        browser_addr(&panel_addr(path)),
        suffix
    );
    let resp = match cl.get(&url) {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(401)) => {
            // The panel is password-protected: sign in and try once more.
            if !panel_sign_in(&cl, path) {
                return None;
            }
            cl.get(&url).ok()?
        }
        Err(_) => return None,
    };
    if resp.status() != 200 {
        return None;
    }
    read_json(resp)
}

/// Sends one command to a running daemon, returning the daemon's own message so the
/// CLI never claims something the daemon refused. `None` means no daemon answered.
/// The returned text carries the trailing newline Go's helper added.
pub fn panel_post(path: &str, endpoint: &str, body: Option<Value>) -> Option<String> {
    let cl = Panel::new(Duration::from_secs(15));
    let url = format!("http://{}{}", browser_addr(&panel_addr(path)), endpoint);
    let body = body.unwrap_or(Value::Null);
    let resp = match cl.post_json(&url, &body) {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(401)) => {
            if !panel_sign_in(&cl, path) {
                return Some(
                    "the control panel needs a session and this machine has no panel password yet\n"
                        .to_string(),
                );
            }
            cl.post_json(&url, &body).ok()?
        }
        Err(_) => return None,
    };
    let status = resp.status();
    let text = resp.into_body().read_to_string().unwrap_or_default();
    let text = text.trim().to_string();
    if status != 200 {
        return Some(format!("daemon refused: {text}\n"));
    }
    let msg = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => match m.get("message").and_then(|v| v.as_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => text,
        },
        _ => text,
    };
    Some(format!("{msg}\n"))
}

// ---------------------------------------------------------------------------
// rendering /api/state

pub fn version_of(v: &Value) -> String {
    match str_of(v.get("version")) {
        "" => crate::cli::version_line(),
        s => format!("esurfing-uplink {s}"),
    }
}

pub fn print_panel_status(v: &Value, only: &str) {
    println!("{}", version_of(v));
    if let Some(up) = v.get("uptime_sec").and_then(|x| x.as_u64()) {
        println!("daemon   : up {}", human_duration(Duration::from_secs(up)));
    }
    println!();
    println!(
        "{:<10} {:<12} {:<12} {:<22} {:<16} UP",
        "INSTANCE", "STATE", "ADAPTER", "ACCOUNT", "DOWN"
    );
    if let Some(Value::Array(insts)) = v.get("instances") {
        for in_ in insts {
            let id = str_of(in_.get("id"));
            if !only.is_empty() && !id.eq_ignore_ascii_case(only) {
                continue;
            }
            println!(
                "{:<10} {:<12} {:<12} {:<22} {:<16} {}",
                id,
                instance_state(in_),
                str_of(in_.get("iface")),
                str_of(in_.get("account")),
                human_bps(num(in_, "speed", "rx_bps")),
                human_bps(num(in_, "speed", "tx_bps")),
            );
            let e = str_of(in_.get("last_error"));
            if !e.is_empty() {
                println!("           {e}");
            }
        }
    }
}

pub fn instance_state(in_: &Value) -> String {
    let campus = bool_of(in_.get("campus"));
    if !bool_of(in_.get("enabled")) {
        "disabled".to_string()
    } else if bool_of(in_.get("paused")) {
        "paused".to_string()
    } else if bool_of(in_.get("logged_in")) {
        "online".to_string()
    } else if bool_of(in_.get("campus_known")) && campus {
        "campus".to_string()
    } else if bool_of(in_.get("campus_reachable")) {
        // The controller answered, but nothing says this adapter is inside the
        // campus range; say so instead of claiming "campus".
        "campus?".to_string()
    } else if bool_of(in_.get("internet")) {
        "off-campus".to_string()
    } else {
        "down".to_string()
    }
}

fn num(in_: &Value, a: &str, b: &str) -> f64 {
    in_.get(a)
        .and_then(|x| x.get(b))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0)
}

pub fn str_of(v: Option<&Value>) -> &str {
    v.and_then(|x| x.as_str()).unwrap_or("")
}

pub fn bool_of(v: Option<&Value>) -> bool {
    v.and_then(|x| x.as_bool()).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// daemon shutdown

static STOP_SIGNAL: AtomicBool = AtomicBool::new(false);

/// Ctrl-C / SIGTERM end the daemon the same way the panel's shutdown button does:
/// the flag is set in the handler (async-signal safe) and a watcher thread does the
/// real work, because stopping workers touches locks and sockets.
/// Installs the platform handler on its own. The supervisor needs only the flag:
/// launchd, rc and the Windows task stop the job through it, and it must ask the
/// daemon to leave instead of dying and orphaning one.
pub fn install_stop_handler() {
    install_platform_handler();
}

/// True once Ctrl-C, SIGTERM or the console handler has asked this process to stop.
pub fn stop_requested() -> bool {
    STOP_SIGNAL.load(Ordering::SeqCst)
}

pub fn install_signal_handler(mgr: Arc<crate::manager::Manager>) {
    install_platform_handler();
    std::thread::spawn(move || loop {
        if STOP_SIGNAL.load(Ordering::SeqCst) {
            mgr.logf(None, "shutting down");
            mgr.stop();
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    });
}

#[cfg(windows)]
fn install_platform_handler() {
    type Handler = Option<unsafe extern "system" fn(u32) -> i32>;
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Handler, add: i32) -> i32;
    }
    unsafe extern "system" fn on_ctrl(_ctrl: u32) -> i32 {
        STOP_SIGNAL.store(true, Ordering::SeqCst);
        1
    }
    unsafe {
        SetConsoleCtrlHandler(Some(on_ctrl), 1);
    }
}

#[cfg(unix)]
fn install_platform_handler() {
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    unsafe extern "C" fn on_signal(_sig: i32) {
        STOP_SIGNAL.store(true, Ordering::SeqCst);
    }
    unsafe {
        signal(2, on_signal as *const () as usize); // SIGINT
        signal(15, on_signal as *const () as usize); // SIGTERM
    }
}

#[cfg(not(any(windows, unix)))]
fn install_platform_handler() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    /// Answers every `/api/ping` with an empty document until the flag drops.
    fn panel_server() -> (u16, Arc<AtomicBool>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let alive = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&alive);
        std::thread::spawn(move || {
            while flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        // Windows hands accepted sockets the listener's
                        // non-blocking flag, so read the request in blocking mode.
                        let _ = s.set_nonblocking(false);
                        let mut r = BufReader::new(s.try_clone().unwrap());
                        let mut line = String::new();
                        let _ = r.read_line(&mut line);
                        let _ = s.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                              Content-Length: 2\r\nConnection: close\r\n\r\n{}",
                        );
                        let _ = s.flush();
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        (port, alive)
    }

    #[test]
    fn the_stop_is_not_done_until_the_daemon_is_gone() {
        let (port, alive) = panel_server();
        let dir = std::env::temp_dir().join(format!("eu-wait-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("state.json");
        std::fs::write(
            &state,
            format!(r#"{{"ui_addr":"127.0.0.1:{port}","instances":[]}}"#),
        )
        .unwrap();
        let path = state.to_string_lossy().to_string();

        assert!(
            !wait_for_daemon_exit(&path, Duration::from_millis(400)),
            "a panel that still answers means the daemon is still ending its sessions"
        );

        alive.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(2);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            assert!(Instant::now() < deadline, "the test server did not stop");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            wait_for_daemon_exit(&path, Duration::from_secs(2)),
            "a silent panel means the daemon is gone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

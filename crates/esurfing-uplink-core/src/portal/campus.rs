//! "Am I on campus?" — the question that decides whether a login is attempted at
//! all, and the adapter pinning that decides which NIC it goes out of.
//!
//! Ported one-for-one from `internal/portal/campus.go` and
//! `internal/portal/redirect.go`.

use std::io::Read;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

use super::{uplink::header, Uplink};
use crate::netif::{self, Info};
use crate::Error;

/// The address the vendor client probes when it needs to work out whether it is
/// attached to a campus network. It matches `checkNetUrl` in the vendor
/// configuration and it is the same URL the official client falls back to when the
/// ini is missing (decompiled as `CPortalConn::JudgeCampusNet`).
pub const DEFAULT_CHECK_URL: &str = "http://www.189.cn/";

/// How much of a 200 response we scan for campus parameters. A captive portal
/// usually redirects, but some answer 200 with a meta refresh or a script that
/// navigates; reading the first few kilobytes covers both.
const MAX_REDIRECT_BODY: u64 = 8 << 10;

/// How much of the campus address space we trust: the terminal address handed out
/// by the portal (172.18.80.48) plus its /16 (172.18.0.0/16). A hotspot lives in
/// another range entirely (172.20.10.x, 192.168.x, ...), so the prefix is what
/// stops "the internet works" from being mistaken for "the campus network works" —
/// the portal itself is often reachable over mobile data.
pub const CAMPUS_PREFIX: u8 = 16;

/// What a captive-portal probe saw.
///
/// `campus` is only true when the response actually carried the campus portal
/// parameters. A plain 200 means "nobody redirected me" — which on a machine whose
/// uplink is still authenticated by another OS says nothing at all, so callers must
/// treat that as unknown, never as "not on the campus network".
#[derive(Debug, Clone, Default, Serialize)]
pub struct CampusRedirect {
    pub campus: bool,
    pub wlan_user_ip: String,
    pub wlan_ac_ip: String,
    /// The access controller's name, as the portal spells it. The portal wants it
    /// back in the terminal parameters, and it differs per campus.
    pub wlan_ac_name: String,
    /// Kept for diagnostics even when the redirect is not ours.
    pub location: String,
    pub status: u16,
}

impl CampusRedirect {
    /// Whether the probe recovered a terminal address.
    pub fn known(&self) -> bool {
        !self.wlan_user_ip.is_empty() || !self.wlan_ac_ip.is_empty()
    }
}

/// What can honestly be said about one adapter.
///
/// `known` is the part that matters: only a terminal address lets us compare
/// subnets, and only that comparison says "this adapter is inside the campus
/// range". A TCP connection to the controller does not say it — the controllers
/// also answer from the open internet, which is how a phone hotspot was once
/// mistaken for the campus network.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Verdict {
    /// Meaningful only when `known`.
    pub campus: bool,
    /// A terminal address was available, so the subnet decided.
    pub known: bool,
    /// A controller answered over this adapter; weak evidence.
    pub reachable: bool,
    /// `"subnet"`, `"redirect"` or `"probe"`.
    pub source: String,
}

impl Verdict {
    /// Render the verdict for JSON: `Some(true)`, `Some(false)`, or `None` when the
    /// campus range is simply unknown. Callers put this in front of a human, so
    /// "unknown" must not look like "no".
    pub fn value(&self) -> Option<bool> {
        if !self.known {
            return None;
        }
        Some(self.campus)
    }
}

/// The prefix of Go's `ErrNotCampus` message. Kept as a string because `error.rs`
/// (not this file) owns the enum: a dedicated `Error::NotCampus` variant would have
/// to be added there. [`is_not_campus`] is the predicate callers should use.
pub const ERR_NOT_CAMPUS: &str = "not connected to the campus network";

/// Whether `err` is the "no adapter is on the campus network" outcome.
pub fn is_not_campus(err: &Error) -> bool {
    err.to_string().starts_with(ERR_NOT_CAMPUS)
}

fn not_campus(detail: &str) -> Error {
    Error::Msg(format!("{ERR_NOT_CAMPUS}: {detail}"))
}

/// A probe that a test may replace, mirroring Go's swappable `BindProbe` variable.
type ProbeHook = dyn Fn(&str, &str, Duration) -> std::result::Result<(), String> + Send + Sync;
/// The redirect probe, mirroring Go's swappable `probeCampusRedirect` variable.
type RedirectHook = dyn Fn(&str, &str, Duration) -> crate::Result<CampusRedirect> + Send + Sync;

// The two test seams are thread-scoped on purpose. `cargo test` runs the whole
// crate in one process on several threads, and a stub installed by one test must
// not be visible to another test: a campus test that installs a "the probe must
// not run" stub used to hand that stub to the concurrently running
// `portal::discover` tests, which call `bind_probe` for real.
std::thread_local! {
    /// The reachability probe a test may replace, mirroring Go's swappable `BindProbe`.
    static PROBE_HOOK: std::cell::RefCell<Option<Arc<ProbeHook>>> =
        const { std::cell::RefCell::new(None) };
    /// The redirect probe a test may replace, mirroring Go's `probeCampusRedirect`.
    static REDIRECT_HOOK: std::cell::RefCell<Option<Arc<RedirectHook>>> =
        const { std::cell::RefCell::new(None) };
}

fn probe_hook() -> Option<Arc<ProbeHook>> {
    PROBE_HOOK.with(|cell| cell.borrow().clone())
}

fn redirect_hook() -> Option<Arc<RedirectHook>> {
    REDIRECT_HOOK.with(|cell| cell.borrow().clone())
}

/// Replace the reachability probe (tests only; Go exposes the same seam).
#[cfg(test)]
pub(crate) fn set_probe_hook<F>(hook: F)
where
    F: Fn(&str, &str, Duration) -> std::result::Result<(), String> + Send + Sync + 'static,
{
    PROBE_HOOK.with(|cell| *cell.borrow_mut() = Some(Arc::new(hook)));
}

/// Replace the redirect probe (tests only).
#[cfg(test)]
pub(crate) fn set_redirect_hook<F>(hook: F)
where
    F: Fn(&str, &str, Duration) -> crate::Result<CampusRedirect> + Send + Sync + 'static,
{
    REDIRECT_HOOK.with(|cell| *cell.borrow_mut() = Some(Arc::new(hook)));
}

/// Drop both test seams.
#[cfg(test)]
pub(crate) fn clear_hooks() {
    PROBE_HOOK.with(|cell| *cell.borrow_mut() = None);
    REDIRECT_HOOK.with(|cell| *cell.borrow_mut() = None);
}

/// Dial `hostport` from `local_ip`, so the test proves that *this* adapter can
/// reach the portal.
///
/// Legacy address-only callers treat a malformed address as an unbound dial.
/// Instance paths always use the selected adapter directly.
pub fn bind_probe(
    local_ip: &str,
    hostport: &str,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let ip = local_ip.trim();
    let uplink = if ip.parse::<std::net::IpAddr>().is_ok() {
        Uplink::source(ip)
    } else {
        Uplink::default()
    };
    probe_on(&uplink, hostport, timeout)
}

pub(super) fn probe_on(uplink: &Uplink, hostport: &str, timeout: Duration) -> Result<(), String> {
    if let Some(hook) = probe_hook() {
        return hook(&uplink.ip, hostport, timeout);
    }
    uplink
        .tcp_probe(hostport, timeout)
        .map_err(|err| format!("connecting from {} to {hostport}: {err}", uplink.ip))
}

/// Reports whether `hostport` accepts a TCP connection within `timeout`.
/// `doctor` uses it to tell "the server is down" from "the server refused us".
pub fn reachable(hostport: &str, timeout: Duration) -> bool {
    let addrs = match hostport.to_socket_addrs() {
        Ok(addrs) => addrs,
        Err(_) => return false,
    };
    for addr in addrs {
        if let Ok(stream) = std::net::TcpStream::connect_timeout(&addr, timeout) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return true;
        }
    }
    false
}

fn parse_v4(ip: &str) -> Option<Ipv4Addr> {
    ip.trim().parse::<Ipv4Addr>().ok()
}

/// Whether `ip` belongs to the same campus range as the terminal address the
/// portal assigned us.
pub fn in_campus_subnet(ip: &str, wlan_ip: &str) -> bool {
    let (Some(a), Some(b)) = (parse_v4(ip), parse_v4(wlan_ip)) else {
        return false;
    };
    let mut bits = CAMPUS_PREFIX;
    if !(8..=32).contains(&bits) {
        bits = 16;
    }
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(bits))
    };
    u32::from(a) & mask == u32::from(b) & mask
}

fn probe_any(iface: &Info, hosts: &[String], timeout: Duration) -> bool {
    let uplink = Uplink::from(iface);
    for host in hosts {
        if host.is_empty() {
            continue;
        }
        if probe_on(&uplink, host, timeout).is_ok() {
            return true;
        }
    }
    false
}

/// Return the first adapter that is both inside the campus range and able to open a
/// TCP connection to one of `hosts`. It never picks the default route: on a hotspot
/// that is the hotspot.
pub fn find_campus_interface(
    ifaces: &[Info],
    hosts: &[String],
    wlan_ip: &str,
    timeout: Duration,
) -> Option<Info> {
    for iface in ifaces {
        if !wlan_ip.is_empty() && !in_campus_subnet(&iface.ipv4, wlan_ip) {
            continue;
        }
        if probe_any(iface, hosts, timeout) {
            return Some(iface.clone());
        }
    }
    None
}

/// Answer "is this adapter on the campus network?" as far as it can be answered.
///
/// With a terminal address it is a subnet comparison. Without one, all that can be
/// reported is whether a controller answered over this adapter — reachable, never
/// campus. The distinction is the whole point: the controllers also answer from the
/// open internet, which is how a phone hotspot was once mistaken for the campus
/// network.
pub fn campus_verdict(
    iface: &Info,
    reference: &str,
    hosts: &[String],
    timeout: Duration,
) -> Verdict {
    if !reference.is_empty() {
        return Verdict {
            campus: in_campus_subnet(&iface.ipv4, reference),
            known: true,
            reachable: true,
            source: "subnet".to_string(),
        };
    }
    if probe_any(iface, hosts, timeout) {
        return Verdict {
            campus: false,
            known: false,
            reachable: true,
            source: "probe".to_string(),
        };
    }
    Verdict {
        campus: false,
        known: false,
        reachable: false,
        source: "probe".to_string(),
    }
}

/// [`campus_verdict`] with one extra step: when the terminal address is unknown, ask
/// the check address whether this machine is being redirected into a campus portal,
/// and take the terminal address from that redirect. That is exactly how the
/// official client recovers `wlanuserip` and `wlanacip` when nothing has told us the
/// controller address yet.
///
/// A probe that finds no redirect is NOT evidence of "not on the campus network": a
/// machine whose uplink is still authenticated browses normally and is never
/// redirected, so the verdict stays unknown and only `reachable` is reported.
pub fn campus_verdict_with_redirect(
    iface: &Info,
    reference_ip: &str,
    hosts: &[String],
    check_url: &str,
    timeout: Duration,
) -> (Verdict, CampusRedirect) {
    if !reference_ip.is_empty() {
        return (
            Verdict {
                campus: in_campus_subnet(&iface.ipv4, reference_ip),
                known: true,
                reachable: true,
                source: "subnet".to_string(),
            },
            CampusRedirect::default(),
        );
    }
    let redirect = probe_redirect_hooked(iface, check_url, timeout).unwrap_or_default();
    if redirect.campus {
        return (
            Verdict {
                campus: true,
                known: true,
                reachable: true,
                source: "redirect".to_string(),
            },
            redirect,
        );
    }
    let reach = probe_any(iface, hosts, timeout);
    (
        Verdict {
            campus: false,
            known: false,
            reachable: reach,
            source: "probe".to_string(),
        },
        redirect,
    )
}

/// The ordered list of endpoints that only answer on-campus.
pub fn campus_hosts(cdc_server: &str) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    if !cdc_server.is_empty() {
        hosts.push(cdc_server.to_string());
    }
    for built_in in ["121.8.177.212:7001", "14.146.227.141:7001"] {
        if built_in != cdc_server {
            hosts.push(built_in.to_string());
        }
    }
    hosts
}

/// Keep the message short but actionable.
pub fn describe_campus_error(ifaces: &[Info], hosts: &[String], wlan_ip: &str) -> Error {
    if ifaces.is_empty() {
        return not_campus("this machine has no IPv4 interface yet");
    }
    let names: Vec<String> = ifaces
        .iter()
        .map(|iface| format!("{} ({})", iface.interface, iface.ipv4))
        .collect();
    if !wlan_ip.is_empty() {
        return not_campus(&format!(
            "no adapter is in the campus range of {wlan_ip} (campus /{CAMPUS_PREFIX}); present: [{}]",
            names.join(" ")
        ));
    }
    not_campus(&format!(
        "tried [{}], none of them could reach [{}]",
        names.join(" "),
        hosts.join(" ")
    ))
}

/// Match an adapter against a configured lock. The lock may name the adapter
/// ("以太网 3", "Ethernet 3") or give its MAC; both are compared loosely enough to
/// survive the localized names Windows reports, but a name must match from the
/// start so that "Ethernet 1" never selects "Ethernet 10".
pub fn pin(ifc: &Info, name: &str, mac: &str) -> bool {
    if !mac.is_empty() {
        return ifc
            .mac
            .replace('-', ":")
            .eq_ignore_ascii_case(&mac.replace('-', ":"));
    }
    if name.is_empty() {
        return true;
    }
    let want = name.trim().to_lowercase();
    let have = ifc.interface.to_lowercase();
    if have == want {
        return true;
    }
    // "以太网 3" may be written as a prefix of "以太网 3 (#2)", but "Ethernet 1" must
    // never select "Ethernet 10": a following digit means a different adapter.
    if let Some(rest) = have.strip_prefix(&want) {
        if let Some(first) = rest.chars().next() {
            if !first.is_ascii_digit() {
                return true;
            }
        }
    }
    false
}

/// Keep only the adapters selected by the lock.
pub fn filter_pinned(ifaces: &[Info], name: &str, mac: &str) -> Vec<Info> {
    if name.is_empty() && mac.is_empty() {
        return ifaces.to_vec();
    }
    ifaces
        .iter()
        .filter(|iface| pin(iface, name, mac))
        .cloned()
        .collect()
}

/// Whether a pin is set and none of the given adapters matches it. Callers pair it
/// with `netif::present` to tell "gone" from "up but without an address".
pub fn missing_pinned(ifaces: &[Info], name: &str, mac: &str) -> bool {
    if name.is_empty() && mac.is_empty() {
        return false;
    }
    filter_pinned(ifaces, name, mac).is_empty()
}

/// Explain why a lock selected nothing, listing what is present.
pub fn describe_pin(ifaces: &[Info], name: &str, mac: &str) -> Error {
    let want = if mac.is_empty() {
        name.to_string()
    } else {
        format!("MAC {mac}")
    };
    let present: Vec<String> = ifaces
        .iter()
        .map(|iface| format!("{} ({}, {})", iface.interface, iface.ipv4, iface.mac))
        .collect();
    Error::Msg(format!(
        "the locked adapter {want:?} is not up or has no IPv4 address; present: {}",
        present.join(" ")
    ))
}

/// Defaults `ProbeCampusRedirect` applies before probing.
fn check_url_or_default(check_url: &str) -> &str {
    if check_url.trim().is_empty() {
        DEFAULT_CHECK_URL
    } else {
        check_url
    }
}

fn timeout_or_default(timeout: Duration) -> Duration {
    if timeout.is_zero() {
        Duration::from_secs(5)
    } else {
        timeout
    }
}

/// Ask the configured check address whether this machine is being redirected into a
/// campus portal.
///
/// Bind the actual request, even when the check URL uses HTTPS.
pub fn try_probe_campus_redirect(
    local_ip: &str,
    check_url: &str,
    timeout: Duration,
) -> crate::Result<CampusRedirect> {
    Uplink::source(local_ip).probe_redirect(check_url, timeout)
}

impl Uplink {
    pub fn probe_redirect(
        &self,
        check_url: &str,
        timeout: Duration,
    ) -> crate::Result<CampusRedirect> {
        let check_url = check_url_or_default(check_url);
        let agent = self.agent(timeout_or_default(timeout), 0);
        let response = agent
            .get(check_url)
            .header("User-Agent", "Mozilla/5.0")
            .call()
            .map_err(|err| Error::Http(format!("GET {check_url} from {}: {err}", self.ip)))?;
        let status = response.status().as_u16();
        let location = header(&response, "Location").unwrap_or_default().to_owned();
        let mut body = Vec::new();
        let _ = response
            .into_body()
            .into_reader()
            .take(MAX_REDIRECT_BODY)
            .read_to_end(&mut body);
        Ok(redirect_from_parts(status, &location, &body))
    }
}

/// Turn one answer into what Go's `parseCampusRedirect` produces: the `Location`
/// header first, then the body for a portal that renders the redirect instead of
/// issuing one.
fn redirect_from_parts(status: u16, location: &str, body: &[u8]) -> CampusRedirect {
    let mut out = parse_campus_redirect(location, status);
    if !out.known() {
        // A portal that renders the redirect instead of issuing one.
        let second = parse_campus_redirect(&String::from_utf8_lossy(body), status);
        if second.known() {
            out = second;
        }
    }
    if !location.is_empty() {
        out.location = location.to_string();
    }
    out
}

/// [`try_probe_campus_redirect`] with the error collapsed to "nothing learned", the
/// shape the panel and the verdict helper consume.
pub fn probe_campus_redirect(local_ip: &str, check_url: &str, timeout: Duration) -> CampusRedirect {
    try_probe_campus_redirect(local_ip, check_url, timeout).unwrap_or_default()
}

fn probe_redirect_hooked(
    iface: &Info,
    check_url: &str,
    timeout: Duration,
) -> crate::Result<CampusRedirect> {
    // The defaults belong before the seam, exactly as Go's ProbeCampusRedirect
    // applies them before it calls its swappable probe.
    let check_url = check_url_or_default(check_url);
    let timeout = timeout_or_default(timeout);
    let hook = redirect_hook();
    match hook {
        Some(hook) => hook(&iface.ipv4, check_url, timeout),
        None => Uplink::from(iface).probe_redirect(check_url, timeout),
    }
}

/// Pull `wlanuserip`/`wlanacip` out of a Location header or out of a body that
/// embeds the same query string.
pub fn parse_campus_redirect(text: &str, status: u16) -> CampusRedirect {
    let mut out = CampusRedirect {
        status,
        ..CampusRedirect::default()
    };
    if text.is_empty() {
        return out;
    }
    if let Some(ip) = crate::portal::discover::query_param(text, "wlanuserip") {
        out.wlan_user_ip = ip;
    }
    if let Some(ip) = crate::portal::discover::query_param(text, "wlanacip") {
        out.wlan_ac_ip = ip;
    }
    if let Some(name) = crate::portal::discover::query_param(text, "wlanacname") {
        out.wlan_ac_name = name;
    }
    if out.known() {
        out.campus = true;
        if text.starts_with("http://") || text.starts_with("https://") {
            out.location = text.to_string();
        }
    }
    out
}

/// Re-export so callers can name the type without importing `netif`.
pub type IfaceInfo = netif::Info;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    /// Serialises the tests that install the thread-local probe seams. The seams are
    /// per-thread, so this is belt and braces for the guards themselves; two campus
    /// tests must not race on the global verdict cache either.
    static SEAM: Mutex<()> = Mutex::new(());

    fn seam() -> std::sync::MutexGuard<'static, ()> {
        let guard = SEAM.lock().unwrap_or_else(|err| err.into_inner());
        clear_hooks();
        guard
    }

    fn sample_ifaces() -> Vec<Info> {
        vec![
            Info::new("以太网 3", "172.18.80.48", "c8:a3:62:50:d8:40"),
            Info::new("以太网 4", "172.18.81.9", "c8:a3:62:50:d8:41"),
            Info::new("WLAN 4", "192.168.137.1", "3a:18:68:68:cb:3a"),
            Info::new("Ethernet 1", "10.0.0.2", "aa:bb:cc:dd:ee:01"),
            Info::new("Ethernet 10", "10.0.0.3", "aa:bb:cc:dd:ee:10"),
        ]
    }

    /// A tiny HTTP server that answers every request with one fixed response.
    struct FixedServer {
        url: String,
        host: String,
        stop: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl FixedServer {
        fn start(status_line: &str, headers: &'static str, body: &'static str) -> FixedServer {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            listener.set_nonblocking(true).expect("nonblocking");
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let response = format!(
                "HTTP/1.1 {status_line}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let join = std::thread::spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            // Accepted sockets inherit the listener's non-blocking
                            // flag on Windows; read the request in blocking mode or
                            // the reply lands before it and the client sees a reset.
                            let _ = stream.set_nonblocking(false);
                            let mut scratch = [0u8; 2048];
                            let _ = stream.read(&mut scratch);
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.flush();
                        }
                        Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            FixedServer {
                url: format!("http://{addr}"),
                host: format!("{addr}"),
                stop,
                join: Some(join),
            }
        }
    }

    impl Drop for FixedServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(&self.host);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn unused_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        format!("http://{addr}")
    }

    #[test]
    fn find_campus_interface_picks_the_reachable_adapter() {
        let _seam = seam();
        let ifaces = vec![
            Info::new("WLAN", "192.168.43.5", "aa:aa:aa:aa:aa:aa"),
            Info::new("以太网 3", "172.18.80.48", "c8:a3:62:50:d8:40"),
        ];
        set_probe_hook(|local_ip, _host, _timeout| {
            if local_ip == "172.18.80.48" {
                Ok(())
            } else {
                Err("no route to host".to_string())
            }
        });
        let got = find_campus_interface(
            &ifaces,
            &["121.8.177.212:7001".to_string()],
            "172.18.80.48",
            Duration::from_secs(1),
        )
        .expect("the campus adapter should be found");
        assert_eq!(got.interface, "以太网 3");
        assert_eq!(got.ipv4, "172.18.80.48");
    }

    /// The hotspot case: the portal answers over mobile data, so reachability alone
    /// says "campus". The address range must veto it.
    #[test]
    fn find_campus_interface_ignores_a_reachable_hotspot() {
        let _seam = seam();
        let ifaces = vec![Info::new("WLAN", "172.20.10.2", "38:18:68:68:cb:3a")];
        set_probe_hook(|_local_ip, _host, _timeout| Ok(()));
        assert!(
            find_campus_interface(
                &ifaces,
                &["121.8.177.212:7001".to_string()],
                "172.18.80.48",
                Duration::from_secs(1),
            )
            .is_none(),
            "a hotspot must not be taken for the campus network"
        );
    }

    /// Before the portal has told us our terminal address we can only use
    /// reachability; that bootstrap result must not be remembered as campus.
    #[test]
    fn find_campus_interface_bootstraps_without_a_known_address() {
        let _seam = seam();
        let ifaces = vec![Info::new("以太网 3", "172.18.80.48", "")];
        set_probe_hook(|_local_ip, _host, _timeout| Ok(()));
        assert!(
            find_campus_interface(
                &ifaces,
                &["121.8.177.212:7001".to_string()],
                "",
                Duration::from_secs(1),
            )
            .is_some(),
            "expected a bootstrap match when the campus address is not known yet"
        );
    }

    #[test]
    fn in_campus_subnet_cases() {
        let cases = [
            ("172.18.80.48", "172.18.80.48", true),
            ("172.18.99.7", "172.18.80.48", true),
            ("172.20.10.2", "172.18.80.48", false),
            ("192.168.43.5", "172.18.80.48", false),
            ("", "172.18.80.48", false),
            ("172.18.80.48", "", false),
        ];
        for (ip, wlan, want) in cases {
            assert_eq!(
                in_campus_subnet(ip, wlan),
                want,
                "in_campus_subnet({ip:?}, {wlan:?})"
            );
        }
    }

    #[test]
    fn describe_campus_error_names_the_range_and_the_adapters() {
        let err = describe_campus_error(
            &[Info::new("WLAN", "172.20.10.2", "")],
            &["121.8.177.212:7001".to_string()],
            "172.18.80.48",
        );
        assert!(
            is_not_campus(&err),
            "want the not-campus outcome, got {err}"
        );
        let message = err.to_string();
        for want in ["172.18.80.48", "WLAN", "172.20.10.2"] {
            assert!(message.contains(want), "message {message:?} lacks {want:?}");
        }
    }

    #[test]
    fn describe_campus_error_without_an_address_lists_the_hosts() {
        let err = describe_campus_error(
            &[Info::new("以太网 3", "10.1.2.3", "")],
            &[
                "121.8.177.212:7001".to_string(),
                "14.146.227.141:7001".to_string(),
            ],
            "",
        );
        let message = err.to_string();
        assert!(is_not_campus(&err));
        assert!(
            message.contains("以太网 3 (10.1.2.3)"),
            "message: {message}"
        );
        assert!(
            message.contains("14.146.227.141:7001"),
            "message: {message}"
        );
    }

    #[test]
    fn describe_campus_error_without_any_interface() {
        let err = describe_campus_error(&[], &["121.8.177.212:7001".to_string()], "");
        assert!(is_not_campus(&err));
        assert!(err.to_string().contains("no IPv4 interface yet"), "{err}");
    }

    #[test]
    fn campus_hosts_puts_the_configured_server_first() {
        let hosts = campus_hosts("14.146.227.141:7001");
        assert!(hosts.len() >= 2, "hosts = {hosts:?}");
        assert_eq!(hosts[0], "14.146.227.141:7001");
        for host in &hosts[1..] {
            assert_ne!(host, "14.146.227.141:7001", "duplicate in {hosts:?}");
        }
        assert_eq!(campus_hosts("")[0], "121.8.177.212:7001");
    }

    #[test]
    fn pin_matches_name_exactly_and_case_insensitively() {
        let row = sample_ifaces()[0].clone();
        assert!(pin(&row, "以太网 3", ""), "exact name should match");
        assert!(
            !pin(&row, "以太网 4", ""),
            "a different adapter must not match"
        );
        assert!(
            pin(&Info::new("Ethernet 3", "", ""), "ethernet 3", ""),
            "name matching is case-insensitive"
        );
        assert!(pin(&row, "", ""), "no lock matches everything");
    }

    #[test]
    fn pin_matches_mac_with_either_separator() {
        let row = sample_ifaces()[0].clone();
        for mac in [
            "c8:a3:62:50:d8:40",
            "C8-A3-62-50-D8-40",
            "c8-a3-62-50-d8-40",
        ] {
            assert!(pin(&row, "", mac), "MAC {mac:?} should match");
        }
        assert!(
            !pin(&row, "", "c8:a3:62:50:d8:41"),
            "a different MAC must not match"
        );
    }

    #[test]
    fn filter_pinned_keeps_only_the_locked_adapter() {
        let all = sample_ifaces();
        let got = filter_pinned(&all, "以太网 4", "");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].interface, "以太网 4");
        // A name that is a prefix of a longer name must not drag the longer one along.
        let one = filter_pinned(&all, "Ethernet 1", "");
        assert_eq!(one.len(), 1, "prefix must not select Ethernet 10: {one:?}");
        assert_eq!(one[0].interface, "Ethernet 1");
        assert_eq!(filter_pinned(&all, "", "").len(), all.len());
        assert!(filter_pinned(&all, "nope", "").is_empty());
    }

    #[test]
    fn describe_pin_names_the_missing_adapter() {
        let err = describe_pin(&sample_ifaces(), "以太网 9", "");
        let message = err.to_string();
        for want in ["以太网 9", "以太网 3", "WLAN 4"] {
            assert!(message.contains(want), "message {message:?} lacks {want:?}");
        }
        let mac_err = describe_pin(&sample_ifaces(), "", "aa:bb:cc:dd:ee:99");
        assert!(
            mac_err.to_string().contains("MAC aa:bb:cc:dd:ee:99"),
            "MAC lock should be named as a MAC: {mac_err}"
        );
    }

    #[test]
    fn missing_pinned_tells_gone_from_unpinned() {
        let ifaces = vec![Info::new("以太网 3", "172.18.80.48", "c8:a3:62:50:d8:40")];
        assert!(!missing_pinned(&ifaces, "", ""), "no pin is never missing");
        assert!(!missing_pinned(&ifaces, "以太网 3", ""), "present adapter");
        assert!(missing_pinned(&ifaces, "以太网 9", ""), "missing adapter");
        assert!(
            !missing_pinned(&ifaces, "", "c8:a3:62:50:d8:40"),
            "present MAC"
        );
        assert!(
            missing_pinned(&ifaces, "", "c8:a3:62:50:d8:41"),
            "missing MAC"
        );
    }

    /// With a terminal address the verdict is a subnet comparison and must not probe.
    #[test]
    fn campus_verdict_uses_the_subnet() {
        let _seam = seam();
        set_probe_hook(|_local_ip, _host, _timeout| panic!("the probe must not run"));
        let hosts = ["121.8.177.212:7001".to_string()];
        let verdict = campus_verdict(
            &Info::new("以太网 3", "172.18.80.48", ""),
            "172.18.80.10",
            &hosts,
            Duration::from_secs(1),
        );
        assert!(verdict.known && verdict.campus, "verdict = {verdict:?}");
        assert_eq!(verdict.source, "subnet");

        let hotspot = campus_verdict(
            &Info::new("WLAN", "172.20.10.2", ""),
            "172.18.80.10",
            &hosts,
            Duration::from_secs(1),
        );
        assert!(hotspot.known && !hotspot.campus, "verdict = {hotspot:?}");
        assert_eq!(hotspot.source, "subnet");
        assert_eq!(hotspot.value(), Some(false));
    }

    /// A controller that answers over the adapter is not proof of anything: the
    /// controllers are on the public internet. The verdict must stay unknown.
    #[test]
    fn campus_verdict_does_not_call_reachability_campus() {
        let _seam = seam();
        set_probe_hook(|_local_ip, _host, _timeout| Ok(()));
        let verdict = campus_verdict(
            &Info::new("WLAN", "172.20.10.2", ""),
            "",
            &["121.8.177.212:7001".to_string()],
            Duration::from_secs(1),
        );
        assert!(!verdict.known, "verdict = {verdict:?}");
        assert!(verdict.reachable, "verdict = {verdict:?}");
        assert_eq!(verdict.value(), None);
    }

    /// Nothing answers: unknown and unreachable, which the panel shows as a plain "?".
    #[test]
    fn campus_verdict_reports_an_unreachable_controller() {
        let _seam = seam();
        set_probe_hook(|_local_ip, _host, _timeout| Err("no route".to_string()));
        let verdict = campus_verdict(
            &Info::new("以太网 3", "192.168.1.9", ""),
            "",
            &["121.8.177.212:7001".to_string()],
            Duration::from_secs(1),
        );
        assert!(!verdict.known && !verdict.reachable && !verdict.campus);
    }

    #[test]
    fn parse_campus_redirect_from_location() {
        let location =
            "http://125.88.59.131:10001/?wlanacip=183.3.151.148&wlanuserip=172.18.80.48&wlanacname=AC-NAME";
        let got = parse_campus_redirect(location, 302);
        assert!(
            got.campus && got.known(),
            "redirect not recognised: {got:?}"
        );
        assert_eq!(got.wlan_user_ip, "172.18.80.48");
        assert_eq!(got.wlan_ac_ip, "183.3.151.148");
        assert_eq!(got.status, 302);
        assert_eq!(got.location, location);
    }

    #[test]
    fn parse_campus_redirect_rejects_a_plain_page() {
        let got = parse_campus_redirect("<html><body>welcome</body></html>", 200);
        assert!(!got.campus && !got.known(), "page stayed unknown: {got:?}");
    }

    #[test]
    fn probe_campus_redirect_follows_no_redirect() {
        let server = FixedServer::start(
            "302 Found",
            "Location: /portal?wlanuserip=172.18.80.48&wlanacip=183.3.151.148\r\n",
            "",
        );
        let got = try_probe_campus_redirect("", &server.url, Duration::from_secs(3))
            .expect("probe failed");
        assert!(
            got.campus,
            "a 302 with campus parameters should be campus: {got:?}"
        );
        assert_eq!(got.status, 302);
    }

    #[test]
    fn probe_campus_redirect_reports_a_plain_answer_as_unknown() {
        let server = FixedServer::start(
            "200 OK",
            "Content-Type: text/html\r\n",
            "<html>online</html>",
        );
        let got = try_probe_campus_redirect("", &server.url, Duration::from_secs(3))
            .expect("probe failed");
        assert!(
            !got.campus && !got.known(),
            "a plain 200 must stay unknown: {got:?}"
        );
    }

    #[test]
    fn probe_campus_redirect_reads_a_meta_refresh_body() {
        let body = r#"<meta http-equiv="refresh" content="0;url=http://1.2.3.4/?wlanuserip=10.0.0.9&wlanacip=10.0.0.1">"#;
        let server = FixedServer::start("200 OK", "Content-Type: text/html\r\n", body);
        let got = try_probe_campus_redirect("", &server.url, Duration::from_secs(3))
            .expect("probe failed");
        assert!(got.campus, "meta refresh was not parsed: {got:?}");
        assert_eq!(got.wlan_user_ip, "10.0.0.9");
        assert_eq!(got.wlan_ac_ip, "10.0.0.1");
    }

    #[test]
    fn probe_campus_redirect_reads_a_bound_redirect() {
        let server = FixedServer::start(
            "302 Found",
            "Location: http://portal.example/?wlanuserip=1.2.3.4&wlanacip=5.6.7.8\r\n",
            "",
        );
        let got = try_probe_campus_redirect("127.0.0.1", &server.url, Duration::from_secs(3))
            .expect("the bound probe failed");
        assert!(
            got.campus && got.known(),
            "bound redirect not parsed: {got:?}"
        );
        assert_eq!(got.wlan_user_ip, "1.2.3.4");
        assert_eq!(got.wlan_ac_ip, "5.6.7.8");
        assert_eq!(got.status, 302);
    }

    #[test]
    fn probe_campus_redirect_reports_a_bound_plain_answer_as_unknown() {
        let server = FixedServer::start(
            "200 OK",
            "Content-Type: text/html\r\n",
            "<html>online</html>",
        );
        let got = try_probe_campus_redirect("127.0.0.1", &server.url, Duration::from_secs(3))
            .expect("the bound probe failed");
        assert!(
            !got.campus && !got.known(),
            "a plain 200 must stay unknown: {got:?}"
        );
    }

    #[test]
    fn probe_campus_redirect_scans_a_bound_meta_refresh_body() {
        let body = r#"<meta http-equiv="refresh" content="0;url=http://1.2.3.4/?wlanuserip=10.0.0.9&wlanacip=10.0.0.1">"#;
        let server = FixedServer::start("200 OK", "Content-Type: text/html\r\n", body);
        let got = try_probe_campus_redirect("127.0.0.1", &server.url, Duration::from_secs(3))
            .expect("the bound probe failed");
        assert!(got.campus, "meta refresh was not parsed: {got:?}");
        assert_eq!(got.wlan_user_ip, "10.0.0.9");
        assert_eq!(got.wlan_ac_ip, "10.0.0.1");
    }

    #[test]
    fn probe_campus_redirect_reports_transport_failure() {
        let url = unused_url();
        assert!(
            try_probe_campus_redirect("", &url, Duration::from_secs(1)).is_err(),
            "a closed server should be an error, not 'not campus'"
        );
    }

    #[test]
    fn probe_campus_redirect_refuses_an_address_this_machine_does_not_own() {
        let server = FixedServer::start(
            "302 Found",
            "Location: http://1.2.3.4/?wlanuserip=10.0.0.9\r\n",
            "",
        );
        let err = try_probe_campus_redirect("192.0.2.77", &server.url, Duration::from_secs(2))
            .expect_err("the probe must not fall back to the default route");
        assert!(err.to_string().contains("192.0.2.77"), "message: {err}");
        // The address being ours is not enough: the same probe has to work.
        let got = try_probe_campus_redirect("127.0.0.1", &server.url, Duration::from_secs(2))
            .expect("loopback is ours");
        assert!(got.campus, "the redirect should still be parsed");
    }

    #[test]
    fn probe_campus_redirect_defaults_the_check_url() {
        let _seam = seam();
        // The seam records the URL it was handed, which is how the default is proven.
        set_redirect_hook(|_local_ip, check_url, _timeout| {
            if check_url.trim().is_empty() {
                return Err(Error::Msg(
                    "the default check address was not applied".to_string(),
                ));
            }
            Ok(CampusRedirect {
                campus: true,
                wlan_user_ip: "172.18.80.48".to_string(),
                wlan_ac_ip: "183.3.151.148".to_string(),
                wlan_ac_name: String::new(),
                location: String::new(),
                status: 302,
            })
        });
        let (verdict, redirect) = campus_verdict_with_redirect(
            &Info::new("以太网 3", "172.18.80.48", ""),
            "",
            &["121.8.177.212:7001".to_string()],
            "",
            Duration::from_secs(1),
        );
        assert!(verdict.known && verdict.campus, "verdict = {verdict:?}");
        assert_eq!(verdict.source, "redirect");
        assert!(
            redirect.known(),
            "redirect addresses were dropped: {redirect:?}"
        );
    }

    #[test]
    fn campus_verdict_does_not_call_an_unredirected_answer_not_campus() {
        let _seam = seam();
        set_redirect_hook(|_local_ip, _check_url, _timeout| Ok(CampusRedirect::default()));
        set_probe_hook(|_local_ip, _host, _timeout| Ok(()));
        let (verdict, _) = campus_verdict_with_redirect(
            &Info::new("以太网 3", "172.18.80.48", ""),
            "",
            &["121.8.177.212:7001".to_string()],
            "",
            Duration::from_secs(1),
        );
        assert!(
            !verdict.known,
            "no redirect must leave the verdict unknown: {verdict:?}"
        );
        assert!(
            verdict.reachable,
            "the reachable controller should be reported: {verdict:?}"
        );
    }

    #[test]
    fn campus_verdict_skips_the_redirect_when_the_range_is_known() {
        let _seam = seam();
        set_redirect_hook(|_local_ip, _check_url, _timeout| {
            panic!("a known terminal address must not trigger the probe")
        });
        let (verdict, _) = campus_verdict_with_redirect(
            &Info::new("以太网 3", "172.18.80.48", ""),
            "10.9.9.9",
            &[],
            "",
            Duration::from_secs(1),
        );
        assert!(verdict.known && !verdict.campus, "verdict = {verdict:?}");
        assert_eq!(verdict.source, "subnet");
    }

    #[test]
    fn reachable_reports_a_listening_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stream.is_err() {
                    break;
                }
            }
        });
        assert!(reachable(&addr.to_string(), Duration::from_secs(1)));
        assert!(!reachable("127.0.0.1:1", Duration::from_millis(200)));
    }

    /// Serve `listener` forever so connections are accepted and closed.
    fn drain(listener: TcpListener) {
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stream.is_err() {
                    break;
                }
            }
        });
    }

    /// The bound connect has to work on the host, not only through the hook: a
    /// listener on loopback accepts a connection whose source address is
    /// `127.0.0.1`, which is what Go's `Dialer.LocalAddr` proves.
    #[test]
    fn bind_probe_connects_from_an_address_this_machine_owns() {
        let _seam = seam();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drain(listener);
        assert!(
            bind_probe("127.0.0.1", &addr.to_string(), Duration::from_secs(1)).is_ok(),
            "loopback is ours and listening"
        );
    }

    /// Nothing listens on port 1 of loopback: the connect has to report the refusal
    /// instead of calling a routed-but-closed endpoint reachable.
    #[test]
    fn bind_probe_reports_a_refused_connection() {
        let _seam = seam();
        let err = bind_probe("127.0.0.1", "127.0.0.1:1", Duration::from_millis(500))
            .expect_err("a closed port must not be reachable");
        assert!(!err.is_empty(), "the reason should be reported");
    }

    /// The `esurfing-uplink iface` fix: an address this machine does not own must fail at
    /// `bind` before any packet is sent, never fall back to the default route.
    #[test]
    fn bind_probe_refuses_an_address_this_machine_does_not_own() {
        let _seam = seam();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drain(listener);
        let err = bind_probe("192.0.2.77", &addr.to_string(), Duration::from_secs(1))
            .expect_err("binding a foreign address must fail");
        assert!(err.contains("192.0.2.77"), "message: {err}");
    }

    /// Go ignores a `net.ParseIP` failure, so a malformed `local_ip` is an unbound
    /// dial rather than an error.
    #[test]
    fn bind_probe_degrades_to_an_unbound_dial_for_a_bad_address() {
        let _seam = seam();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drain(listener);
        assert!(
            bind_probe("not-an-address", &addr.to_string(), Duration::from_secs(1)).is_ok(),
            "a malformed address keeps Go's unbound fallback"
        );
    }
}

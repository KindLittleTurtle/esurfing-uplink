//! Portal discovery: which base URL answers, whether the uplink is really online,
//! and which cdc server is reachable from this network.
//!
//! Ported one-for-one from `internal/portal/discover.go`.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::portal::campus::{self, CampusRedirect};
use crate::{Error, Result};

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct NetParams {
    pub portal_base: String,
    pub wlan_user_ip: String,
    pub wlan_ac_ip: String,
    pub cdc_server: String,
    /// The access controller the portal named; empty when it did not say.
    pub wlan_ac_name: String,
    pub redirect: CampusRedirect,
    /// The school the portal belongs to, announced in the headers of the redirect
    /// it answers with. Empty when the portal did not announce it.
    pub school_id: String,
    pub domain: String,
    pub area: String,
}

/// The built-in captive-portal probes.
pub const PROBE_URLS: [&str; 3] = [
    "http://connect.rom.miui.com/generate_204",
    "http://www.189.cn/",
    "http://captive.apple.com/hotspot-detect.html",
];

/// The cdc ("portal server") addresses this deployment has been seen to use. The
/// web portal never advertises them and we do not read the official client's
/// configuration, so a built-in list keeps the very first run working. An instance
/// can always override it with `cdc_server`.
pub const KNOWN_CDC_SERVERS: [&str; 2] = ["121.8.177.212:7001", "14.146.227.141:7001"];

/// The fallback list used when the captive portal does not redirect us.
pub const KNOWN_PORTALS: [&str; 4] = [
    "http://125.88.59.131:10001",
    "http://125.88.59.131:10002",
    "http://14.146.227.141:7001",
    "http://121.8.177.212:7001",
];

const ONLINE_TIMEOUT: Duration = Duration::from_secs(5);
const REDIRECT_TIMEOUT: Duration = Duration::from_secs(6);
const PORTAL_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const CDC_TIMEOUT: Duration = Duration::from_secs(3);

fn known_cdc_cell() -> &'static Mutex<Vec<String>> {
    static CELL: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    CELL.get_or_init(|| {
        Mutex::new(
            KNOWN_CDC_SERVERS
                .iter()
                .map(|host| host.to_string())
                .collect(),
        )
    })
}

fn known_cdc_servers() -> Vec<String> {
    known_cdc_cell()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone()
}

/// Replace the built-in cdc address list (tests only; Go swaps the same var).
#[cfg(test)]
pub(crate) fn set_known_cdc_servers(hosts: &[&str]) {
    *known_cdc_cell()
        .lock()
        .unwrap_or_else(|err| err.into_inner()) =
        hosts.iter().map(|host| host.to_string()).collect();
}

/// Restore the built-in cdc address list.
#[cfg(test)]
pub(crate) fn reset_known_cdc_servers() {
    *known_cdc_cell()
        .lock()
        .unwrap_or_else(|err| err.into_inner()) = KNOWN_CDC_SERVERS
        .iter()
        .map(|host| host.to_string())
        .collect();
}

/// Reports whether the machine can reach the internet without being redirected to
/// the campus portal, using the built-in probe list.
pub fn online() -> bool {
    online_with(&[])
}

/// [`online`] with an explicit probe list. An empty list falls back to the built-in
/// probes.
pub fn online_with(urls: &[String]) -> bool {
    online_probe("", urls)
}

/// [`online`] for one particular local address.
///
/// With two uplinks the machine-wide answer is useless: the kernel may route the
/// probe through either of them, so an instance that is not logged in can look
/// online because its neighbour is.
///
/// Deviation from Go: `ureq` cannot bind the outgoing socket, so the source address
/// is proven by [`campus::bind_probe`] first; when that fails the uplink is not ours
/// and the answer is "no" rather than a silent fall back to the default route.
pub fn online_from(local_ip: &str, urls: &[String]) -> bool {
    online_probe(local_ip, urls)
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(timeout)
        .timeout_connect(timeout)
        .redirects(0)
        .build()
}

fn online_probe(local_ip: &str, urls: &[String]) -> bool {
    let probes: Vec<String> = if urls.is_empty() {
        PROBE_URLS.iter().map(|url| url.to_string()).collect()
    } else {
        urls.to_vec()
    };
    let client = agent(ONLINE_TIMEOUT);
    for url in probes {
        if !local_ip.is_empty() {
            let Some(hostport) = hostport_of(&url) else {
                continue;
            };
            if campus::bind_probe(local_ip, &hostport, ONLINE_TIMEOUT).is_err() {
                continue;
            }
        }
        let response = match client.get(&url).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(_, response)) => response,
            Err(_) => continue,
        };
        let status = response.status();
        let location = response.header("Location").unwrap_or("").to_string();
        drain(response);
        if status == 204 || (status == 200 && !location.contains("wlanuserip")) {
            return true;
        }
        if !location.is_empty()
            && !location.contains("wlanuserip")
            && !location.contains("sdxfailed")
            && status != 302
            && status != 301
        {
            return true;
        }
    }
    false
}

fn drain(response: ureq::Response) {
    let mut sink = std::io::sink();
    let _ = std::io::copy(&mut response.into_reader(), &mut sink);
}

/// The school a portal serves is announced in the headers of the redirect it
/// answers with: `schoolid`, `domain` and `area`.
///
/// Reverse engineered from `PortalServer.dec.bin`: `FUN_1002df90`
/// ("[CPortalConn::check redirect first state]") fetches the redirect target,
/// reads exactly these three fields out of the response, and stores them only
/// when all three are present. The same function picks up `wlanuserip` and
/// `wlanacip` there, which is why a fresh machine needs no configuration at all.
fn school_headers(response: &ureq::Response) -> (String, String, String) {
    let field = |name: &str| {
        response
            .header(name)
            .unwrap_or("")
            .trim()
            .trim_matches('"')
            .to_string()
    };
    (field("schoolid"), field("domain"), field("area"))
}

fn school_complete(school: &(String, String, String)) -> bool {
    !school.0.is_empty() && !school.1.is_empty() && !school.2.is_empty()
}

/// Ask a portal page for the school it belongs to; the portal may answer with
/// another redirect, so follow a few hops. Only plain http is probed: the campus
/// portal speaks http and that is the only scheme the probes use.
fn school_from_portal(url: &str, depth: u8) -> (String, String, String) {
    let none = (String::new(), String::new(), String::new());
    if depth == 0 || !url.starts_with("http://") {
        return none;
    }
    let client = agent(REDIRECT_TIMEOUT);
    let response = match client.get(url).set("User-Agent", "Mozilla/5.0").call() {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(_) => return none,
    };
    let school = school_headers(&response);
    let location = response.header("Location").unwrap_or("").to_string();
    drain(response);
    if school_complete(&school) || location.is_empty() {
        return school;
    }
    school_from_portal(&join_url(url, &location), depth - 1)
}

/// Find the portal address and terminal parameters.
///
/// Order: explicit config -> captive-portal redirect -> built-in candidate lists.
/// The official client's own configuration file is never read.
pub fn discover_portal(
    wlan_user_ip: &str,
    wlan_ac_ip: &str,
    portal_base: &str,
    cdc_server: &str,
) -> Result<NetParams> {
    discover_portal_with(wlan_user_ip, wlan_ac_ip, portal_base, cdc_server, &[])
}

/// [`discover_portal`] using an explicit probe list for the captive-portal redirect
/// (an empty list falls back to the built-in probes).
pub fn discover_portal_with(
    wlan_user_ip: &str,
    wlan_ac_ip: &str,
    portal_base: &str,
    cdc_server: &str,
    probes: &[String],
) -> Result<NetParams> {
    let mut params = NetParams {
        wlan_user_ip: wlan_user_ip.to_string(),
        wlan_ac_ip: wlan_ac_ip.to_string(),
        portal_base: portal_base.to_string(),
        cdc_server: cdc_server.to_string(),
        wlan_ac_name: String::new(),
        redirect: CampusRedirect::default(),
        school_id: String::new(),
        domain: String::new(),
        area: String::new(),
    };
    if params.portal_base.is_empty() || params.wlan_ac_ip.is_empty() {
        if let Ok((location, school)) = probe_redirect(probes) {
            let parsed = campus::parse_campus_redirect(&location, 302);
            params.wlan_ac_name = parsed.wlan_ac_name.clone();
            params.school_id = school.0;
            params.domain = school.1;
            params.area = school.2;
            if !parsed.wlan_user_ip.is_empty() && params.wlan_user_ip.is_empty() {
                params.wlan_user_ip = parsed.wlan_user_ip.clone();
            }
            if !parsed.wlan_ac_ip.is_empty() {
                params.wlan_ac_ip = parsed.wlan_ac_ip.clone();
            }
            if params.portal_base.is_empty() {
                if let Some((scheme, authority, _)) = split_url(&location) {
                    params.portal_base = format!("{scheme}://{authority}");
                }
            }
            params.redirect = parsed;
        }
    }
    if params.cdc_server.trim().is_empty() {
        if let Ok(host) = probe_cdc_servers(&params.wlan_user_ip, CDC_TIMEOUT) {
            params.cdc_server = host;
        }
    }
    // A missing WLANACIP is not fatal: the cdc request only carries the controller
    // address in its query string, not in the ticket body, and the machine may well
    // be already online so the captive portal never redirects us.
    if params.portal_base.is_empty() {
        if let Ok(base) = probe_portal_hosts() {
            params.portal_base = base;
        }
    }
    if params.portal_base.is_empty() {
        return Err(Error::Config(
            "cannot determine the web portal address; set \"portal_url\" in the config".to_string(),
        ));
    }
    if params.wlan_user_ip.is_empty() {
        return Err(Error::Config(
            "cannot determine the local address (wlanuserip); set \"wlanuserip\" in the config"
                .to_string(),
        ));
    }
    params.wlan_user_ip = params.wlan_user_ip.trim().to_string();
    if params.cdc_server.trim().is_empty() {
        return Err(Error::Config(
            "cannot determine the cdc server address; set \"cdc_server\" in the instance \
             (for example 121.8.177.212:7001)"
                .to_string(),
        ));
    }
    Ok(params)
}

/// Return the first known cdc address reachable from `local_ip`. Binding the source
/// address matters: on a multi-uplink box the answer has to come over the campus
/// adapter, not over whichever route is default.
pub fn probe_cdc_servers(local_ip: &str, timeout: Duration) -> Result<String> {
    let mut tried: Vec<String> = Vec::new();
    for host in known_cdc_servers() {
        match campus::bind_probe(local_ip, &host, timeout) {
            Ok(()) => return Ok(host),
            Err(err) => tried.push(format!("{host}: {err}")),
        }
    }
    Err(Error::Msg(format!(
        "no cdc server answered ({})",
        tried.join("; ")
    )))
}

fn probe_portal_hosts() -> Result<String> {
    let client = agent(PORTAL_PROBE_TIMEOUT);
    for base in KNOWN_PORTALS {
        let url = format!("{base}/sdxfailed.jsp");
        let response = match client.get(&url).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(_, response)) => response,
            Err(_) => continue,
        };
        let status = response.status();
        drain(response);
        if status < 500 {
            return Ok(base.to_string());
        }
    }
    Err(Error::Msg("no known portal host answered".to_string()))
}

type School = (String, String, String);

fn probe_redirect(probes: &[String]) -> Result<(String, School)> {
    let probes: Vec<String> = if probes.is_empty() {
        PROBE_URLS.iter().map(|url| url.to_string()).collect()
    } else {
        probes.to_vec()
    };
    let client = agent(REDIRECT_TIMEOUT);
    for url in probes {
        let response = match client.get(&url).set("User-Agent", "Mozilla/5.0").call() {
            Ok(response) => response,
            Err(ureq::Error::Status(_, response)) => response,
            Err(_) => continue,
        };
        let location = response.header("Location").unwrap_or("").to_string();
        let school = school_headers(&response);
        drain(response);
        if location.contains("wlanuserip") {
            // A captive portal may redirect with a relative Location; resolve it
            // against the probe URL so the portal host can be recovered.
            let location = join_url(&url, &location);
            // The redirect usually only carries the terminal addresses; the school
            // is announced by the portal page the redirect points at.
            let school = if school_complete(&school) {
                school
            } else {
                school_from_portal(&location, 3)
            };
            return Ok((location, school));
        }
    }
    Err(Error::Msg(
        "the network did not redirect to a campus portal".to_string(),
    ))
}

/// Split `scheme://authority/rest` without pulling in a URL crate.
pub(crate) fn split_url(url: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() {
        return None;
    }
    Some((
        scheme.to_string(),
        authority.to_string(),
        rest[end..].to_string(),
    ))
}

/// `host:port` for an absolute URL, defaulting the port from the scheme.
pub(crate) fn hostport_of(url: &str) -> Option<String> {
    let (scheme, authority, _) = split_url(url)?;
    if authority.contains(':') {
        return Some(authority);
    }
    let port = if scheme.eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    Some(format!("{authority}:{port}"))
}

/// Resolve a possibly relative `Location` against the URL that produced it.
pub(crate) fn join_url(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.to_string();
    }
    let scheme = split_url(base).map(|(scheme, _, _)| scheme);
    if let Some(rest) = location.strip_prefix("//") {
        return match scheme {
            Some(scheme) => format!("{scheme}://{rest}"),
            None => location.to_string(),
        };
    }
    match split_url(base) {
        Some((scheme, authority, _)) => {
            if location.starts_with('/') {
                format!("{scheme}://{authority}{location}")
            } else {
                let dir = match base.rfind('/') {
                    Some(pos) if pos > scheme.len() + 2 => &base[..pos + 1],
                    _ => return format!("{scheme}://{authority}/{location}"),
                };
                format!("{dir}{location}")
            }
        }
        None => location.to_string(),
    }
}

/// The first `name=<digits and dots>` value in `text`, case-insensitively, matching
/// Go's `(?i)wlanuserip=([0-9.]+)`.
pub(crate) fn query_param(text: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&needle) {
        let start = from + pos + needle.len();
        let value: String = text[start..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if !value.is_empty() {
            return Some(value);
        }
        from = start;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;

    /// Serialises the tests that swap the process-wide cdc address list.
    static LIST: Mutex<()> = Mutex::new(());

    fn list_guard() -> std::sync::MutexGuard<'static, ()> {
        let guard = LIST.lock().unwrap_or_else(|err| err.into_inner());
        reset_known_cdc_servers();
        guard
    }

    /// A tiny HTTP server answering redirects for the discovery probes.
    struct RedirectServer {
        url: String,
        host: String,
        stop: Arc<AtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl RedirectServer {
        fn start(status_line: &'static str, location: Option<&'static str>) -> RedirectServer {
            Self::start_with(status_line, location, "")
        }

        fn start_with(
            status_line: &'static str,
            location: Option<&'static str>,
            extra_headers: &'static str,
        ) -> RedirectServer {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr = listener.local_addr().expect("addr");
            listener.set_nonblocking(true).expect("nonblocking");
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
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
                            let extra = match location {
                                Some(location) => format!("Location: {location}\r\n"),
                                None => String::new(),
                            };
                            let response = format!(
                                "HTTP/1.1 {status_line}\r\n{extra}{extra_headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
                            );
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
            RedirectServer {
                url: format!("http://{addr}"),
                host: format!("{addr}"),
                stop,
                join: Some(join),
            }
        }
    }

    impl Drop for RedirectServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(&self.host);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn listener() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr").to_string();
        (listener, addr)
    }

    #[test]
    fn discover_uses_configured_probes_and_resolves_relative_location() {
        let server = RedirectServer::start(
            "302 Found",
            Some("/qs/index_gz.jsp?wlanacip=1.2.3.4&wlanuserip=5.6.7.8"),
        );
        // The cdc server is explicit here: discovery no longer borrows anything from
        // the official client's files, so a test cannot rely on them being present.
        let params = discover_portal_with(
            "",
            "",
            "",
            "121.8.177.212:7001",
            &[format!("{}/generate_204", server.url)],
        )
        .expect("discover");
        assert_eq!(params.portal_base, server.url);
        assert_eq!(params.wlan_ac_ip, "1.2.3.4");
        assert_eq!(params.wlan_user_ip, "5.6.7.8");
        assert!(params.redirect.known(), "the redirect was not recorded");
    }

    #[test]
    fn the_portal_announces_the_school_in_the_redirect() {
        let server = RedirectServer::start_with(
            "302 Found",
            Some("/qs/index_gz.jsp?wlanacip=1.2.3.4&wlanuserip=5.6.7.8"),
            "schoolid: 1000\r\ndomain: portal.example\r\narea: 010\r\n",
        );
        let params = discover_portal_with(
            "",
            "",
            "",
            "121.8.177.212:7001",
            &[format!("{}/generate_204", server.url)],
        )
        .expect("discover");
        assert_eq!(params.school_id, "1000");
        assert_eq!(params.domain, "portal.example");
        assert_eq!(params.area, "010");
    }

    #[test]
    fn a_portal_without_the_school_headers_stays_empty() {
        let server = RedirectServer::start(
            "302 Found",
            Some("/qs/index_gz.jsp?wlanacip=1.2.3.4&wlanuserip=5.6.7.8"),
        );
        let params = discover_portal_with(
            "",
            "",
            "",
            "121.8.177.212:7001",
            &[format!("{}/generate_204", server.url)],
        )
        .expect("discover");
        assert!(params.school_id.is_empty());
        assert!(params.domain.is_empty());
        assert!(params.area.is_empty());
    }

    #[test]
    fn probe_cdc_servers_picks_the_reachable_one() {
        let _guard = list_guard();
        // The built-in list points at real hosts; this test needs its own.
        let (listener, addr) = listener();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => drop(stream),
                    Err(_) => break,
                }
            }
        });
        set_known_cdc_servers(&["127.0.0.1:1", &addr]);
        let got = probe_cdc_servers("127.0.0.1", Duration::from_millis(500)).expect("probe");
        assert_eq!(got, addr);
    }

    #[test]
    fn probe_cdc_servers_reports_every_attempt() {
        let _guard = list_guard();
        set_known_cdc_servers(&["127.0.0.1:1", "127.0.0.1:2"]);
        let err = probe_cdc_servers("127.0.0.1", Duration::from_millis(200))
            .expect_err("nothing answers, so this must fail");
        let message = err.to_string();
        for host in ["127.0.0.1:1", "127.0.0.1:2"] {
            assert!(
                message.contains(host),
                "error should name {host}: {message}"
            );
        }
    }

    #[test]
    fn discover_portal_refuses_an_unknown_cdc_server() {
        let _guard = list_guard();
        set_known_cdc_servers(&["127.0.0.1:1"]);
        // No redirect is produced by a closed loopback port either, so discovery
        // cannot recover a cdc address on its own.
        let err = discover_portal_with(
            "172.18.80.48",
            "183.3.151.148",
            "http://127.0.0.1:9",
            "",
            &[],
        )
        .expect_err("no cdc server can be found");
        let message = err.to_string();
        assert!(message.contains("cdc server"), "message: {message}");
        assert!(
            !message.contains("no Host in request URL"),
            "must not leak the URL-level error: {message}"
        );
    }

    #[test]
    fn online_from_binds_the_source_address() {
        let server = RedirectServer::start("204 No Content", None);
        assert!(
            online_from("127.0.0.1", std::slice::from_ref(&server.url)),
            "a loopback listener answering 204 must count as online"
        );
        assert!(
            !online_from("192.0.2.77", std::slice::from_ref(&server.url)),
            "an address this machine does not own must not fall back to the default route"
        );
    }

    #[test]
    fn split_url_and_join_url_handle_relative_locations() {
        assert_eq!(
            split_url("http://125.88.59.131:10001/?a=1"),
            Some((
                "http".to_string(),
                "125.88.59.131:10001".to_string(),
                "/?a=1".to_string()
            ))
        );
        assert_eq!(split_url("not a url"), None);
        assert_eq!(
            join_url("http://1.2.3.4/generate_204", "/qs/index_gz.jsp?a=1"),
            "http://1.2.3.4/qs/index_gz.jsp?a=1"
        );
        assert_eq!(
            join_url("http://1.2.3.4/a/generate_204", "portal?x=1"),
            "http://1.2.3.4/a/portal?x=1"
        );
        assert_eq!(
            join_url("http://1.2.3.4/", "http://5.6.7.8/?wlanuserip=1.1.1.1"),
            "http://5.6.7.8/?wlanuserip=1.1.1.1"
        );
    }

    #[test]
    fn hostport_of_defaults_the_port() {
        assert_eq!(
            hostport_of("http://1.2.3.4/x").as_deref(),
            Some("1.2.3.4:80")
        );
        assert_eq!(
            hostport_of("https://1.2.3.4:8443/x").as_deref(),
            Some("1.2.3.4:8443")
        );
        assert_eq!(hostport_of("garbage"), None);
    }

    #[test]
    fn query_param_reads_the_first_numeric_value() {
        assert_eq!(
            query_param("?WLANUSERIP=172.18.80.48&wlanacip=1.2.3.4", "wlanuserip").as_deref(),
            Some("172.18.80.48")
        );
        assert_eq!(query_param("wlanuserip=&x=1", "wlanuserip"), None);
        assert_eq!(
            query_param("<meta url=http://1.2.3.4/?wlanacip=10.0.0.1>", "wlanacip").as_deref(),
            Some("10.0.0.1")
        );
    }
}

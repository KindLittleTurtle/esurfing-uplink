//! The cdc-http-pap client: handshake, ticket, login, keepalive, logout.
//!
//! Ported one-for-one from `internal/portal/cdc.go`.
//!
//! Flow: ticket.cgi (algo handshake, plaintext) -> ticket.cgi (encrypted ticket
//! request) -> auth.cgi (encrypted login) -> keep.cgi heartbeat (encrypted) ->
//! term.cgi (encrypted).
//!
//! The handshake answer ("ZSM") assigns this client-id a cipher id; every later
//! request body is that cipher's ciphertext in uppercase hex, and the reply is hex
//! too.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use md5::{Digest, Md5};

use crate::portal::crypto::{algo_family, algo_supported, decrypt_body, encrypt_body};
use crate::{noop_logger, Error, Logger, Result};

pub const USER_AGENT: &str = "CCTP/WinSVR5/1068";
pub const ZERO_ALGO_ID: &str = "00000000-0000-0000-0000-000000000000";

/// How many times the handshake re-asks for a cipher this build implements.
const HANDSHAKE_ATTEMPTS: usize = 16;

/// How many times a ticket request may be answered with a fresh algorithm module.
const TICKET_ATTEMPTS: usize = 4;

pub struct CdcClient {
    pub server: String,
    pub params: String,
    pub school_id: String,
    pub domain: String,
    pub area: String,
    pub client_id: String,
    pub algo_id: String,
    pub hostname: String,
    pub ipv4: String,
    pub mac: String,
    pub gateway: String,
    pub ostag: String,
    pub keep_retry: u64,
    pub keep_url: String,
    pub term_url: String,
    pub timeout: Duration,
    /// Where the client narrates the handshake. Defaults to silence, like Go's
    /// `NewCDCClient` does when it is handed a nil `logf`.
    pub logger: Logger,
    /// The `Sub-Error` header of the last reply, 0 when it carried none.
    ///
    /// The portal answers a refused login with `Error-Code 102` and puts the
    /// reason in `Sub-Error`: 13012000 is a wrong account or password, 13016000
    /// an unknown account, 13014000 too many terminals. Without it a 102 cannot
    /// be told apart from "this terminal already has a session".
    last_sub: std::cell::Cell<i32>,
}

impl CdcClient {
    pub fn new(
        server: &str,
        params: &str,
        school_id: &str,
        domain: &str,
        area: &str,
        client_id: &str,
    ) -> Self {
        CdcClient {
            server: server.to_string(),
            params: params.to_string(),
            school_id: school_id.to_string(),
            domain: domain.to_string(),
            area: area.to_string(),
            client_id: client_id.to_string(),
            algo_id: ZERO_ALGO_ID.to_string(),
            hostname: os_hostname(),
            ipv4: String::new(),
            mac: String::new(),
            gateway: String::new(),
            ostag: "Windows".to_string(),
            keep_retry: 0,
            keep_url: String::new(),
            term_url: String::new(),
            timeout: Duration::from_secs(20),
            logger: noop_logger(),
            last_sub: std::cell::Cell::new(0),
        }
    }

    /// The `Sub-Error` the portal sent with the last reply, 0 when it sent none.
    pub fn last_sub_error(&self) -> i32 {
        self.last_sub.get()
    }

    /// Fill the fields the portal expects inside the request payloads.
    pub fn set_terminal(&mut self, ipv4: &str, mac: &str, gateway: &str) {
        if !ipv4.is_empty() {
            self.ipv4 = ipv4.to_string();
        }
        if !mac.is_empty() {
            self.mac = mac.to_string();
        }
        if !gateway.is_empty() {
            self.gateway = gateway.to_string();
        }
    }

    fn log(&self, line: &str) {
        (self.logger)(line);
    }

    /// A fresh agent per request: the Go transport disables keep-alives and the
    /// portal answers `Connection: close` anyway.
    fn agent(&self) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout(self.timeout)
            .timeout_connect(self.timeout)
            .redirects(10)
            .build()
    }

    /// Resolve a request target the way Go's `rawPost` does: an empty or
    /// scheme-less target hangs off the configured server, and the terminal
    /// parameters are appended when the caller did not bring its own query.
    fn resolve_target(&self, target: &str) -> String {
        let mut url = if target.is_empty() {
            format!("http://{}", self.server)
        } else if !target.starts_with("http") {
            format!("http://{}{}", self.server, target)
        } else {
            target.to_string()
        };
        if !self.params.is_empty() && !url.contains('?') {
            url.push('?');
            url.push_str(&self.params);
        }
        url
    }

    /// Send a body exactly as given and return the reply bytes plus Error-Code.
    fn raw_post(&self, target: &str, body: &[u8]) -> Result<(Vec<u8>, i32)> {
        if self.server.trim().is_empty() {
            // Without this the request would be built as "http:///ticket.cgi?...",
            // which is cryptic and easy to mistake for a protocol problem.
            return Err(Error::Config(
                "the cdc server address is unknown; set \"cdc_server\" in the instance \
                 (for example 121.8.177.212:7001)"
                    .to_string(),
            ));
        }
        let url = self.resolve_target(target);
        let checksum = crate::portal::crypto::hex_upper(&Md5::digest(body));
        let request = self
            .agent()
            .post(&url)
            .set("User-Agent", USER_AGENT)
            .set("Connection", "close")
            .set("Content-Type", "text/xml")
            .set("Algo-ID", &self.algo_id)
            .set("Client-ID", &self.client_id)
            .set("CDC-Checksum", &checksum)
            .set("CDC-SchoolId", &self.school_id)
            .set("CDC-Domain", &self.domain)
            .set("CDC-Area", &self.area);
        // Go's client returns an ordinary response for any status and reads the
        // Error-Code header out of it; ureq reports 4xx/5xx as `Error::Status`, so
        // unwrap that back into a response instead of treating it as transport.
        let response = match request.send_bytes(body) {
            Ok(response) => response,
            Err(ureq::Error::Status(_, response)) => response,
            Err(err) => return Err(Error::Http(format!("POST {url}: {err}"))),
        };
        let code = match response.header("Error-Code") {
            Some(value) => parse_error_code(value),
            None => -1,
        };
        // The reason behind a refusal lives here: the official client reads
        // `Sub-Error` before `Error-Code` and shows its text.
        let sub = match response.header("Sub-Error") {
            Some(value) => parse_error_code(value),
            None => 0,
        };
        self.last_sub.set(sub);
        let mut reply = Vec::new();
        response
            .into_reader()
            .read_to_end(&mut reply)
            .map_err(Error::Io)?;
        Ok((reply, code))
    }

    /// Encrypt the payload with the assigned cipher, post it, and decrypt the reply.
    fn call(&mut self, path: &str, xml: &str) -> Result<(String, i32)> {
        let body = encrypt_body(&self.algo_id, xml.as_bytes())?;
        let (reply, code) = self.raw_post(path, body.as_bytes())?;
        if is_zsm(&reply) {
            if let Some(id) = parse_zsm_algo_id(&reply) {
                if !id.is_empty() && id != self.algo_id {
                    self.log(&format!(
                        "portal reassigned Algo-ID {} ({})",
                        id,
                        algo_family(&id)
                    ));
                    self.algo_id = id;
                }
            }
            return Ok(("<algorithm-module>".to_string(), code));
        }
        if reply.is_empty() {
            return Ok((String::new(), code));
        }
        let text = decrypt_body(&self.algo_id, &reply)
            .map_err(|err| Error::Crypto(format!("decrypting the portal reply: {err}")))?;
        Ok((text, code))
    }

    fn now(&self) -> String {
        crate::clock::now_text()
    }

    fn ticket_body(&self) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<request>\n    \
             <user-agent>{USER_AGENT}</user-agent>\n    \
             <client-id>{}</client-id>\n    \
             <local-time>{}</local-time>\n    \
             <host-name>{}</host-name>\n    \
             <ipv4>{}</ipv4>\n    \
             <ipv6></ipv6>\n    \
             <mac>{}</mac>\n    \
             <ostag>{}</ostag>\n    \
             <gwip>{}</gwip>\n</request>\n",
            xml_escape(&self.client_id),
            self.now(),
            xml_escape(&self.hostname),
            xml_escape(&self.ipv4),
            xml_escape(&self.mac),
            xml_escape(&self.ostag),
            xml_escape(&self.gateway),
        )
    }

    fn login_body(&self, user: &str, pass: &str, ticket: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<request>\n    \
             <user-agent>{USER_AGENT}</user-agent>\n    \
             <client-id>{}</client-id>\n    \
             <ticket>{}</ticket>\n    \
             <local-time>{}</local-time>\n    \
             <userid>{}</userid>\n    \
             <passwd>{}</passwd>\n</request>\n",
            xml_escape(&self.client_id),
            xml_escape(ticket),
            self.now(),
            xml_escape(user),
            xml_escape(pass),
        )
    }

    fn keep_body(&self, ticket: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<request>\n    \
             <user-agent>{USER_AGENT}</user-agent>\n    \
             <client-id>{}</client-id>\n    \
             <local-time>{}</local-time>\n    \
             <host-name>{}</host-name>\n    \
             <ipv4>{}</ipv4>\n    \
             <ticket>{}</ticket>\n    \
             <ipv6></ipv6>\n    \
             <mac>{}</mac>\n    \
             <ostag>{}</ostag>\n</request>\n",
            xml_escape(&self.client_id),
            self.now(),
            xml_escape(&self.hostname),
            xml_escape(&self.ipv4),
            xml_escape(ticket),
            xml_escape(&self.mac),
            xml_escape(&self.ostag),
        )
    }

    /// Get a cipher assignment this build supports. The portal rotates through a
    /// small pool of algorithm ids (including ids whose ciphers are not in the
    /// public table), so an unsupported assignment simply means "ask again with a
    /// fresh client-id".
    pub fn handshake(&mut self) -> Result<()> {
        for attempt in 0..HANDSHAKE_ATTEMPTS {
            if attempt > 0 {
                self.client_id = new_uuid();
                self.algo_id = ZERO_ALGO_ID.to_string();
            }
            let (reply, code) = self.raw_post("/ticket.cgi", ZERO_ALGO_ID.as_bytes())?;
            let id = parse_zsm_algo_id(&reply);
            let id = match id {
                Some(id) if !id.is_empty() => id,
                _ => {
                    if code == 12 {
                        return Err(Error::TerminalBound(
                            "handshake: the portal still binds this terminal to another session \
                             (Error-Code 12)"
                                .to_string(),
                        ));
                    }
                    return Err(Error::Msg(format!(
                        "portal handshake returned Error-Code {code} without an algorithm module"
                    )));
                }
            };
            self.log(&format!(
                "portal assigned Algo-ID {} ({})",
                id,
                algo_family(&id)
            ));
            if algo_supported(&id) {
                self.algo_id = id;
                return Ok(());
            }
            self.log(&format!(
                "algo {} is not in the cipher table, asking for another assignment",
                id
            ));
        }
        Err(Error::Msg(
            "the portal never assigned a cipher this client implements".to_string(),
        ))
    }

    /// Ask for a login ticket.
    pub fn get_ticket(&mut self) -> Result<String> {
        for _ in 0..TICKET_ATTEMPTS {
            let (text, code) = self.call("/ticket.cgi", &self.ticket_body())?;
            if let Some(ticket) = tag_value(&text, "ticket", true) {
                return Ok(ticket);
            }
            if text == "<algorithm-module>" {
                self.handshake()?;
                continue;
            }
            let failure = describe_cdc_failure("ticket", code, &text);
            if code == 1 {
                // The portal answered but did not understand the body. Name the
                // algorithm: that is the one fact needed to tell a bad cipher from a
                // genuine refusal, and the answer used to hide a broken cipher family
                // behind a vague "refused".
                return Err(Error::Rejected(format!(
                    "the portal refused the request: {failure} (algorithm {})",
                    algo_family(&self.algo_id)
                )));
            }
            return Err(failure);
        }
        Err(Error::Msg(
            "ticket: the portal kept answering with algorithm modules".to_string(),
        ))
    }

    /// Authenticate and record the keepalive schedule the portal hands back.
    pub fn login(&mut self, user: &str, pass: &str, ticket: &str) -> Result<()> {
        let (mut text, mut code) = self.call("/auth.cgi", &self.login_body(user, pass, ticket))?;
        if text == "<algorithm-module>" {
            self.handshake()?;
            let again = self.call("/auth.cgi", &self.login_body(user, pass, ticket))?;
            text = again.0;
            code = again.1;
        }
        // A refused login carries its reason in `Sub-Error`: 102 alone only says
        // "the portal would not take this login". Read it before anything else so
        // a wrong password is not mistaken for another client's session.
        if code != 0 {
            if let Some((reason, fatal)) = sub_error_reason(self.last_sub.get()) {
                let text = format!(
                    "auth: {reason} (Error-Code {code}, Sub-Error {})",
                    self.last_sub.get()
                );
                return Err(if fatal {
                    Error::Rejected(text)
                } else {
                    Error::Msg(text)
                });
            }
        }
        if text.contains("<error>") {
            return Err(describe_cdc_failure("auth", code, &text));
        }
        if code == 102 {
            return Err(Error::AlreadyOnline(
                "auth: this terminal already has a session on the portal (Error-Code 102)"
                    .to_string(),
            ));
        }
        if code != 0 {
            return Err(describe_cdc_failure("auth", code, &text));
        }
        if let Some(value) = tag_number(&text, "keep-retry") {
            if let Ok(n) = value.parse::<u64>() {
                if n > 0 {
                    self.keep_retry = n;
                }
            }
        }
        if let Some(value) = tag_value(&text, "keep-url", false) {
            self.keep_url = value.trim().to_string();
        }
        if let Some(value) = tag_value(&text, "term-url", false) {
            self.term_url = value.trim().to_string();
        }
        Ok(())
    }

    /// Send one heartbeat to the keepalive endpoint the login reply named.
    pub fn keep(&mut self, ticket: &str) -> Result<()> {
        let (text, code) = self.call(&self.keep_url.clone(), &self.keep_body(ticket))?;
        if code != 0 {
            return Err(Error::Msg(format!("keepalive returned Error-Code {code}")));
        }
        if let Some(value) = tag_number(&text, "interval") {
            if let Ok(n) = value.parse::<u64>() {
                if n > 0 {
                    self.keep_retry = n;
                }
            }
        }
        Ok(())
    }

    /// Log the terminal out. The term address normally comes back with the login
    /// reply, but a session the gateway opened for an earlier run has to be ended
    /// without one: a ticket is enough, and term.cgi sits next to ticket.cgi.
    pub fn term(&mut self, ticket: &str) -> Result<()> {
        let mut target = self.term_url.clone();
        if target.trim().is_empty() {
            target = "/term.cgi".to_string();
        }
        let (_, code) = self.call(&target, &self.keep_body(ticket))?;
        if code != 0 && code != 1 {
            return Err(Error::Msg(format!("logout returned Error-Code {code}")));
        }
        Ok(())
    }

    /// Keeps the session alive until `stop` is set or a beat fails; reports why it
    /// gave up. A keep request refused while the link is still usable must not be
    /// treated like a dropped session, so the error travels to the caller.
    pub fn keep_alive(&mut self, ticket: &str, stop: &AtomicBool) -> Result<()> {
        let mut interval = self.keep_retry;
        if interval == 0 {
            interval = 20;
        }
        if interval > 60 {
            interval = 60;
        }
        let mut deadline = Instant::now() + Duration::from_secs(interval);
        loop {
            if stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                if let Err(err) = self.keep(ticket) {
                    self.log(&format!("keepalive failed: {err}"));
                    return Err(err);
                }
                let mut next = self.keep_retry;
                if next == 0 {
                    next = 20;
                }
                deadline = Instant::now() + Duration::from_secs(next);
                continue;
            }
            // Slice the wait so a stop request is noticed promptly rather than at
            // the end of a full interval.
            let left = deadline - now;
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }
}

fn parse_error_code(value: &str) -> i32 {
    let value = value.trim();
    let (negative, digits) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return -1;
    }
    match digits[..end].parse::<i32>() {
        Ok(number) => {
            if negative {
                -number
            } else {
                number
            }
        }
        Err(_) => -1,
    }
}

/// Whether the reply is the handshake's algorithm module instead of a body.
fn is_zsm(bytes: &[u8]) -> bool {
    bytes.len() > 64 && bytes.starts_with(b"001")
}

/// Extract the 36-character algorithm id from a ZSM frame.
pub fn parse_zsm_algo_id(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 6 || !bytes.starts_with(b"001") {
        return None;
    }
    let mut i = 3;
    i += 1 + usize::from(bytes[i]);
    if i >= bytes.len() {
        return None;
    }
    let len = usize::from(bytes[i]);
    i += 1;
    if i + len > bytes.len() || len != 36 {
        return None;
    }
    std::str::from_utf8(&bytes[i..i + len])
        .ok()
        .map(str::to_string)
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// Turn the portal's `Sub-Error` into a sentence and say whether it is fatal.
///
/// The texts follow the official client's own message table
/// (`ErrorView/js/GDWinErrContent.js`), so a user sees what the client would
/// have shown. `true` means trying again with the same settings cannot help,
/// and the worker should wait instead of hammering the portal.
fn sub_error_reason(sub: i32) -> Option<(&'static str, bool)> {
    let reason = match sub {
        13001000 => ("the portal rejected the authentication request", false),
        13003000 => ("the authentication server is busy", false),
        13004000 => (
            "the portal refused the login; the account may be in arrears or suspended",
            true,
        ),
        13005000 => ("the authentication request timed out", false),
        13012000 => ("the portal says the account or the password is wrong", true),
        13014000 => (
            "this account already uses as many terminals as it may",
            false,
        ),
        13015000 => ("the account balance is too low to sign in", true),
        13016000 => ("the portal says this account does not exist", true),
        13017000 => ("the account is in arrears", true),
        13018000 => (
            "this account may not sign in with this kind of dial-up connection",
            true,
        ),
        13019000 => (
            "this account may not sign in from this kind of terminal",
            true,
        ),
        13020000 | 13021000 => ("the trial period for this account has ended", true),
        13022000 => ("the trial time for today is used up", true),
        11010000 => (
            "the portal could not find the service gateway for this account",
            false,
        ),
        11064000 => (
            "the portal wants this account to wait half an hour between logins",
            true,
        ),
        _ => return None,
    };
    Some(reason)
}

fn describe_cdc_failure(stage: &str, code: i32, body: &str) -> Error {
    if code < 0 {
        return Error::Msg(format!(
            "{stage}: the portal sent no Error-Code header (expected a cdc portal)"
        ));
    }
    let hint = if stage == "auth" {
        match code {
            // The official client shows this one as subcode + 140000: the account
            // and the password did not match.
            100 => " (the portal says the account or the password is wrong)",
            12 => {
                " (this terminal is bound to another client; it frees up about three minutes after that client stopped)"
            }
            105 => " (the portal wants the account in its phone-number form)",
            _ => "",
        }
    } else {
        ""
    };
    if body.is_empty() {
        return Error::Msg(format!(
            "{stage}: portal returned Error-Code {code}{hint} with an empty body"
        ));
    }
    Error::Msg(format!(
        "{stage}: portal returned Error-Code {code}{hint}: {}",
        truncate(body.as_bytes(), 200)
    ))
}

/// Shorten for logging without ever splitting a UTF-8 rune.
fn truncate(bytes: &[u8], n: usize) -> String {
    if bytes.len() <= n {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut end = n;
    while end > 0 && !valid_boundary(bytes, end) {
        end -= 1;
    }
    format!("{}…", String::from_utf8_lossy(&bytes[..end]))
}

fn valid_boundary(bytes: &[u8], index: usize) -> bool {
    match bytes.get(index) {
        // A continuation byte here means the cut lands inside a rune.
        Some(&b) => b & 0xC0 != 0x80,
        None => true,
    }
}

/// Read the payload of one `<tag> … </tag>` element.
///
/// The controller writes these across lines and wraps addresses in CDATA, so a
/// scan has to skip whitespace and the CDATA opener. `closed` keeps the old
/// behaviour of the `<ticket>` pattern, which only matched when the closing tag
/// followed; the address elements were always read up to the first delimiter.
fn tag_value(text: &str, tag: &str, closed: bool) -> Option<String> {
    let open = format!("<{tag}>");
    let after = text.find(&open)? + open.len();
    let rest = text[after..].trim_start();
    let rest = match rest.strip_prefix("<![CDATA[") {
        Some(inner) => inner.trim_start(),
        None => rest,
    };
    let end = rest
        .find(|c: char| c == '<' || c == ']' || c.is_whitespace())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    if closed {
        let close = format!("</{tag}>");
        if !rest[end..].trim_start().starts_with(&close) {
            return None;
        }
    }
    Some(rest[..end].to_string())
}

/// Read a decimal payload such as `<keep-retry> 20 </keep-retry>`.
fn tag_number(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let after = text.find(&open)? + open.len();
    let rest = text[after..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    if end == 0 || !rest[end..].trim_start().starts_with(&close) {
        return None;
    }
    Some(rest[..end].to_string())
}

fn new_uuid() -> String {
    uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase()
}

fn os_hostname() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                return value;
            }
        }
    }
    "localhost".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicBool as StdAtomicBool;
    use std::sync::Arc;
    use std::thread::JoinHandle;

    /// The TEA-CBC assignment the vendor fixture in `cdc_test.go` uses.
    const FIXTURE_ALGO: &str = "03F8A638-5C23-418B-972C-A2BA6927EF77";

    #[allow(dead_code)]
    struct Req {
        method: String,
        path: String,
        query: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Req {
        fn header(&self, name: &str) -> Option<&str> {
            let want = name.to_ascii_lowercase();
            self.headers
                .iter()
                .find(|(key, _)| *key == want)
                .map(|(_, value)| value.as_str())
        }

        fn host_url(&self) -> String {
            format!("http://{}", self.header("host").unwrap_or("127.0.0.1"))
        }
    }

    struct Resp {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Resp {
        fn ok(body: impl Into<Vec<u8>>) -> Resp {
            Resp {
                status: 200,
                headers: vec![("Error-Code".to_string(), "0".to_string())],
                body: body.into(),
            }
        }

        fn with_code(code: i32, body: impl Into<Vec<u8>>) -> Resp {
            Resp {
                status: 200,
                headers: vec![("Error-Code".to_string(), code.to_string())],
                body: body.into(),
            }
        }

        /// A refusal the way the portal sends it: 102 plus the reason in
        /// `Sub-Error`.
        fn refused(code: i32, sub: i32) -> Resp {
            Resp {
                status: 200,
                headers: vec![
                    ("Error-Code".to_string(), code.to_string()),
                    ("Sub-Error".to_string(), sub.to_string()),
                ],
                body: Vec::new(),
            }
        }

        fn not_found() -> Resp {
            Resp {
                status: 404,
                headers: vec![("Error-Code".to_string(), "0".to_string())],
                body: Vec::new(),
            }
        }
    }

    struct FakePortal {
        #[allow(dead_code)] // kept so the fixture reads like the Go one
        url: String,
        host: String,
        stop: Arc<StdAtomicBool>,
        join: Option<JoinHandle<()>>,
    }

    impl FakePortal {
        fn start<F>(handler: F) -> FakePortal
        where
            F: Fn(&Req) -> Resp + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake portal");
            let addr = listener.local_addr().expect("local addr");
            listener.set_nonblocking(true).expect("nonblocking");
            let stop = Arc::new(StdAtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let handler: Arc<dyn Fn(&Req) -> Resp + Send + Sync> = Arc::new(handler);
            let join = std::thread::spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => serve_one(stream, handler.as_ref()),
                        Err(ref err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            FakePortal {
                url: format!("http://{addr}"),
                host: format!("{addr}"),
                stop,
                join: Some(join),
            }
        }
    }

    impl Drop for FakePortal {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            // Wake the accept loop so it notices the flag.
            let _ = TcpStream::connect(&self.host);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn serve_one(mut stream: TcpStream, handler: &dyn Fn(&Req) -> Resp) {
        // Accepted sockets inherit the listener's non-blocking flag on Windows.
        // Reading the request must wait for the bytes, or a request that arrives
        // a moment late is answered by a reset (WSAECONNRESET) instead.
        let _ = stream.set_nonblocking(false);
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(pos) = find(&buf, b"\r\n\r\n") {
                break pos + 4;
            }
            match stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => return,
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or_default().to_string();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let target = parts.next().unwrap_or_default().to_string();
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path.to_string(), query.to_string()),
            None => (target.clone(), String::new()),
        };
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
            }
        }
        let want: usize = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .and_then(|(_, value)| value.parse().ok())
            .unwrap_or(0);
        let mut body = buf[head_end..].to_vec();
        while body.len() < want {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => body.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
        body.truncate(want);
        let request = Req {
            method,
            path,
            query,
            headers,
            body,
        };
        let resp = handler(&request);
        let reason = match resp.status {
            200 => "OK",
            302 => "Found",
            404 => "Not Found",
            _ => "Unknown",
        };
        let mut out = format!("HTTP/1.1 {} {reason}\r\n", resp.status);
        for (name, value) in &resp.headers {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
        out.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            resp.body.len()
        ));
        let _ = stream.write_all(out.as_bytes());
        let _ = stream.write_all(&resp.body);
        let _ = stream.flush();
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn zsm_frame(algo: &str, signature_len: u8) -> Vec<u8> {
        let mut frame = b"001".to_vec();
        frame.push(signature_len);
        frame.extend(std::iter::repeat(b'b').take(usize::from(signature_len)));
        frame.push(algo.len() as u8);
        frame.extend_from_slice(algo.as_bytes());
        frame
    }

    fn client(server: &str) -> CdcClient {
        let mut client = CdcClient::new(server, "", "1000", "portal.example", "010", "");
        client.set_terminal("172.18.80.48", "a4:fa:76:44:ba:e8", "172.18.87.254");
        client
    }

    #[test]
    fn parse_zsm_algo_id_lengths() {
        let algo = "4FE47EF4-1BDC-43DE-AF53-4D6C30DA9ACD";
        for signature_len in [64u8, 96, 128] {
            let mut frame = b"001".to_vec();
            frame.push(signature_len);
            frame.extend(std::iter::repeat(b'a').take(usize::from(signature_len)));
            frame.push(algo.len() as u8);
            frame.extend_from_slice(algo.as_bytes());
            frame.extend_from_slice(b"rest");
            assert_eq!(
                parse_zsm_algo_id(&frame).as_deref(),
                Some(algo),
                "sig len {signature_len}"
            );
        }
        assert_eq!(parse_zsm_algo_id(b"002nope"), None);
    }

    #[test]
    fn cdc_encrypted_flow() {
        let algo = FIXTURE_ALGO;
        let checksum = Arc::new(std::sync::Mutex::new(String::new()));
        let algo_seen = Arc::new(std::sync::Mutex::new(String::new()));
        let recorded_checksum = Arc::clone(&checksum);
        let recorded_algo = Arc::clone(&algo_seen);
        let portal = FakePortal::start(move |req| {
            if let Some(value) = req.header("cdc-checksum") {
                *recorded_checksum.lock().expect("lock") = value.to_string();
            }
            if let Some(value) = req.header("algo-id") {
                *recorded_algo.lock().expect("lock") = value.to_string();
            }
            if req.path == "/ticket.cgi" && req.body == ZERO_ALGO_ID.as_bytes() {
                return Resp::ok(zsm_frame(algo, 64));
            }
            if req.path == "/ticket.cgi" {
                let plain = match decrypt_body(algo, &req.body) {
                    Ok(plain) => plain,
                    Err(err) => panic!("ticket request not decryptable: {err}"),
                };
                assert!(
                    plain.contains("<gwip>"),
                    "ticket request lost the gateway: {plain}"
                );
                let reply = encrypt_body(
                    algo,
                    b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
                      <response><ticket>cafebabe</ticket><expire>1</expire></response>",
                )
                .expect("encrypt ticket reply");
                return Resp::ok(reply);
            }
            if req.path == "/auth.cgi" {
                let plain = decrypt_body(algo, &req.body).expect("login request decryptable");
                assert!(
                    plain.contains("<ticket>cafebabe</ticket>"),
                    "login payload lost the ticket: {plain}"
                );
                assert!(
                    plain.contains("<userid>13800000000</userid>"),
                    "login payload lost the user: {plain}"
                );
                let base = req.host_url();
                let reply = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><response>\
                     <userid>13800000000</userid><keep-retry>7</keep-retry>\
                     <keep-url><![CDATA[{base}/keep.cgi]]></keep-url>\
                     <term-url><![CDATA[{base}/term.cgi]]></term-url></response>"
                );
                let enc = encrypt_body(algo, reply.as_bytes()).expect("encrypt login reply");
                return Resp::ok(enc);
            }
            if req.path == "/keep.cgi" {
                let enc = encrypt_body(algo, b"<response><interval>9</interval></response>")
                    .expect("encrypt keep reply");
                return Resp::ok(enc);
            }
            Resp::not_found()
        });

        let mut client = client(&portal.host);
        client.handshake().expect("handshake");
        assert_eq!(client.algo_id, algo);

        let ticket = client.get_ticket().expect("ticket");
        assert_eq!(ticket, "cafebabe");

        client
            .login("13800000000", "secret", &ticket)
            .expect("login");
        assert_eq!(client.keep_retry, 7);
        assert!(
            client.keep_url.ends_with("/keep.cgi"),
            "keep-url = {}",
            client.keep_url
        );

        client.keep(&ticket).expect("keep");
        assert_eq!(client.keep_retry, 9, "interval from heartbeat not applied");
        let saw_checksum = checksum.lock().expect("lock").clone();
        let saw_algo = algo_seen.lock().expect("lock").clone();
        assert_ne!(saw_checksum, "", "no checksum header");
        assert_eq!(saw_algo, algo);
        assert!(
            saw_checksum.chars().all(|c| c.is_ascii_hexdigit()),
            "checksum is not hex: {saw_checksum}"
        );
    }

    #[test]
    fn login_reports_an_existing_session() {
        let algo = FIXTURE_ALGO;
        let portal = FakePortal::start(move |req| match req.path.as_str() {
            "/ticket.cgi" if req.body == ZERO_ALGO_ID.as_bytes() => Resp::ok(zsm_frame(algo, 64)),
            "/auth.cgi" => Resp::with_code(102, b""),
            _ => Resp::with_code(0, b""),
        });

        let mut client = client(&portal.host);
        client.handshake().expect("handshake");
        let err = client
            .login("13800000000", "secret", "cafebabe")
            .expect_err("a session that already exists must be reported");
        assert!(
            matches!(err, Error::AlreadyOnline(_)),
            "want AlreadyOnline, got {err}"
        );
        assert!(err.to_string().contains("102"), "message: {err}");
    }

    #[test]
    fn login_reads_the_sub_error() {
        let algo = FIXTURE_ALGO;
        // 13012000 is a wrong password, 13016000 an unknown account and
        // 13014000 too many terminals. The first two are final, the third is
        // worth another try later, so only the first two count as rejections.
        for (sub, want_reason, fatal) in [
            (13012000, "the account or the password is wrong", true),
            (13016000, "does not exist", true),
            (13014000, "as many terminals", false),
        ] {
            let portal = FakePortal::start(move |req| match req.path.as_str() {
                "/ticket.cgi" if req.body == ZERO_ALGO_ID.as_bytes() => {
                    Resp::ok(zsm_frame(algo, 64))
                }
                "/auth.cgi" => Resp::refused(102, sub),
                _ => Resp::with_code(0, b""),
            });

            let mut client = client(&portal.host);
            client.handshake().expect("handshake");
            let err = client
                .login("13800000000", "secret", "cafebabe")
                .expect_err("a refused login must be reported");

            assert_eq!(client.last_sub_error(), sub);
            let text = err.to_string();
            assert!(text.contains(want_reason), "sub {sub}: {text}");
            assert!(
                text.contains("102") && text.contains(&sub.to_string()),
                "sub {sub}: {text}"
            );
            // The reason must not be mistaken for another client's session.
            assert!(!text.contains("existing session"), "sub {sub}: {text}");
            assert_eq!(err.is_rejected(), fatal, "sub {sub}: {text}");
        }
    }

    #[test]
    fn ticket_refusal_is_typed() {
        let algo = FIXTURE_ALGO;
        let portal = FakePortal::start(move |req| {
            if req.path == "/ticket.cgi" && req.body == ZERO_ALGO_ID.as_bytes() {
                return Resp::ok(zsm_frame(algo, 64));
            }
            // Every real ticket request is turned away.
            Resp::with_code(1, Vec::new())
        });

        let mut client = client(&portal.host);
        client.handshake().expect("handshake");
        let err = client
            .get_ticket()
            .expect_err("a refused ticket request must be reported");
        assert!(
            matches!(err, Error::Rejected(_)),
            "want Rejected, got {err}"
        );
    }

    #[test]
    fn term_falls_back_to_the_default_path() {
        let algo = FIXTURE_ALGO;
        let seen = Arc::new(std::sync::Mutex::new(String::new()));
        let recorded = Arc::clone(&seen);
        let portal = FakePortal::start(move |req| {
            if req.path == "/ticket.cgi" && req.body == ZERO_ALGO_ID.as_bytes() {
                return Resp::ok(zsm_frame(algo, 64));
            }
            if req.path == "/ticket.cgi" {
                let enc = encrypt_body(
                    algo,
                    b"<response><ticket>cafebabe</ticket><expire>1</expire></response>",
                )
                .expect("encrypt ticket reply");
                return Resp::ok(enc);
            }
            if req.path == "/term.cgi" {
                *recorded.lock().expect("lock") = req.path.clone();
            }
            Resp::ok(b"")
        });

        let mut client = client(&portal.host);
        client.handshake().expect("handshake");
        client.get_ticket().expect("ticket");
        // No login happened, so term_url is empty: term must still reach /term.cgi.
        client.term("cafebabe").expect("term");
        assert_eq!(*seen.lock().expect("lock"), "/term.cgi");
    }

    #[test]
    fn handshake_reports_a_terminal_that_belongs_to_another_session() {
        let portal = FakePortal::start(|_req| Resp::with_code(12, b""));
        let mut client = client(&portal.host);
        let err = client
            .handshake()
            .expect_err("Error-Code 12 must be reported");
        assert!(
            matches!(err, Error::TerminalBound(_)),
            "want TerminalBound, got {err}"
        );
        assert!(err.to_string().contains("12"), "message: {err}");
    }

    #[test]
    fn cdc_client_refuses_an_empty_server() {
        let mut client = CdcClient::new(
            "",
            "wlanuserip=172.18.80.48",
            "1000",
            "portal.example",
            "020",
            "test-client",
        );
        let err = client
            .handshake()
            .expect_err("an empty cdc server must fail");
        let message = err.to_string();
        assert!(message.contains("cdc server"), "message: {message}");
        assert!(
            !message.contains("no Host in request URL"),
            "must not leak the URL-level error: {message}"
        );
    }

    #[test]
    fn error_code_header_is_parsed_like_scanf() {
        assert_eq!(parse_error_code("102"), 102);
        assert_eq!(parse_error_code(" 12 "), 12);
        assert_eq!(parse_error_code("-7"), -7);
        assert_eq!(parse_error_code("12abc"), 12);
        assert_eq!(parse_error_code(""), -1);
        assert_eq!(parse_error_code("abc"), -1);
    }

    #[test]
    fn truncate_never_splits_a_rune() {
        let text = "中文中文中文";
        let cut = truncate(text.as_bytes(), 7);
        assert!(cut.ends_with('…'), "cut = {cut}");
        assert_eq!(cut, "中文…");
    }

    #[test]
    fn keep_alive_stops_without_a_beat() {
        let mut client = client("127.0.0.1:1");
        // A long interval means no beat is attempted before the stop flag is seen.
        client.keep_retry = 60;
        let stop = StdAtomicBool::new(true);
        client
            .keep_alive("cafebabe", &stop)
            .expect("stop returns ok");
    }
}

#[cfg(test)]
mod element_tests {
    use super::{tag_number, tag_value};

    /// The controller writes these elements across lines and wraps the
    /// addresses in CDATA; the scanner replaced a set of regular expressions
    /// and has to keep reading exactly the same payloads.
    const BODY: &str = "<body>\n<ticket>\n  ABC123  \n</ticket>\n\
<keep-retry> 15 </keep-retry>\n\
<keep-url>\n<![CDATA[http://10.0.0.1:7001/keepalive?x=1&y=2]]>\n</keep-url>\n\
<term-url><![CDATA[http://h/term.cgi]]></term-url>\n<interval>20</interval>\n</body>";

    #[test]
    fn elements_survive_line_breaks_and_cdata() {
        assert_eq!(tag_value(BODY, "ticket", true).as_deref(), Some("ABC123"));
        assert_eq!(tag_number(BODY, "keep-retry").as_deref(), Some("15"));
        assert_eq!(
            tag_value(BODY, "keep-url", false).as_deref(),
            Some("http://10.0.0.1:7001/keepalive?x=1&y=2")
        );
        assert_eq!(
            tag_value(BODY, "term-url", false).as_deref(),
            Some("http://h/term.cgi")
        );
        assert_eq!(tag_number(BODY, "interval").as_deref(), Some("20"));
    }

    #[test]
    fn a_truncated_element_is_ignored() {
        assert_eq!(tag_value("<ticket>abc", "ticket", true), None);
        assert_eq!(tag_value("<ticket>abc<td>", "ticket", true), None);
        assert_eq!(
            tag_number("<keep-retry>20</keep-interval>", "keep-retry"),
            None
        );
        assert_eq!(tag_number("<interval></interval>", "interval"), None);
        assert_eq!(tag_value("<body></body>", "keep-url", false), None);
    }
}

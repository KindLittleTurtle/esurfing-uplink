//! The browser control panel: an HTTP server on 0.0.0.0:8765 (or state.ui_addr)
//! that serves the embedded web assets and a small JSON API. Port of
//! cmd/esurfing-uplink/ui.go.
//!
//! Fidelity notes: every reply carries the same status code, JSON keys and
//! error strings as the Go panel; `/api/` replies always carry
//! `Cache-Control: no-store`; the session is an opaque 64 hex char token in the
//! `esurfing_uplink_panel` cookie, valid for 12 hours; five failed sign-ins from one
//! host block that host for two minutes.

use std::collections::HashMap;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tiny_http::{Header, Request, Response, Server};

use esurfing_uplink_core::cfg::Config;
use esurfing_uplink_core::error::Error;
use esurfing_uplink_core::netif;
use esurfing_uplink_core::state::{
    Instance, InstancePatch, ERR_ACCOUNT_TAKEN, ERR_ADAPTER_TAKEN, ERR_NOT_FOUND, ERR_NO_ACCOUNT,
    ERR_NO_ADAPTER,
};
use esurfing_uplink_core::web;

use crate::cli::{BUILD_STAMP, VERSION};
use crate::manager::Manager;

/// Cookie that carries the panel session.
const PANEL_COOKIE: &str = "esurfing_uplink_panel";
/// Session lifetime, and the Max-Age of the cookie, in seconds.
const PANEL_SESSION_SECS: u64 = 12 * 60 * 60;
/// Failed sign-ins before a host is blocked.
const PANEL_FAIL_MAX: u32 = 5;
/// How long a host stays blocked after too many failed sign-ins.
const PANEL_FAIL_HOLD: Duration = Duration::from_secs(2 * 60);
/// Largest request body the JSON endpoints accept.
const MAX_BODY: usize = 1 << 16;
/// Address used when the state file does not configure one.
const DEFAULT_PANEL_ADDR: &str = "0.0.0.0:8765";

// ---------------------------------------------------------------------------
// HTTP plumbing
// ---------------------------------------------------------------------------

/// A reply produced by a handler, before it becomes a tiny_http response.
struct Reply {
    code: u16,
    content_type: String,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn text(code: u16, body: impl Into<Vec<u8>>) -> Reply {
        Reply {
            code,
            content_type: "text/plain; charset=utf-8".to_string(),
            extra_headers: Vec::new(),
            body: body.into(),
        }
    }

    /// writeJSON: compact encoding plus the trailing newline of a json Encoder.
    fn json(code: u16, value: &Value) -> Reply {
        let mut body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
        body.push(b'\n');
        Reply {
            code,
            content_type: "application/json; charset=utf-8".to_string(),
            extra_headers: Vec::new(),
            body,
        }
    }

    /// writeErr: `{"ok":false,"error":...,"field":...}`.
    fn err(code: u16, msg: &str, field: &str) -> Reply {
        Reply::json(code, &json!({"ok": false, "error": msg, "field": field}))
    }

    fn header(mut self, name: &str, value: &str) -> Reply {
        self.extra_headers
            .push((name.to_string(), value.to_string()));
        self
    }
}

/// One request, with its body already read and its interesting bits copied out.
struct HttpReq {
    method: String,
    /// Percent-decoded path, without the query string.
    path: String,
    /// Raw query string, without the leading `?`.
    query: String,
    cookie: Option<String>,
    remote: Option<SocketAddr>,
    /// The request body, or the error a read produced.
    body: Result<Vec<u8>, String>,
}

impl HttpReq {
    /// remoteHost: the peer address without its port.
    fn host(&self) -> String {
        match self.remote {
            Some(sa) => sa.ip().to_string(),
            None => String::new(),
        }
    }

    /// isLoopback: the request came from this machine.
    fn is_loopback(&self) -> bool {
        match self.remote {
            Some(sa) => sa.ip().is_loopback(),
            None => false,
        }
    }
}

/// Sends a reply, adding the no-store header for API replies, as the Go
/// middleware does.
fn send(req: Request, no_store: bool, reply: Reply) {
    let mut response = Response::from_data(reply.body).with_status_code(reply.code);
    if let Ok(header) = Header::from_bytes(&b"Content-Type"[..], reply.content_type.as_bytes()) {
        response = response.with_header(header);
    }
    if no_store {
        if let Ok(header) = Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]) {
            response = response.with_header(header);
        }
    }
    for (name, value) in reply.extra_headers {
        if let Ok(header) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response = response.with_header(header);
        }
    }
    let _ = req.respond(response);
}

/// Reads the request body, enforcing the 64 KiB limit of MaxBytesReader.
fn read_body(req: &mut Request) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut reader = req.as_reader().take((MAX_BODY + 1) as u64);
    match reader.read_to_end(&mut body) {
        Ok(_) => {}
        Err(e) => return Err(e.to_string()),
    }
    if body.len() > MAX_BODY {
        return Err("http: request body too large".to_string());
    }
    Ok(body)
}

/// Returns the first cookie called `name`.
fn cookie_value(headers: &[Header], name: &str) -> Option<String> {
    for header in headers {
        if !header.field.equiv("Cookie") {
            continue;
        }
        for part in header.value.as_str().split(';') {
            let part = part.trim();
            if let Some((key, value)) = part.split_once('=') {
                if key.trim() == name {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// Decodes %XX escapes; with `plus_is_space` a `+` becomes a space as well.
fn percent_decode(s: &str, plus_is_space: bool) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push(hi * 16 + lo);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// r.URL.Query().Get(key).
fn query_get(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if percent_decode(raw_key, true) == key {
            return Some(percent_decode(raw_value, true));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Request bodies
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SessionReq {
    #[serde(default)]
    user: String,
    #[serde(default)]
    password: String,
}

#[derive(Deserialize)]
struct AddReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    iface: String,
    #[serde(default)]
    account: String,
    #[serde(default)]
    password: String,
}

#[derive(Deserialize)]
struct UpdateReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    iface: Option<String>,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Deserialize)]
struct IdReq {
    #[serde(default)]
    id: String,
}

#[derive(Deserialize)]
struct EnableReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Deserialize)]
struct ActionReq {
    #[serde(default)]
    id: String,
    #[serde(default)]
    all: bool,
    #[serde(default)]
    force: bool,
}

/// decode(): POST only, 64 KiB body, JSON in. On failure the request is
/// already answered.
fn decode<T: DeserializeOwned>(req: &HttpReq) -> Result<T, Reply> {
    if req.method != "POST" {
        return Err(Reply::err(405, "POST only", ""));
    }
    let body = match &req.body {
        Ok(body) => body,
        Err(msg) => return Err(Reply::err(400, &format!("bad request body: {msg}"), "")),
    };
    serde_json::from_slice::<T>(body)
        .map_err(|e| Reply::err(400, &format!("bad request body: {e}"), ""))
}

/// writeStateErr: the state layer's sentinel errors, as the panel reports them.
fn state_err(e: &Error) -> Reply {
    let msg = e.to_string();
    let (code, field) = if msg == ERR_ADAPTER_TAKEN {
        (409, "iface")
    } else if msg == ERR_ACCOUNT_TAKEN {
        (409, "account")
    } else if msg == ERR_NOT_FOUND {
        (404, "id")
    } else if msg == ERR_NO_ADAPTER {
        (400, "iface")
    } else if msg == ERR_NO_ACCOUNT {
        (400, "account")
    } else {
        (400, "")
    };
    Reply::err(code, &msg, field)
}

// ---------------------------------------------------------------------------
// The panel
// ---------------------------------------------------------------------------

/// The control panel's state: sessions and per-host sign-in failures.
struct Panel {
    mgr: Arc<Manager>,
    auth: Mutex<Auth>,
}

#[derive(Default)]
struct Auth {
    /// Session id to expiry.
    sessions: HashMap<String, Instant>,
    /// Failed sign-in count per remote host.
    fails: HashMap<String, u32>,
    /// Host to the instant its block expires.
    blocked: HashMap<String, Instant>,
}

impl Panel {
    fn new(mgr: Arc<Manager>) -> Panel {
        Panel {
            mgr,
            auth: Mutex::new(Auth::default()),
        }
    }

    // -- sessions -----------------------------------------------------------

    fn new_session(&self) -> String {
        let id = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let now = Instant::now();
        let mut auth = self.auth.lock().unwrap();
        auth.sessions
            .insert(id.clone(), now + Duration::from_secs(PANEL_SESSION_SECS));
        auth.sessions.retain(|_, expiry| *expiry > now);
        id
    }

    fn valid_session(&self, cookie: Option<&str>) -> bool {
        let Some(id) = cookie else { return false };
        if id.is_empty() {
            return false;
        }
        let expiry = {
            let auth = self.auth.lock().unwrap();
            auth.sessions.get(id).copied()
        };
        match expiry {
            None => false,
            Some(expiry) => {
                if Instant::now() > expiry {
                    self.auth.lock().unwrap().sessions.remove(id);
                    return false;
                }
                true
            }
        }
    }

    fn drop_session(&self, cookie: Option<&str>) {
        if let Some(id) = cookie {
            if !id.is_empty() {
                self.auth.lock().unwrap().sessions.remove(id);
            }
        }
    }

    // -- sign-in failures ---------------------------------------------------

    fn too_many_failures(&self, host: &str) -> bool {
        let now = Instant::now();
        let mut auth = self.auth.lock().unwrap();
        if let Some(until) = auth.blocked.get(host).copied() {
            if until > now {
                return true;
            }
            auth.blocked.remove(host);
            auth.fails.insert(host.to_string(), 0);
            return false;
        }
        false
    }

    fn note_failure(&self, host: &str) {
        let mut auth = self.auth.lock().unwrap();
        let fails = auth.fails.entry(host.to_string()).or_insert(0);
        *fails += 1;
        if *fails >= PANEL_FAIL_MAX {
            auth.blocked
                .insert(host.to_string(), Instant::now() + PANEL_FAIL_HOLD);
            auth.fails.insert(host.to_string(), 0);
        }
    }

    fn clear_failures(&self, host: &str) {
        let mut auth = self.auth.lock().unwrap();
        auth.fails.remove(host);
        auth.blocked.remove(host);
    }

    // -- dispatch -----------------------------------------------------------

    fn auth(&self, req: &HttpReq, next: impl FnOnce(&HttpReq) -> Reply) -> Reply {
        if self.valid_session(req.cookie.as_deref()) {
            return next(req);
        }
        if !self.mgr.panel_configured() && req.is_loopback() {
            return next(req);
        }
        Reply::err(401, "sign in to use the control panel", "session")
    }

    fn route(&self, req: &HttpReq) -> Reply {
        match req.path.as_str() {
            "/api/session" => self.handle_session(req),
            "/api/session/logout" => self.handle_session_logout(req),
            "/api/setup" => self.handle_setup(req),
            "/api/ping" => self.handle_ping(req),
            "/api/state" => self.auth(req, |req| self.handle_state(req)),
            "/api/instance/add" => self.auth(req, |req| self.handle_add(req)),
            "/api/instance/update" => self.auth(req, |req| self.handle_update(req)),
            "/api/instance/remove" => self.auth(req, |req| self.handle_remove(req)),
            "/api/instance/enable" => self.auth(req, |req| self.handle_enable(req)),
            "/api/instance/login" => self.auth(req, |req| self.handle_login(req)),
            "/api/instance/logout" => self.auth(req, |req| self.handle_logout(req)),
            "/api/log" => self.auth(req, |req| self.handle_log(req)),
            "/api/diag" => self.auth(req, |req| self.handle_diag(req)),
            "/api/shutdown" => self.auth(req, |req| self.handle_shutdown(req)),
            _ => self.handle_static(req),
        }
    }

    fn handle(&self, mut req: Request) {
        let url = req.url().to_string();
        let (raw_path, query) = match url.split_once('?') {
            Some((path, query)) => (path, query.to_string()),
            None => (url.as_str(), String::new()),
        };
        let path = percent_decode(raw_path, false);
        let no_store = path.starts_with("/api/");
        let request = HttpReq {
            method: req.method().as_str().to_string(),
            path,
            query,
            cookie: cookie_value(req.headers(), PANEL_COOKIE),
            remote: req.remote_addr().copied(),
            body: read_body(&mut req),
        };
        let reply = self.route(&request);
        send(req, no_store, reply);
    }

    // -- static assets ------------------------------------------------------

    fn handle_static(&self, req: &HttpReq) -> Reply {
        // http.FileServer answers a non-GET/HEAD request to any path this way.
        if req.method != "GET" && req.method != "HEAD" {
            return Reply::text(405, "405 Method Not Allowed\n")
                .header("X-Content-Type-Options", "nosniff");
        }
        match web::asset(&req.path) {
            Some(asset) => Reply {
                code: 200,
                content_type: asset.content_type.to_string(),
                extra_headers: vec![("Content-Encoding".to_string(), asset.encoding.to_string())],
                body: if req.method == "HEAD" {
                    Vec::new()
                } else {
                    asset.body.to_vec()
                },
            },
            None => {
                Reply::text(404, "404 page not found\n").header("X-Content-Type-Options", "nosniff")
            }
        }
    }

    // -- /api/session -------------------------------------------------------

    fn handle_session(&self, req: &HttpReq) -> Reply {
        let configured = self.mgr.panel_configured();
        let user = self.mgr.panel_user();
        match req.method.as_str() {
            "GET" => Reply::json(
                200,
                &json!({
                    "authenticated": self.valid_session(req.cookie.as_deref()),
                    "user": user,
                    "needs_setup": !configured,
                    "localhost": req.is_loopback(),
                }),
            ),
            "POST" => {
                let host = req.host();
                if self.too_many_failures(&host) {
                    return Reply::err(429, "too many attempts; wait two minutes", "password");
                }
                let body: SessionReq = match decode(req) {
                    Ok(body) => body,
                    Err(reply) => return reply,
                };
                if !self.mgr.check_panel_password(&body.user, &body.password) {
                    self.note_failure(&host);
                    return Reply::err(401, "wrong user name or password", "password");
                }
                let id = self.new_session();
                self.clear_failures(&host);
                Reply::json(200, &json!({"ok": true, "user": user}))
                    .header("Set-Cookie", &session_cookie(&id))
            }
            _ => Reply::err(405, "use GET or POST", "").header("Allow", "GET, POST"),
        }
    }

    /// POST /api/session/logout: forget the session behind the cookie.
    fn handle_session_logout(&self, req: &HttpReq) -> Reply {
        self.drop_session(req.cookie.as_deref());
        Reply::json(200, &json!({"ok": true})).header("Set-Cookie", &logout_cookie())
    }

    /// POST /api/setup: create the first credentials from this machine.
    fn handle_setup(&self, req: &HttpReq) -> Reply {
        if req.method != "POST" {
            return Reply::err(405, "use POST", "");
        }
        if self.mgr.panel_configured() {
            return Reply::err(
                409,
                "the panel already has credentials; change them with `esurfing-uplink panel setpass`",
                "user",
            );
        }
        if !req.is_loopback() {
            return Reply::err(
                403,
                "the first credentials must be created from this machine (or run `esurfing-uplink panel setpass`)",
                "user",
            );
        }
        let body: SessionReq = match decode(req) {
            Ok(body) => body,
            Err(reply) => return reply,
        };
        if let Err(e) = self.mgr.set_panel_password(&body.user, &body.password) {
            return Reply::err(400, &e.to_string(), "password");
        }
        let id = self.new_session();
        Reply::json(200, &json!({"ok": true, "user": body.user}))
            .header("Set-Cookie", &session_cookie(&id))
    }

    // -- read-only endpoints ------------------------------------------------

    fn handle_state(&self, _req: &HttpReq) -> Reply {
        Reply::json(200, &self.mgr.snapshot())
    }

    fn handle_ping(&self, _req: &HttpReq) -> Reply {
        Reply::json(
            200,
            &json!({
                "ok": true,
                "version": VERSION,
                "build": BUILD_STAMP,
                "pid": std::process::id(),
                "uptime_sec": self.mgr.started.elapsed().as_secs(),
            }),
        )
    }

    // -- /api/instance/* ----------------------------------------------------

    fn handle_add(&self, req: &HttpReq) -> Reply {
        let body: AddReq = match decode(req) {
            Ok(body) => body,
            Err(reply) => return reply,
        };
        let mut instance = Instance {
            id: body.id,
            name: body.name,
            enabled: true,
            config: blank_config(),
        };
        instance.config.username = body.account.trim().to_string();
        if !body.iface.is_empty() {
            let (iface, mac) = resolve_adapter_pin(&body.iface);
            instance.config.interface = iface;
            instance.config.interface_mac = mac;
        }
        if !body.password.is_empty() {
            if let Err(e) = instance.config.set_password(&body.password) {
                return Reply::err(400, &e.to_string(), "password");
            }
        }
        match self.mgr.add_instance(instance) {
            Ok(added) => Reply::json(200, &json!({"ok": true, "id": added})),
            Err(e) => state_err(&e),
        }
    }

    fn handle_update(&self, req: &HttpReq) -> Reply {
        let body: UpdateReq = match decode(req) {
            Ok(body) => body,
            Err(reply) => return reply,
        };
        if body.id.is_empty() {
            return Reply::err(400, "id is required", "id");
        }
        let mut patch = InstancePatch::default();
        let mut fields = 0usize;
        if let Some(name) = body.name {
            patch.name = Some(name.trim().to_string());
            fields += 1;
        }
        if let Some(iface) = body.iface {
            patch.iface = Some(resolve_adapter_pin(&iface));
            fields += 1;
        }
        if let Some(account) = body.account {
            patch.account = Some(account.trim().to_string());
            fields += 1;
        }
        if let Some(password) = body.password {
            if !password.is_empty() {
                // ui.go reports a rejected password against the "password"
                // field, so validate it before the patch reaches the state.
                let mut probe = blank_config();
                if let Err(e) = probe.set_password(&password) {
                    return Reply::err(400, &e.to_string(), "password");
                }
                patch.password = Some(password);
                fields += 1;
            }
        }
        if let Some(enabled) = body.enabled {
            patch.enabled = Some(enabled);
            fields += 1;
        }
        if fields == 0 {
            return Reply::err(400, "nothing to update", "");
        }
        match self.mgr.update_instance(&body.id, patch) {
            Ok(()) => Reply::json(200, &json!({"ok": true, "id": body.id})),
            Err(e) => state_err(&e),
        }
    }

    fn handle_remove(&self, req: &HttpReq) -> Reply {
        let body: IdReq = match decode(req) {
            Ok(body) => body,
            Err(reply) => return reply,
        };
        match self.mgr.remove_instance(&body.id) {
            Ok(()) => Reply::json(200, &json!({"ok": true, "id": body.id})),
            Err(e) => state_err(&e),
        }
    }

    fn handle_enable(&self, req: &HttpReq) -> Reply {
        let body: EnableReq = match decode(req) {
            Ok(body) => body,
            Err(reply) => return reply,
        };
        let Some(enabled) = body.enabled else {
            return Reply::err(400, "enabled is required", "enabled");
        };
        let patch = InstancePatch {
            enabled: Some(enabled),
            ..InstancePatch::default()
        };
        match self.mgr.update_instance(&body.id, patch) {
            Ok(()) => Reply::json(200, &json!({"ok": true, "id": body.id, "enabled": enabled})),
            Err(e) => state_err(&e),
        }
    }

    fn handle_login(&self, req: &HttpReq) -> Reply {
        let body: ActionReq = match decode(req) {
            Ok(body) => body,
            Err(reply) => return reply,
        };
        let mut kicked: Vec<String> = Vec::new();
        for instance in self.mgr.state().list() {
            if !body.all && !instance.id.eq_ignore_ascii_case(&body.id) {
                continue;
            }
            let Some(worker) = self.mgr.worker(&instance.id) else {
                continue;
            };
            worker.set_paused(false);
            worker.kick();
            kicked.push(instance.id.clone());
        }
        if kicked.is_empty() {
            return Reply::err(404, "no such instance", "id");
        }
        let message = format!("connecting {}", kicked.join(", "));
        Reply::json(
            200,
            &json!({"ok": true, "instances": kicked, "message": message}),
        )
    }

    fn handle_logout(&self, req: &HttpReq) -> Reply {
        let body: ActionReq = match decode(req) {
            Ok(body) => body,
            Err(reply) => return reply,
        };
        let mut out: Vec<String> = Vec::new();
        let mut ended = false;
        for instance in self.mgr.state().list() {
            if !body.all && !instance.id.eq_ignore_ascii_case(&body.id) {
                continue;
            }
            let Some(worker) = self.mgr.worker(&instance.id) else {
                continue;
            };
            if body.force {
                match worker.force_logout() {
                    Ok(()) => {
                        out.push(format!("{} ended", instance.id));
                        ended = true;
                    }
                    Err(e) => out.push(format!(
                        "{}: the portal refused to end the session we do not own ({})",
                        instance.id, e
                    )),
                }
                continue;
            }
            match worker.logout() {
                Ok(true) => {
                    ended = true;
                    out.push(format!("{} ended", instance.id));
                }
                // logout() reports "ended" for this instance only; a plain
                // false (or an error) clears what an earlier instance set, as
                // the Go `ended, err = w2.logout()` assignment does.
                Ok(false) => ended = false,
                Err(e) => {
                    ended = false;
                    // errNoOwnSession and every other failure are reported the
                    // same way here, which is what ui.go does.
                    out.push(format!("{}: {}", instance.id, e));
                }
            }
        }
        if out.is_empty() {
            return Reply::err(404, "no such instance", "id");
        }
        let note = out.join("; ");
        let message = format!("{note} (automatic login paused)");
        Reply::json(
            200,
            &json!({
                "ok": true,
                "ended": ended,
                "paused": true,
                "note": note,
                "message": message,
            }),
        )
    }

    // -- /api/log -----------------------------------------------------------

    fn handle_log(&self, req: &HttpReq) -> Reply {
        let mut n: usize = 200;
        if let Some(raw) = query_get(&req.query, "n") {
            if let Ok(value) = raw.parse::<i64>() {
                if value > 0 && value <= 5000 {
                    n = value as usize;
                }
            }
        }
        let path = self.mgr.log_path_for();
        if path.is_empty() {
            return Reply::text(200, "no log file configured (log_path is empty)\n");
        }
        let mut lines = match tail_lines(&path, n) {
            Ok(lines) => lines,
            Err(e) => return Reply::text(200, format!("cannot read {path}: {e}\n")),
        };
        if let Some(id) = query_get(&req.query, "instance") {
            if !id.is_empty() && !id.eq_ignore_ascii_case("all") {
                let tag = format!("[{id}]");
                lines.retain(|line| line.contains(&tag) || !line.contains("] "));
            }
        }
        let mut body = String::new();
        for line in &lines {
            body.push_str(line);
            body.push('\n');
        }
        Reply::text(200, body)
    }

    // -- /api/diag ----------------------------------------------------------

    fn handle_diag(&self, req: &HttpReq) -> Reply {
        let snapshot = self.mgr.snapshot();
        let log_path = self.mgr.log_path_for();
        let mut document = Map::new();
        document.insert(
            "generated_at".to_string(),
            json!(esurfing_uplink_core::clock::Stamp::now().rfc3339()),
        );
        document.insert("version".to_string(), json!(VERSION));
        document.insert("build".to_string(), json!(BUILD_STAMP));
        document.insert(
            "uptime_sec".to_string(),
            json!(self.mgr.started.elapsed().as_secs()),
        );
        document.insert("state_path".to_string(), json!(self.mgr.path));
        document.insert("log_path".to_string(), json!(log_path));
        document.insert("ui_addr".to_string(), json!(self.mgr.state().ui_addr));
        document.insert(
            "instances".to_string(),
            snapshot.get("instances").cloned().unwrap_or(json!([])),
        );
        document.insert("adapters".to_string(), json!(self.mgr.adapter_views()));
        // os.Hostname(): the same value /api/state reports, so both documents agree.
        if let Some(host) = snapshot.get("host").and_then(|v| v.as_str()) {
            if !host.is_empty() {
                document.insert("host".to_string(), json!(host));
            }
        }
        if !log_path.is_empty() {
            match tail_lines(&log_path, 120) {
                Ok(lines) => {
                    document.insert("log_tail".to_string(), json!(lines));
                }
                Err(e) => {
                    document.insert("log_error".to_string(), json!(e.to_string()));
                }
            }
        }
        let document = Value::Object(document);
        let mut body = match serde_json::to_vec_pretty(&document) {
            Ok(body) => body,
            Err(_) => return Reply::err(500, "cannot encode the diagnostics", ""),
        };
        body.push(b'\n');
        let mut reply = Reply {
            code: 200,
            content_type: "application/json; charset=utf-8".to_string(),
            extra_headers: Vec::new(),
            body,
        };
        if query_get(&req.query, "download").is_some_and(|value| !value.is_empty()) {
            let name = format!(
                "esurfing-uplink-diag-{}.json",
                esurfing_uplink_core::clock::Stamp::now().compact()
            );
            reply = reply.header(
                "Content-Disposition",
                &format!("attachment; filename=\"{name}\""),
            );
        }
        reply
    }

    // -- /api/shutdown ------------------------------------------------------

    fn handle_shutdown(&self, req: &HttpReq) -> Reply {
        if req.method != "POST" {
            return Reply::json(405, &json!({"error": "use POST"}));
        }
        if !self.mgr.request_stop() {
            return Reply::json(
                409,
                &json!({
                    "stopping": false,
                    "error": "the daemon cannot stop itself from here",
                }),
            );
        }
        self.mgr.logf(
            None,
            "control panel asked the daemon to stop; ending its sessions",
        );
        Reply::json(200, &json!({"stopping": true}))
    }
}

// ---------------------------------------------------------------------------
// Cookies and clocks
// ---------------------------------------------------------------------------

fn session_cookie(id: &str) -> String {
    format!("{PANEL_COOKIE}={id}; Path=/; Max-Age={PANEL_SESSION_SECS}; HttpOnly; SameSite=Lax")
}

fn logout_cookie() -> String {
    format!("{PANEL_COOKIE}=; Path=/; Max-Age=0; HttpOnly")
}

// ---------------------------------------------------------------------------
// Helpers shared with the rest of the panel
// ---------------------------------------------------------------------------

/// A configuration with only the fields the panel sets, standing in for the
/// zero value a Go `Instance` would carry (Config::default() fills in the
/// daemon's defaults, which the panel must not persist for a new instance).
fn blank_config() -> Config {
    let mut config = Config::default();
    config.school_id.clear();
    config.domain.clear();
    config.area.clear();
    config.check_interval_sec = 0;
    config.keepalive_sec = 0;
    config.probe_interval_sec = 0;
    config
}

/// Tail of a text file: at most `n` lines, without the trailing newline run.
/// Like the Go helper this splits on '\n' alone, so an empty file yields one
/// empty line.
fn tail_lines(path: &str, n: usize) -> std::io::Result<Vec<String>> {
    let data = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&data);
    let mut lines: Vec<String> = text
        .trim_end_matches('\n')
        .split('\n')
        .map(|line| line.to_string())
        .collect();
    if lines.len() > n {
        let drop = lines.len() - n;
        lines.drain(..drop);
    }
    Ok(lines)
}

/// True when the text is twelve hex digits once ':' and '-' are removed.
fn looks_like_mac(spec: &str) -> bool {
    let digits: String = spec.chars().filter(|c| *c != ':' && *c != '-').collect();
    digits.len() == 12 && digits.chars().all(|c| c.is_ascii_hexdigit())
}

/// resolveAdapterPin: an adapter MAC or interface name, resolved to both.
fn resolve_adapter_pin(spec: &str) -> (String, String) {
    let spec = spec.trim();
    if spec.is_empty() {
        return (String::new(), String::new());
    }
    if looks_like_mac(spec) {
        let mac = netif::norm_mac(spec);
        if let Ok(list) = netif::list() {
            if let Some(info) = list
                .iter()
                .find(|info| netif::norm_mac(&info.mac).eq_ignore_ascii_case(&mac))
            {
                return (info.interface.clone(), mac);
            }
        }
        return (String::new(), mac);
    }
    if let Ok(list) = netif::list() {
        if let Some(info) = list
            .iter()
            .find(|info| info.interface.eq_ignore_ascii_case(spec))
        {
            return (info.interface.clone(), netif::norm_mac(&info.mac));
        }
    }
    (spec.to_string(), String::new())
}

/// Splits `host:port` / `[host]:port` the way net.SplitHostPort does.
fn split_host_port(addr: &str) -> Option<(String, String)> {
    let (host, port) = if let Some(rest) = addr.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':')?;
        (host.to_string(), port.to_string())
    } else {
        let (host, port) = addr.rsplit_once(':')?;
        if host.contains(':') {
            return None;
        }
        (host.to_string(), port.to_string())
    };
    if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((host, port))
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Starts the control server on a background thread and returns the URLs a
/// browser can use (loopback first, then one per adapter with an IPv4 when the
/// listener is on a wildcard address).
pub fn start_control_server(mgr: Arc<Manager>) -> std::io::Result<Vec<String>> {
    let configured = mgr.ui_addr();
    let addr = if configured.trim().is_empty() {
        DEFAULT_PANEL_ADDR.to_string()
    } else {
        configured
    };
    let server = Server::http(&addr).map_err(|e| std::io::Error::other(e.to_string()))?;
    let bound = match server.server_addr().to_ip() {
        Some(socket_addr) => socket_addr.to_string(),
        None => addr,
    };
    let panel = Arc::new(Panel::new(Arc::clone(&mgr)));
    std::thread::Builder::new()
        .name("control-panel".to_string())
        .spawn(move || {
            for request in server.incoming_requests() {
                let panel = Arc::clone(&panel);
                // One thread per request: the handlers may touch the state
                // file and the network, and a slow client must not stall the
                // panel.
                let _ = std::thread::Builder::new()
                    .name("panel-request".to_string())
                    .spawn(move || panel.handle(request));
            }
        })
        .map_err(std::io::Error::other)?;
    Ok(panel_urls(&bound))
}

/// URLs for the panel address, loopback first. Port of panelURLs().
pub fn panel_urls(addr: &str) -> Vec<String> {
    let Some((host, port)) = split_host_port(addr) else {
        return Vec::new();
    };
    let mut urls = vec![format!("http://127.0.0.1:{port}/")];
    let wildcard = host.is_empty() || host == "0.0.0.0" || host == "::";
    if !wildcard {
        return urls;
    }
    if let Ok(interfaces) = netif::list() {
        for info in interfaces {
            if info.ipv4.is_empty() {
                continue;
            }
            urls.push(format!("http://{}:{port}/", info.ipv4));
        }
    }
    urls
}

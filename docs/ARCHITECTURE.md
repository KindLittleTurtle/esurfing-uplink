# Architecture

Short tour of how the pieces fit, for people who want to change the protocol layer
instead of the UI.

Everything described here is the Rust implementation: a Cargo workspace at the
repository root with two crates — `crates/esurfing-uplink-core` (library: configuration,
state, portal protocol, platform probes) and `crates/esurfing-uplink` (binary: command line,
daemon, workers, control panel). The control panel assets live in `web/` at the root
and are compiled into the binary with `include_str!`.

## Processes

```
autostart (scheduled task / startup shortcut / systemd unit / launchd plist)
        │
        ▼
esurfing-uplink supervise ──────► child: esurfing-uplink daemon
                             ├── worker "wan1"   (adapter + account + cdc session)
                             ├── worker "wan2"   (adapter + account + cdc session)
                             └── control panel   0.0.0.0:8765 (inside the daemon)
```

- `supervise` is the only process the autostart entries start. It spawns
  `esurfing-uplink -config <path> daemon` and waits. A clean exit ends the job; anything else
  is treated as a crash and restarted after 1, 2, 5, 10, then 30 seconds — the delay
  drops back to one second once a child has stayed up for five minutes.
- `supervise` holds no lock. The daemon does: `singleinstance` takes a named mutex on
  Windows and an `flock` elsewhere, with the name derived from the state file path, so
  a second install (or a test sandbox with its own `-config`) does not collide. A
  second daemon on the same state file exits with
  `another daemon is already running; exiting`, and `supervise` will keep retrying it
  until the first one stops.
- The control panel lives **inside the daemon**, not in a separate process. `esurfing-uplink ui`
  only opens a browser; if nothing answers `/api/ping`, it starts `supervise` first and
  waits up to five seconds for the panel.
- `esurfing-uplink stop` posts `/api/shutdown`, which asks the manager to stop. The daemon then
  ends its sessions (`term` per worker, eight seconds total) and exits.
- Since 2.2.0 one daemon owns every uplink: one worker per instance, each with its own
  adapter pin, account, cdc client, ticket and keepalive, and the state file holds the
  whole set.

## Packages

| Path | Responsibility |
|---|---|
| `crates/esurfing-uplink-core/src/portal/` | The wire protocol, and nothing else: `cdc.rs` (client, frames, error codes), `crypto.rs` (the three cipher families), `keytable.rs` (generated key table), `discover.rs` (finding the portal and the cdc server), `campus.rs` (adapter choice, subnet and redirect probes) |
| `crates/esurfing-uplink-core/src/cfg.rs` | One instance's configuration: defaults, interval clamping, password protection fields, BOM handling |
| `crates/esurfing-uplink-core/src/state.rs` | The state file: instance list, uniqueness rules (`ERR_ADAPTER_TAKEN`, `ERR_ACCOUNT_TAKEN`, …), migration from the 2.1.x single-account layout, atomic save, panel password |
| `crates/esurfing-uplink-core/src/secret.rs` | Password protection: DPAPI (machine scope) on Windows, clear text plus file permissions elsewhere |
| `crates/esurfing-uplink-core/src/netif.rs` | Default route, adapters, IPv4/MAC, gateway. Windows uses `GetAdaptersInfo` plus PowerShell; Linux reads `/proc/net/route`; BSD/macOS shell out to `route`/`netstat` |
| `crates/esurfing-uplink-core/src/netspeed.rs` | Throughput sampler (MIB interface rows on Windows, `/sys/class/net` on Linux, `netstat -ibn` on BSD/macOS) |
| `crates/esurfing-uplink-core/src/wintext.rs` | Windows console and child-process encoding (code page 936 and friends) |
| `crates/esurfing-uplink-core/src/singleinstance.rs` | Named mutex / `flock` |
| `crates/esurfing-uplink-core/src/logfile.rs` | The log file: one rotation at 2 MiB |
| `crates/esurfing-uplink-core/src/web.rs` | The panel assets, embedded from the repository's `web/` directory |
| `crates/esurfing-uplink-core/src/error.rs` | The error type: every condition the retry policy cares about is a variant, not a string |
| `crates/esurfing-uplink/src/cli.rs` | Argument parsing, every subcommand, `VERSION`, the daemon and supervisor loops, `path` (Windows registry) |
| `crates/esurfing-uplink/src/manager.rs` | Owns the state and the workers: add/update/remove, the two-second watch loop, `reconcile()`, the read model the panel serialises |
| `crates/esurfing-uplink/src/worker.rs` | One instance's loop: login pipeline, keepalive, probing, re-authentication, speed sampler |
| `crates/esurfing-uplink/src/ui.rs` | The control panel HTTP layer (`tiny_http`), sessions, `/api/*` handlers |
| `crates/esurfing-uplink/src/support.rs` | Shared helpers: logging, backoff, `campus_link`, terminal parameters, masking, the panel client |

The library never imports the binary: `docs/`-level code has no notion of "the
daemon", which is what lets the tests drive it with fake servers. Keep it that way —
`portal` must stay free of CLI concerns.

## Login flow (per worker)

A worker owns one adapter and one account, and loops forever:

1. **Resolve the adapter.** `support::campus_link(&cfg)` lists adapters with an IPv4
   address, applies the pin (`portal::filter_pinned`) and asks `campus::find_campus_interface`
   for one that is inside the campus /16 **and** can open a TCP connection to a portal
   host (1500 ms). The gateway comes from `netif::get()` only when its address matches.
   A pin always keeps the adapter name *and* MAC; when the pinned adapter is gone the
   call returns `Error::AdapterGone` instead of silently picking another one.
2. **Learn the terminal address.** `campus::probe_campus_redirect` fetches the check URL
   from the instance's own source address (5 s). When the gateway redirects, the query
   gives `wlanuserip`/`wlanacip`, which the worker stores through
   `Manager::learn_terminal`.
3. **Decide whether to log in.** Two separate questions: *internet* (`probe_internet`,
   is the probe URL reachable?) and *campus* (`campus_verdict_with_redirect`, is this
   adapter inside the campus range and able to reach the controller?). Only the campus
   answer decides whether authenticating makes sense; the internet answer decides
   whether a session is still usable. Before 2.0.3 these were conflated, so a phone
   hotspot made "internet" true and the client authenticated over the tether.
4. **Start the sampler.** `Worker::ensure_speed` starts the per-adapter throughput
   thread (1 Hz, sixty samples) as soon as the adapter is known.
5. **Find the portal.** `discover::discover_portal_with(local_ip, wlanacip, portal_url,
   cdc_server, probe_urls)` follows the unauthenticated redirect, or probes the built-in
   cdc candidates from the instance's own source address when no server is configured.
6. **Authenticate.** `CdcClient::new(...)` → `set_terminal(ipv4, mac, gateway)` →
   `handshake` (20 s timeout) → `get_ticket` → `login(user, password, ticket)`.
7. **Keep it alive.** The client and ticket go into the worker's session, the keepalive
   thread starts (every `keepalive_sec`, 5 s by default), and the worker confirms
   connectivity with `probe_internet(true)` before reporting success.

Failure handling is a pure function, `support::backoff_for(err, fails, interval)`:

| Condition | Next attempt |
|---|---|
| Credential-level refusal (`Error::Rejected`) or misconfiguration (`Error::Config`) | at least 30 minutes — the account must not be hammered |
| More than three consecutive failures | at least 5 minutes |
| Anything else | the check interval (20 s by default) |

Two attempts are always at least `MIN_RELOGIN_GAP` (15 s) apart, and when the link
still works after a failed keepalive the gap doubles.

`Error-Code 102` deserves its own sentence: it means "this terminal already has a
session", not "your password is wrong". The client maps it to
`Error::AlreadyOnline`, marks the link as online and waits for the session to expire
(about three minutes) instead of retrying the credentials. `Error-Code 12` during the
handshake is `Error::TerminalBound` — the terminal belongs to another client id.

Editing an instance runs `Worker::reload_after_config_change`: it clears the session
state, ends the old session in the background **with the old ticket** (a new client id
cannot end it), then kicks the loop. Without that `term` the portal answers the new
account with 102 and never even looks at the credentials.

## CDC protocol

The protocol layer is documented in detail in `docs/REVERSE-ENGINEERING.md`; this is
the shape of the implementation.

- `handshake` posts `ticket.cgi` with a zero UUID in plain text. A reply starting with
  `001` is a ZSM frame carrying the algorithm id. An algorithm the key table does not
  know means "ask again with a new client id": the client retries up to
  `HANDSHAKE_ATTEMPTS` (16) and gives up with `Error::Unsupported` /
  `Error::Crypto` otherwise.
- `get_ticket`, `login` and `keep` each encrypt an XML body to **upper-case hex**,
  POST it, and decrypt the reply. The family is chosen per algorithm id by
  `crypto::encrypt_body` / `crypto::decrypt_body`: triple modified-TEA CBC, triple TEA
  ECB, or double AES-128 CBC.
- `CDC-Checksum` is `UPPER(MD5(hexBody))` — computed over the ciphertext, not over the
  XML. Getting this wrong produces a request the server answers with
  `Error-Code 1` and an empty body.
- `set_terminal` injects `ipv4`, `mac` and `gwip` into the ticket request (the
  `wlanuserip`/`wlanacip` pair only appears in the URL query). The portal binds the
  session by IP **and** MAC, which is why killing the daemon leaves the session alive
  until the gateway times it out — measured at about 187 seconds.
- `keep` runs every 5 seconds against `keep.cgi` and stops through an `AtomicBool`.
- `term` only works with the ticket of the session that created it, from the client id
  that created it. Consequently tickets are never written to disk: a hard kill means
  nobody can end the session, and the gateway's own timeout is the only cleanup.
- A graceful exit is different: `stop`, the panel's shutdown and Ctrl-C/SIGTERM all
  lead to `Manager::shutdown`, which ends every session this process still holds
  (eight seconds for all of them) and only then lets the workers stop. The keepalive
  thread holds the client for its whole life, so the term asks it to leave first and
  takes the client with a bounded try — otherwise the term would lose that lock race
  and the gateway would keep the terminal for another three minutes.
- `supervise` is usually what the service manager signals: launchd on macOS, the
  Windows scheduled task, and `daemon(8)` on FreeBSD all wrap it. It installs the same
  signal handler as the daemon, and on a stop request it posts `/api/shutdown` to the
  daemon it started, waits up to twenty-five seconds for the daemon to end its sessions
  and exit, and only then kills it. A daemon that dies on its own is restarted with the
  same backoff as before, so a crash and an operator's "stop" stay distinguishable.
- The user agent is pinned to `CCTP/WinSVR5/1068`, and `last_sub_error()` keeps the
  numeric `Sub-Error` the portal returned so the log can show it (see
  `docs/REVERSE-ENGINEERING.md` §12.8 for the meanings).

## State and concurrency

- The state file is the single source of truth:
  `{ui_addr, check_interval_sec, log_path, panel_*, instances[]}`, where every instance
  carries its own configuration. `state.rs` owns every rule about it — one adapter per
  instance, one account per instance, id slugging, migration from 2.1.x (including
  dropping the legacy `ui_addr=127.0.0.1:8765`), and atomic save through a temporary
  file. Typed conflicts come back as `ERR_ADAPTER_TAKEN` / `ERR_ACCOUNT_TAKEN` /
  `ERR_NOT_FOUND`, which the panel turns into 409/404 plus a `field` name so the form can
  highlight the offending input.
- `Manager::add_instance` / `update_instance` / `remove_instance` save and then
  `reconcile()`. `reconcile()` is serialised by a `reconciling` flag, so the watch loop
  and a panel request can never reconcile at the same time; it adds a worker for a new
  instance, stops a removed one and rebuilds a changed one (which is what triggers
  `reload_after_config_change`).
- The watch loop reconciles once at start, then blocks on the manager's stop signal with
  a two-second timeout, re-reading the state file's mtime and reconciling when it moved.
  Deleting an instance therefore has to go through the state file: editing only the
  in-memory list leaves the old worker dialling with an adapter that no longer belongs
  to it.
- The panel never touches worker internals. `Manager::state()` returns a read model
  (`StateView`) that is rebuilt per request; each worker contributes a `view()` (live) or
  `idle_view()` (never logged in) snapshot. Worker methods never take more than one lock
  at a time, and nothing in the worker calls back into the panel synchronously.
- The keepalive thread is owned by the worker and cancelled through its own flag.
  `drop_session()` stops it before a new login replaces the ticket, so a stale thread can
  never send a keepalive for a session that no longer exists.
- Log lines are written through one logger; a worker's line is prefixed with its id
  (`[wan1] portal accepted the login`). `logfile` rotates once past 2 MiB.

## Control panel security

The panel listens on every interface (`DEFAULT_PANEL_ADDR = "0.0.0.0:8765"`) because the
point of several uplinks is to check them from another machine on the LAN — a
machine-wide install also adds an inbound TCP 8765 firewall rule. That makes the
following non-negotiable:

| Endpoint | Access |
|---|---|
| `GET /`, `/app.css`, `/app.js` | public (static assets) |
| `GET/POST /api/session`, `POST /api/session/logout`, `GET /api/ping` | public |
| `POST /api/setup` | loopback only (`req.is_loopback()`), refused once a password exists |
| `GET /api/state`, `/api/log`, `/api/diag` | session cookie |
| `POST /api/instance/{add,update,remove,enable,login,logout}`, `/api/shutdown` | session cookie |

- Until a password has ever been set, a request from loopback is let through without a
  session (`ui::auth`), which is how the first-run form reaches `/api/state`; from any
  other address the panel stays read-only and only `POST /api/setup` can create the
  credentials.
- The cookie is `esurfing_uplink_panel`, `HttpOnly`, `SameSite=Lax`, valid for 12 hours. The
  token is 64 random hex characters kept in memory only, so restarting the daemon
  invalidates every session and the front end must treat `401` as "sign in again"
  rather than "panel offline".
- Five failed sign-ins from one source block that source for two minutes
  (`429 too many attempts; wait two minutes`, field `password`).
- Stored passwords are compared as SHA-256 with a constant-time comparison
  (`state::ct_eq`), never with `==`.
- The panel password is a DPAPI blob on Windows and a `0600` field in the state file
  elsewhere. Account fields are always masked (`support::mask_account`) and the
  password is never echoed back; an empty password field in an edit form means
  "unchanged".
- Every `/api/` reply carries `Cache-Control: no-store`.

## Testing

The suite is hermetic: no test touches a campus network, and none depends on a real
hostname. `cargo test --workspace` runs 141 tests.

| Layer | What is covered |
|---|---|
| Ciphers | Round trip over multi-block payloads for every key-table entry, fixed vectors exported from the vendor implementation, key/IV length checks |
| Protocol | A fake portal hands out a ZSM frame, then verifies the client decrypted the request, recomputed `CDC-Checksum` over the hex ciphertext, and used the assigned algorithm id; ticket refusal, `Error-Code 12`, `Sub-Error` parsing |
| Discovery | A fake server answering with a relative `Location`, candidate probing, source-address binding, empty server rejection |
| Campus | `in_campus_subnet` cases, "a reachable hotspot is still refused", verdict tri-state, redirect parsing (including meta refresh), probe failures |
| State | Migration from 2.1.x, duplicate adapter (by name and by MAC), duplicate account (case-insensitive), rename, removal freeing both slots, atomic save, BOM |
| Panel | Real HTTP: `401` before sign-in, `200` after, the state document with masked accounts, duplicate adapter as `409` with `field=iface`, loopback-only setup, cookie and throttle behaviour |
| Retry | Backoff table including the rejected-credential sentinel, the 15-second gap, and "a session of ours is questioned only after three failed probes" |
| Config | DPAPI round trip (including non-ASCII and long secrets), atomic save, BOM tolerance, interval clamping |
| Platform parsers | `/proc/net/route`, `route -n get default`, `netstat -ibn` on macOS and FreeBSD (the `Idrop` column), PowerShell JSON for adapters, code-page decoding |
| Single instance | Second acquire refused, release allows re-acquire, custom profiles do not collide with the default name |

The protocol test is the important one: an earlier "successful login" turned out to be
a regular expression matching 32 hex characters inside a garbled reply, and the request
had never reached a portal at all.

## Adapter lock and instances

1. List adapters that have a usable IPv4 address (APIPA `169.254.x` and loopback do not
   count).
2. If the instance has `interface` / `interface_mac` set, keep only that adapter and
   nothing else. A locked instance never authenticates on another NIC: it reports why the
   pinned one is unusable (`the locked adapter is not present: …` when it is gone,
   `describe_pin` when it is present but has no address). Falling back would let the
   portal re-bind the terminal on a different uplink.
3. Among the remaining candidates, keep those inside the campus prefix and able to open
   a TCP connection to a portal host from their own address. The gateway is filled in only
   when the default route's address matches the chosen adapter.
4. A pin always stores the adapter name **and** MAC. Comparing MAC first and name second
   (`state::same_adapter`) is what stops `--iface "Ethernet 1"` from creating a second
   instance on an adapter that is already pinned by MAC. `esurfing-uplink iface list` shows the
   result: adapter, IPv4, MAC, a campus column (`yes` / `no` / `?` / `?*`) and the
   instance that owns it (`*` marks a claimed adapter).

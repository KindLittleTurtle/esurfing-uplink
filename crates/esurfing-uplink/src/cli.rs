//! CLI surface: dispatch, usage, and the one-shot commands. Port of
//! cmd/esurfing-uplink/{cli,main,iface,doctor,path_windows,path_other}.go.
//!
//! Everything here is user-visible text and exit codes, so the strings are kept
//! byte-for-byte identical to the Go implementation. Helpers that the daemon and
//! the panel also need live in `support.rs`.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use esurfing_uplink_core::cfg::Config;
use esurfing_uplink_core::error::{Error, Result};
use esurfing_uplink_core::netif;
use esurfing_uplink_core::portal;
use esurfing_uplink_core::state::{self, State};

use crate::manager::{display_iface, Manager};
use crate::support;
use crate::ui;

pub const VERSION: &str = "1.0.6";
/// The Rust counterpart of Go's `-X main.buildStamp=<date>`: scripts/build-rust.sh
/// exports `ESURFING_UPLINK_BUILD_STAMP` and cargo re-runs this crate when it changes, so
/// a released binary prints `esurfing-uplink <ver> (<stamp>)` while a plain `cargo build`
/// keeps the unstamped `esurfing-uplink <ver>` line (version_line() below treats "dev" and
/// an empty stamp the same way Go treats an unstamped build).
pub const BUILD_STAMP: &str = match option_env!("ESURFING_UPLINK_BUILD_STAMP") {
    Some(stamp) => stamp,
    None => "dev",
};

/// `esurfing-uplink <ver>` or `esurfing-uplink <ver> (<stamp>)`, matching versionLine().
pub fn version_line() -> String {
    if BUILD_STAMP.is_empty() || BUILD_STAMP == "dev" {
        format!("esurfing-uplink {VERSION}")
    } else {
        format!("esurfing-uplink {VERSION} ({BUILD_STAMP})")
    }
}

// ---------------------------------------------------------------------------
// entry point

/// Go's `fmt` and `log` ignore write errors, so `esurfing-uplink status | head -1`
/// prints its lines and exits 0. Rust's `println!` panics on a closed pipe
/// instead; this turns exactly that panic back into Go's silent exit 0 and
/// leaves every other panic alone.
fn install_pipe_guard() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let closed = |m: &str| {
            m.contains("failed printing to stdout") || m.contains("failed printing to stderr")
        };
        let pipe = match info.payload().downcast_ref::<String>() {
            Some(s) => closed(s),
            None => info
                .payload()
                .downcast_ref::<&str>()
                .is_some_and(|s| closed(s)),
        };
        if pipe {
            std::process::exit(0);
        }
        prev(info);
    }));
}

pub fn run() {
    install_pipe_guard();
    esurfing_uplink_core::wintext::enable_utf8_console();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (cfg_path, rest) = extract_config_path(&argv);
    if rest.is_empty() {
        usage();
        std::process::exit(2);
    }
    if let Err(e) = dispatch(&rest, &cfg_path) {
        fatalf(&format!("{e}"));
    }
}

/// Go `extractConfigPath`: `-config PATH` / `--config PATH` / `--config=PATH`,
/// anywhere on the command line.
fn extract_config_path(argv: &[String]) -> (String, Vec<String>) {
    let mut path = String::new();
    let mut rest = Vec::new();
    let mut i = 0usize;
    while i < argv.len() {
        let a = &argv[i];
        let lower = a.to_lowercase();
        if lower == "-config" || lower == "--config" {
            if i + 1 < argv.len() {
                path = argv[i + 1].clone();
                i += 1;
            }
        } else if lower.starts_with("-config=") || lower.starts_with("--config=") {
            // Go slices from the *original* string at the first '='.
            if let Some(eq) = a.find('=') {
                path = a[eq + 1..].to_string();
            }
        } else {
            rest.push(a.clone());
        }
        i += 1;
    }
    (path, rest)
}

fn dispatch(args: &[String], cfg_path: &str) -> Result<()> {
    let cmd = args[0].to_lowercase();
    let rest = &args[1..];
    match cmd.as_str() {
        "version" | "-v" | "--version" => {
            println!("{}", version_line());
            Ok(())
        }
        "help" | "-h" | "--help" => {
            usage();
            Ok(())
        }
        "init" => {
            let st = State::new(state_path(cfg_path));
            st.save()?;
            println!("wrote {}", st.path().display());
            Ok(())
        }
        "instance" | "inst" => run_instance(cfg_path, rest),
        "login" => run_login(cfg_path, rest),
        "logout" => run_logout(cfg_path, rest),
        "status" => run_status(cfg_path, rest),
        "doctor" => run_doctor(cfg_path, rest),
        "daemon" => run_daemon(cfg_path, rest),
        "supervise" => run_supervise(cfg_path),
        "stop" => run_stop(cfg_path),
        "ui" => run_ui(cfg_path),
        "iface" | "nic" | "adapter" => run_iface(cfg_path, rest),
        "panel" => run_panel(cfg_path, rest),
        "path" => run_path(rest),
        _ => {
            usage();
            std::process::exit(2);
        }
    }
}

fn usage() {
    eprint!("{}", usage_text());
}

fn usage_text() -> String {
    format!(
        "esurfing-uplink {VERSION} - a client for China Telecom campus portals\n\
\n\
One process manages several uplinks. An instance is one adapter plus the account\n\
that logs in through it; every adapter needs its own account.\n\
\n\
commands:\n\
\x20 init                                  create an empty configuration file\n\
\x20 instance list                         show every instance and its state\n\
\x20 instance add --name N --iface I --account A [--password-stdin]\n\
\x20                                       add an instance (I: adapter name or MAC)\n\
\x20 instance set <id> [--name N] [--iface I] [--account A] [--password-stdin]\n\
\x20               [--enable|--disable]    change one instance\n\
\x20 instance remove <id>                  delete an instance\n\
\x20 login [--instance id]                 authenticate now (all instances by default)\n\
\x20 logout [--instance id]                end the session(s) and pause auto login\n\
\x20 daemon [force-login] [--keep-session-on-exit]\n\
\x20                                       run every instance (this is what boot runs)\n\
\x20 stop                                  ask the daemon to exit and end its sessions\n\
\x20 supervise                             keep the daemon alive, restarting it if it dies\n\
\x20 status [--instance id]                per-instance state, adapter facts, throughput\n\
\x20 status --check-panel                  fail unless this build's control panel answers\n\
\x20 doctor                                read-only diagnosis of the whole path\n\
\x20 iface list                            list the adapters and who uses them\n\
\x20 ui                                    open the control panel in a browser\n\
\x20 panel setpass [--user NAME] [--password-stdin]\n\
\x20                                       set the control panel sign-in\n\
\x20 panel show                            print the panel address and user name\n\
\x20 path add|remove|show                  manage this directory in the user PATH\n\
\x20 version                               print the version and build stamp\n\
\n\
An account is the broadband login phone number, not a student id. One adapter may\n\
only belong to one instance, and one account may only appear in one instance.\n"
    )
}

fn fatalf(msg: &str) -> ! {
    eprintln!("esurfing-uplink: {msg}");
    std::process::exit(1);
}

/// Go `statePath`: an explicit `-config` wins, otherwise the platform default.
fn state_path(explicit: &str) -> String {
    if !explicit.trim().is_empty() {
        explicit.to_string()
    } else {
        State::default_path().to_string_lossy().to_string()
    }
}

fn load_or_new(path: &str) -> Result<State> {
    match State::load(Path::new(path)) {
        Ok(st) => Ok(st),
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::new(path)),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// stop / ui

fn run_stop(cfg_path: &str) -> Result<()> {
    let path = state_path(cfg_path);
    match support::panel_post(&path, "/api/shutdown", None) {
        Some(resp) => {
            // Go prints the message the panel returned, which already ends in "\n".
            println!("{resp}");
            // The panel answers before it ends the sessions, so wait for it to
            // go away: a caller that kills the process next (the installers do)
            // would otherwise leave the gateway holding this terminal.
            support::wait_for_daemon_exit(&path, std::time::Duration::from_secs(20));
            Ok(())
        }
        None => Err(Error::Msg(
            "no running daemon answered; nothing to stop".to_string(),
        )),
    }
}

fn run_ui(cfg_path: &str) -> Result<()> {
    let path = state_path(cfg_path);
    // A locked panel can still be alive. A second supervisor would keep
    // retrying the single-instance lock after the UI command exits.
    if support::panel_ping(&path).is_none() {
        let exe = std::env::current_exe()?;
        let mut cmd = Command::new(exe);
        cmd.arg("-config").arg(&path).arg("supervise");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            // Closing the terminal that opened the UI must not send a
            // console close event to the background supervisor and daemon.
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if let Err(e) = cmd.spawn() {
            return Err(Error::Msg(format!("start the daemon: {e}")));
        }
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(200));
            if support::panel_ping(&path).is_some() {
                break;
            }
        }
    }
    let url = format!(
        "http://{}/",
        support::browser_addr(&support::panel_addr(&path))
    );
    println!("control panel: {url}");
    #[cfg(windows)]
    {
        let _ = Command::new("rundll32")
            .arg("url.dll,FileProtocolHandler")
            .arg(&url)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(&url).spawn();
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(&url).spawn();
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// daemon / supervise

fn run_daemon(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    let logg = support::logger_for(&path);
    let _lock = match support::singleinstance_acquire(&path)? {
        Some(lock) => lock,
        // Only the redundant supervisor should stand down. A direct
        // 'daemon' invocation still reports a CLI error to its caller.
        None if support::has_flag(args, "--supervised") => {
            logg("another daemon is already running for this configuration; exiting without retry");
            return Ok(());
        }
        None => {
            return Err(Error::Msg(
                "another daemon is already running; exiting".to_string(),
            ))
        }
    };

    let mgr = Arc::new(Manager::new(path.clone(), logg.clone())?);
    mgr.set_keep_sessions(support::has_flag(args, "keep-session-on-exit"));
    support::install_signal_handler(Arc::clone(&mgr));

    match ui::start_control_server(Arc::clone(&mgr)) {
        Ok(urls) => {
            for u in urls {
                logg(&format!("control panel on {u}"));
            }
            if !mgr.panel_configured() {
                logg("control panel has no password yet: open it once from this machine to create one, or run `esurfing-uplink panel setpass`");
            }
        }
        Err(e) => logg(&format!("control panel unavailable: {e}")),
    }

    let insts = mgr.state().list();
    logg(&format!(
        "{} daemon starting: {} instance(s), check interval {}",
        version_line(),
        insts.len(),
        duration_string(mgr.check_interval())
    ));

    if support::has_flag(args, "force-login") {
        logg("force-login: authenticating every enabled instance now");
        for in_ in &insts {
            if let Some(w) = mgr.worker(&in_.id) {
                w.set_paused(false);
                w.kick();
            }
        }
    }

    mgr.watch();
    logg("daemon stopped");
    Ok(())
}

fn run_supervise(cfg_path: &str) -> Result<()> {
    let path = state_path(cfg_path);
    let logg = support::logger_for(&path);
    let exe = std::env::current_exe()?;
    let mut delay = Duration::from_secs(1);
    // launchd, rc and the Windows task stop the job through this process, so a
    // signal here has to reach the daemon as a request, not as a corpse.
    support::install_stop_handler();
    loop {
        let started = Instant::now();
        let mut cmd = Command::new(&exe);
        cmd.arg("-config")
            .arg(&path)
            .args(["daemon", "--supervised"]);
        cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        match cmd.spawn() {
            Err(e) => logg(&format!("supervise: cannot start the daemon: {e}")),
            Ok(mut child) => {
                logg(&format!(
                    "supervise: pid {} started daemon pid {}",
                    std::process::id(),
                    child.id()
                ));
                let mut asked = false;
                let mut killed = false;
                let mut deadline: Option<Instant> = None;
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            logg(&format!(
                                "supervise: daemon pid {} exited after {}s ({status})",
                                child.id(),
                                started.elapsed().as_secs()
                            ));
                            if status.success() || asked {
                                return Ok(());
                            }
                            logg("supervise: unexpected daemon exit");
                            logg(&format!(
                                "supervise: restarting in {}",
                                duration_string(delay)
                            ));
                            break;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            logg(&format!("supervise: cannot watch the daemon: {e}"));
                            logg(&format!(
                                "supervise: restarting in {}",
                                duration_string(delay)
                            ));
                            break;
                        }
                    }
                    if !asked && support::stop_requested() {
                        asked = true;
                        logg("supervise: asked to stop; letting the daemon end its sessions");
                        let _ = support::panel_post(&path, "/api/shutdown", None);
                        deadline = Some(Instant::now() + Duration::from_secs(25));
                    } else if let Some(at) = deadline {
                        if !killed && Instant::now() >= at {
                            logg("supervise: the daemon did not stop in time; killing it");
                            let _ = child.kill();
                            killed = true;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        if started.elapsed() > Duration::from_secs(5 * 60) {
            delay = Duration::from_secs(1);
        }
        std::thread::sleep(delay);
        delay = match delay.as_secs() {
            1 => Duration::from_secs(2),
            2 => Duration::from_secs(5),
            5 => Duration::from_secs(10),
            10 => Duration::from_secs(30),
            _ => delay,
        };
    }
}

fn duration_string(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}h{}m{}s", secs / 3600, (secs % 3600) / 60, secs % 60)
    }
}

// ---------------------------------------------------------------------------
// status

fn run_status(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    if support::has_flag(args, "--check-panel") {
        let ping = support::panel_ping(&path)
            .ok_or_else(|| Error::msg("the control panel did not answer"))?;
        if ping["ok"] != true || ping["version"] != VERSION || ping["build"] != BUILD_STAMP {
            return Err(Error::msg(
                "the expected control panel build is not running",
            ));
        }
        println!("control panel ready (pid {})", ping["pid"]);
        return Ok(());
    }
    let only = support::arg_value(args, "--instance");
    if let Some(v) = support::panel_api(&path, "") {
        support::print_panel_status(&v, &only);
        return Ok(());
    }

    let alive = support::panel_ping(&path);
    let st = State::load(Path::new(&path))?;
    println!("{}", version_line());
    println!("config   : {}", st.path().display());
    if let Some(a) = &alive {
        println!(
            "daemon   : running (pid {}, {})",
            go_value(a.get("pid")),
            go_value(a.get("version"))
        );
        println!(
            "panel    : {} (a panel password is set; sign in with the browser)\n",
            support::browser_addr(&support::panel_addr(&path))
        );
    } else {
        println!("daemon   : not running\n");
    }

    for in_ in st.list() {
        println!("instance {}  {}", in_.id, in_.name);
        println!(
            "  account  : {}",
            support::mask_account(&in_.config.username)
        );
        println!("  adapter  : {}", display_iface(&in_));
        match support::campus_link(&in_.config) {
            Ok(ni) => println!(
                "  campus   : {} ip={} mac={} gw={}",
                ni.interface, ni.ipv4, ni.mac, ni.gateway
            ),
            Err(e) => println!("  campus   : {e}"),
        }
        println!();
    }
    Ok(())
}

/// Go's `%v` for a JSON value, used for `daemon: running (pid %v, %v)`.
fn go_value(v: Option<&serde_json::Value>) -> String {
    match v {
        None | Some(serde_json::Value::Null) => "<nil>".to_string(),
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Bool(b)) => b.to_string(),
        Some(serde_json::Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                n.to_string()
            }
        }
        Some(other) => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// login / logout

fn run_login(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    let id = support::arg_value(args, "--instance");

    if let Some(body) = support::panel_post(
        &path,
        "/api/instance/login",
        Some(serde_json::json!({ "id": id, "all": id.is_empty() })),
    ) {
        print!("{body}");
        return Ok(());
    }

    let st = State::load(Path::new(&path))?;
    let mgr = Arc::new(Manager::new(path.clone(), Arc::new(support::noop_log))?);
    let mut found = false;
    for in_ in st.list() {
        if !id.is_empty() && !in_.id.eq_ignore_ascii_case(&id) {
            continue;
        }
        if !in_.enabled {
            continue;
        }
        found = true;
        let w = crate::worker::Worker::new(Arc::clone(&mgr), in_.clone());
        println!("instance {} ({}):", in_.id, display_iface(&in_));
        match w.login() {
            Ok(()) => println!("  authenticated"),
            Err(e) => println!("  failed: {e}"),
        }
    }
    if !found {
        return Err(Error::Msg("no enabled instance matched".to_string()));
    }
    Ok(())
}

fn run_logout(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    let id = support::arg_value(args, "--instance");

    if let Some(body) = support::panel_post(
        &path,
        "/api/instance/logout",
        Some(serde_json::json!({ "id": id, "all": id.is_empty() })),
    ) {
        print!("{body}");
        return Ok(());
    }

    let st = State::load(Path::new(&path))?;
    for in_ in st.list() {
        if !id.is_empty() && !in_.id.eq_ignore_ascii_case(&id) {
            continue;
        }
        println!(
            "instance {}: no running session (the daemon is not up); nothing to end",
            in_.id
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// instance

fn run_instance(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    if args.is_empty() {
        return Err(Error::Msg(
            "usage: instance list|add|set|remove".to_string(),
        ));
    }
    let sub = args[0].to_lowercase();
    let mut st = load_or_new(&path)?;

    match sub.as_str() {
        "list" | "ls" => {
            print_instances(&st);
            Ok(())
        }
        "add" => {
            let in_ = support::instance_from_flags(&path, &args[1..], true)?;
            let got = st.add(in_).map_err(describe_conflict)?;
            println!(
                "added instance {} ({}, {})",
                got.id,
                got.name,
                display_iface(&got)
            );
            if !support::has_flag(&args[1..], "--no-start") {
                println!("the running daemon picks it up within a few seconds");
            }
            Ok(())
        }
        "set" | "update" => {
            if args.len() < 2 {
                return Err(Error::Msg(
                    "usage: instance set <id> [--name N] [--iface I] [--account A] [--password-stdin] [--enable|--disable]"
                        .to_string(),
                ));
            }
            let id = args[1].clone();
            let (patch, _fields) = support::instance_patch(&args[2..])?;
            let got = st.update(&id, patch).map_err(describe_conflict)?;
            println!(
                "updated instance {} ({}, {})",
                got.id,
                got.name,
                display_iface(&got)
            );
            Ok(())
        }
        "remove" | "rm" | "delete" => {
            if args.len() < 2 {
                return Err(Error::Msg("usage: instance remove <id>".to_string()));
            }
            st.remove(&args[1])?;
            println!("removed instance {}", args[1]);
            Ok(())
        }
        other => Err(Error::Msg(format!("unknown instance command {:?}", other))),
    }
}

fn print_instances(st: &State) {
    let list = st.list();
    if list.is_empty() {
        println!("no instances yet; add one with:");
        println!(
            "  esurfing-uplink instance add --name \"WAN 1\" --iface \"<adapter>\" --account <phone> --password-stdin"
        );
        return;
    }
    println!("config: {}\n", st.path().display());
    println!(
        "{} {} {} {} ENABLED",
        pad("ID", 10),
        pad("NAME", 16),
        pad("ACCOUNT", 22),
        pad("ADAPTER", 28)
    );
    for in_ in list {
        println!(
            "{} {} {} {} {}",
            pad(&in_.id, 10),
            pad(&support::truncate_str(&in_.name, 16), 16),
            pad(&support::mask_account(&in_.config.username), 22),
            pad(&support::truncate_str(&display_iface(&in_), 28), 28),
            in_.enabled
        );
    }
}

/// Go's `%-Ns` pads by rune count, not bytes.
fn pad(s: &str, width: usize) -> String {
    let n = s.chars().count();
    if n >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - n))
    }
}

/// Go `describeConflict`: the state layer's two uniqueness errors get a hint.
fn describe_conflict(e: Error) -> Error {
    if let Error::Config(m) = &e {
        if m == state::ERR_ADAPTER_TAKEN {
            return Error::Msg(format!(
                "{m}: pick another adapter, or change the instance that owns it"
            ));
        }
        if m == state::ERR_ACCOUNT_TAKEN {
            return Error::Msg(format!("{m}: each uplink needs its own account"));
        }
    }
    e
}

// ---------------------------------------------------------------------------
// panel

fn run_panel(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    let mut st = load_or_new(&path)?;
    if args.is_empty() {
        return Err(Error::Msg(
            "usage: esurfing-uplink panel setpass [--user NAME] [--password-stdin] | esurfing-uplink panel show"
                .to_string(),
        ));
    }
    match args[0].to_lowercase().as_str() {
        "show" => {
            let addr = st.panel_addr();
            if !st.panel_configured() {
                println!("the control panel has no password yet");
                for u in crate::ui::panel_urls(&addr) {
                    println!("  it answers on {u}");
                }
            } else {
                println!("panel user : {}", st.panel_user);
                for u in crate::ui::panel_urls(&addr) {
                    println!("panel url  : {u}");
                }
            }
            Ok(())
        }
        "setpass" => {
            let mut user = support::arg_value(args, "--user");
            if user.is_empty() {
                user = "admin".to_string();
            }
            let pw = if support::has_flag(args, "--password-stdin") {
                support::read_password_line()?
            } else {
                if !stdin_is_terminal() {
                    return Err(Error::Msg(
                        "no terminal: pass --password-stdin or run this interactively".to_string(),
                    ));
                }
                print!("panel user [{user}]: ");
                let _ = std::io::Write::flush(&mut std::io::stdout());
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                let trimmed = line.trim().to_string();
                if !trimmed.is_empty() {
                    user = trimmed;
                }
                let first = support::read_password_line()?;
                let again = support::read_password_line()?;
                if first != again {
                    return Err(Error::Msg("the two passwords differ".to_string()));
                }
                first
            };
            st.set_panel_password(&user, &pw)?;
            println!("panel credentials stored for {user:?}");
            println!("the running daemon reloads the state file within a couple of seconds, so you can sign in again right away");
            println!("note: sessions that are already signed in stay valid until they expire (12h) or the daemon restarts");
            Ok(())
        }
        other => Err(Error::Msg(format!("unknown panel command {:?}", other))),
    }
}

fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

// ---------------------------------------------------------------------------
// iface

fn run_iface(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    let st = load_or_new(&path)?;
    if !args.is_empty() {
        match args[0].to_lowercase().as_str() {
            "list" | "ls" => {}
            _ => {
                return Err(Error::Msg(
                    "`iface` only lists adapters now; assign one with `instance set <id> --iface <name|mac>`"
                        .to_string(),
                ))
            }
        }
    }
    print!("{}", adapter_table(&st));
    Ok(())
}

fn adapter_table(st: &State) -> String {
    let ifaces = match netif::list() {
        Ok(v) => v,
        Err(e) => return format!("cannot list adapters: {e}\n"),
    };
    let wlan_ip = campus_ref_of(st);
    let hosts = adapter_hosts_of(st);
    let check_url = check_url_of(st);
    let mut probed = false;

    let mut out = String::new();
    out.push_str(&format!(
        "    {} {} {} {} {}\n",
        pad("adapter", 28),
        pad("ipv4", 16),
        pad("mac", 18),
        pad("campus", 7),
        "bound to"
    ));
    for ifc in &ifaces {
        let (v, _redirect) = portal::campus::campus_verdict_with_redirect(
            ifc,
            &wlan_ip,
            &hosts,
            &check_url,
            Duration::from_millis(1200),
        );
        let campus = if v.known && v.campus {
            "yes"
        } else if v.known {
            "no"
        } else if v.reachable {
            probed = true;
            "?*"
        } else {
            "?"
        };
        let owner = st
            .adapter_conflict(&ifc.interface, &ifc.mac)
            .unwrap_or_default();
        let mark = if owner.is_empty() { " " } else { "*" };
        out.push_str(&format!(
            "{}   {} {} {} {} {}\n",
            mark,
            pad(&ifc.interface, 28),
            pad(&ifc.ipv4, 16),
            pad(&ifc.mac, 18),
            pad(campus, 7),
            owner
        ));
    }
    if probed {
        out.push_str("  (?* = the campus controller answered over this adapter, but no terminal address is\n");
        out.push_str("       known, so the campus subnet could not be checked - that is not proof of being\n");
        out.push_str(
            "       on the campus network. Run a login once and the address is stored.)\n",
        );
    }
    out
}

fn adapter_hosts_of(st: &State) -> Vec<String> {
    for in_ in st.list() {
        if !in_.config.cdc_server.is_empty() {
            return portal::campus_hosts(&in_.config.cdc_server);
        }
    }
    portal::campus_hosts("")
}

fn check_url_of(st: &State) -> String {
    for in_ in st.list() {
        let v = in_.config.check_net_url.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    portal::DEFAULT_CHECK_URL.to_string()
}

fn campus_ref_of(st: &State) -> String {
    for in_ in st.list() {
        if !in_.config.wlanuserip.is_empty() {
            return in_.config.wlanuserip.clone();
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// doctor

fn run_doctor(cfg_path: &str, args: &[String]) -> Result<()> {
    let path = state_path(cfg_path);
    let st = load_or_new(&path)?;
    let list = st.list();
    if list.is_empty() {
        println!("{}", version_line());
        println!();
        println!("no instances yet; add one with:");
        println!(
            "  esurfing-uplink instance add --name \"WAN 1\" --iface \"<adapter>\" --account <phone> --password-stdin"
        );
        return Ok(());
    }
    println!("config   : {}", st.path().display());
    println!("instances: {}\n", list.len());

    let want = support::arg_value(args, "--instance");
    for in_ in &list {
        if !want.is_empty() && !in_.id.eq_ignore_ascii_case(&want) {
            continue;
        }
        let mut c = in_.config.clone();
        if c.check_interval_sec == 0 {
            c.check_interval_sec = st.check_interval_sec;
        }
        println!("== instance {} ({}) ==", in_.id, display_iface(in_));
        doctor(&c, &in_.id);
        println!();
    }
    Ok(())
}

fn doctor(c: &Config, id: &str) {
    let mark = |ok: bool| if ok { "[ ok ]" } else { "[fail]" };
    println!("esurfing-uplink {}  ({}/{})\n", VERSION, goos(), goarch());

    let plain = c.plain_password();
    let stored = plain.as_deref().map(|p| !p.is_empty()).unwrap_or(false);
    println!("{} password stored", mark(stored));
    if !stored {
        // The instance id, not the account: ids are slugs of the name (`--name W1`
        // gives `w1`), so the account phone number here would not resolve. The Go
        // build prints the account and sends the reader to a command that answers
        // "no such instance".
        println!(
            "       run `esurfing-uplink instance set {} --account <phone> --password-stdin`",
            id
        );
    }
    println!(
        "{} account {:?}, channel cdc, interval {}s",
        mark(!c.username.is_empty()),
        c.username,
        c.check_interval_sec
    );

    let ni = match support::campus_link(c) {
        Ok(ni) => ni,
        Err(e) => {
            println!("[fail] interface: {e}");
            return;
        }
    };
    println!(
        "[ ok ] interface {} ip={} mac={} gw={}",
        ni.interface, ni.ipv4, ni.mac, ni.gateway
    );
    let uplink = portal::Uplink::from(&ni);
    let online = uplink.online(&c.probe_urls);
    if online {
        println!("[ ok ] internet reachable (already authenticated)");
    } else {
        println!("[info] internet not reachable (the portal is expected to be in the way)");
    }

    let local_ip = if c.wlanuserip.is_empty() {
        &ni.ipv4
    } else {
        &c.wlanuserip
    };
    let started = Instant::now();
    match uplink.discover_portal(
        local_ip,
        &c.wlanacip,
        &c.portal_url,
        &c.cdc_server,
        &c.probe_urls,
    ) {
        Err(e) => {
            println!("[fail] portal discovery: {e}");
            println!();
            println!(
                "set wlanacip / wlanuserip / portal_url in the configuration to skip discovery"
            );
            return;
        }
        Ok(p) => {
            println!(
                "[ ok ] portal {} (cdc {}) discovered in {}ms",
                p.portal_base,
                p.cdc_server,
                started.elapsed().as_millis()
            );
            println!(
                "       terminal wlanuserip={} wlanacip={}",
                p.wlan_user_ip, p.wlan_ac_ip
            );
            if !p.cdc_server.trim().is_empty() {
                println!(
                    "{} cdc server {} reachable over tcp",
                    mark(
                        uplink
                            .tcp_probe(&p.cdc_server, Duration::from_secs(3))
                            .is_ok()
                    ),
                    p.cdc_server
                );
            }
        }
    }
    println!();
    if online {
        println!("the machine is online: no login is needed right now");
    } else {
        println!("the machine is offline and the portal looks usable: run `esurfing-uplink login`");
    }
}

fn goos() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

fn goarch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    }
}

// ---------------------------------------------------------------------------
// path: manage this directory in the user PATH

#[cfg(windows)]
fn run_path(args: &[String]) -> Result<()> {
    mod win {
        pub const HKEY_CURRENT_USER: usize = 0x8000_0001;
        pub const KEY_READ: u32 = 0x20019;
        pub const KEY_WRITE: u32 = 0x20006;
        pub const REG_EXPAND_SZ: u32 = 2;
        pub const HWND_BROADCAST: usize = 0xffff;
        pub const WM_SETTINGCHANGE: u32 = 0x001A;

        #[link(name = "advapi32")]
        extern "system" {
            pub fn RegOpenKeyExW(
                hkey: usize,
                sub_key: *const u16,
                options: u32,
                sam: u32,
                out: *mut usize,
            ) -> i32;
            pub fn RegQueryValueExW(
                hkey: usize,
                value: *const u16,
                reserved: *mut u32,
                typ: *mut u32,
                data: *mut u8,
                cb: *mut u32,
            ) -> i32;
            pub fn RegSetValueExW(
                hkey: usize,
                value: *const u16,
                reserved: u32,
                typ: u32,
                data: *const u8,
                cb: u32,
            ) -> i32;
            pub fn RegCloseKey(hkey: usize) -> i32;
        }

        #[link(name = "user32")]
        extern "system" {
            pub fn SendMessageTimeoutW(
                hwnd: usize,
                msg: u32,
                wparam: usize,
                lparam: isize,
                flags: u32,
                timeout: u32,
                result: *mut usize,
            ) -> usize;
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_user_path() -> Result<(String, u32)> {
        let mut hkey: usize = 0;
        let sub = wide("Environment");
        let rc = unsafe {
            win::RegOpenKeyExW(
                win::HKEY_CURRENT_USER,
                sub.as_ptr(),
                0,
                win::KEY_READ,
                &mut hkey,
            )
        };
        if rc != 0 {
            return Err(Error::Msg(format!("open HKCU\\Environment: {rc}")));
        }
        let mut buf = vec![0u16; 32767];
        let mut cb = (buf.len() * 2) as u32;
        let mut typ = 0u32;
        let name = wide("Path");
        let rc = unsafe {
            win::RegQueryValueExW(
                hkey,
                name.as_ptr(),
                std::ptr::null_mut(),
                &mut typ,
                buf.as_mut_ptr() as *mut u8,
                &mut cb,
            )
        };
        unsafe { win::RegCloseKey(hkey) };
        if rc != 0 {
            return Err(Error::Msg(format!("read HKCU\\Environment\\Path: {rc}")));
        }
        let n = (cb as usize / 2).min(buf.len());
        let mut s = String::from_utf16_lossy(&buf[..n]);
        while s.ends_with('\0') {
            s.pop();
        }
        Ok((s, typ))
    }

    fn write_user_path(value: &str) -> Result<()> {
        let mut hkey: usize = 0;
        let sub = wide("Environment");
        let rc = unsafe {
            win::RegOpenKeyExW(
                win::HKEY_CURRENT_USER,
                sub.as_ptr(),
                0,
                win::KEY_WRITE,
                &mut hkey,
            )
        };
        if rc != 0 {
            return Err(Error::Msg(format!("open HKCU\\Environment: {rc}")));
        }
        let name = wide("Path");
        let data = wide(value);
        let rc = unsafe {
            win::RegSetValueExW(
                hkey,
                name.as_ptr(),
                0,
                win::REG_EXPAND_SZ,
                data.as_ptr() as *const u8,
                (data.len() * 2) as u32,
            )
        };
        unsafe { win::RegCloseKey(hkey) };
        if rc != 0 {
            return Err(Error::Msg(format!("write HKCU\\Environment\\Path: {rc}")));
        }
        Ok(())
    }

    fn broadcast_setting_change() {
        let mut result: usize = 0;
        unsafe {
            win::SendMessageTimeoutW(
                win::HWND_BROADCAST,
                win::WM_SETTINGCHANGE,
                0,
                0,
                0,
                1000,
                &mut result,
            );
        }
    }

    fn split_path(value: &str) -> Vec<String> {
        value
            .split(';')
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(|p| p.to_string())
            .collect()
    }

    /// `filepath.Clean` comparison key: separators unified, trailing separator
    /// dropped, case-folded.
    fn clean_key(p: &str) -> String {
        let mut s = p.replace('/', "\\");
        while s.len() > 3 && s.ends_with('\\') {
            s.pop();
        }
        s.to_lowercase()
    }

    let fallback = [String::from("show")];
    let sub: &[String] = if args.is_empty() { &fallback } else { args };
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    match sub[0].as_str() {
        "show" => {
            let (cur, kind) = read_user_path()?;
            let entries = split_path(&cur);
            for entry in &entries {
                let mark = if clean_key(entry) == clean_key(&dir) {
                    "->"
                } else {
                    "  "
                };
                println!("{mark} {entry}");
            }
            println!(
                "({} entries, value type REG_EXPAND_SZ={})",
                entries.len(),
                kind == win::REG_EXPAND_SZ
            );
            Ok(())
        }
        "add" => {
            let (cur, _kind) = read_user_path()?;
            let mut entries = split_path(&cur);
            if entries.iter().any(|e| clean_key(e) == clean_key(&dir)) {
                println!("{dir} is already on the user PATH");
                return Ok(());
            }
            entries.push(dir.clone());
            write_user_path(&entries.join(";"))?;
            broadcast_setting_change();
            println!("added {dir} to the user PATH (open a new terminal to use it)");
            Ok(())
        }
        "remove" => {
            let (cur, _kind) = read_user_path()?;
            let entries = split_path(&cur);
            let kept: Vec<String> = entries
                .iter()
                .filter(|e| clean_key(e) != clean_key(&dir))
                .cloned()
                .collect();
            if kept.len() == entries.len() {
                println!("{dir} was not on the user PATH");
                return Ok(());
            }
            write_user_path(&kept.join(";"))?;
            broadcast_setting_change();
            println!("removed {dir} from the user PATH");
            Ok(())
        }
        other => Err(Error::Msg(format!(
            "unknown argument {:?} (want add|remove|show)",
            other
        ))),
    }
}

#[cfg(not(windows))]
fn run_path(_args: &[String]) -> Result<()> {
    println!("the path command is only needed on Windows; on Linux install to /usr/local/bin");
    Ok(())
}

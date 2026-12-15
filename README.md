# EsurfingUplink

**One daemon that keeps a machine online through China Telecom campus portals.**

A campus network usually puts a portal in front of the internet: you open any
page, get redirected, sign in with a broadband account (a mobile number), and
the gateway lets that terminal through for as long as a session is kept alive.
This project does that headlessly, for several adapters at once, and keeps each
session alive in the background.

它是把「校园网门户认证」做成常驻服务的实现：一个进程管理多条上行链路，
每条网卡配一个账号，各自独立握手、登录、保活，并提供一个网页控制面板。
中文说明见 [README.zh-CN.md](README.zh-CN.md)。

## What it speaks

The protocol implemented here is the one the official **ESurfing** client speaks:
`/ticket.cgi` handshake and ticket, `/auth.cgi` login, a keep-alive URL and a
termination URL, with the body encrypted by an algorithm the portal names in its
handshake (`Algo-ID`). The cipher table ships 64 usable identifiers across three
families: modified TEA in CBC and ECB modes, and double AES-128-CBC.

Supported:

- China Telecom campus portals of that family, with an account the portal accepts
- one instance per adapter, several instances per machine
- Windows, Linux, macOS and FreeBSD, amd64/arm64/arm/386

Not supported:

- other vendors' portals (Dr.COM, Ruijie, Sangfor, Huawei) — different protocols
- algorithm families this client does not implement (ZUC, SM4, SNOW3G, 3DES)

## Install

Windows, from the release zip:

```bat
install.cmd            :: this user, %LOCALAPPDATA%\EsurfingUplink, starts at sign-in
install.cmd /system    :: machine wide, %ProgramFiles%, SYSTEM scheduled task
```

Machine-wide installs and elevated upgrades let the boot task start and run
on battery power without a time limit. If the supervisor itself fails, the
task retries three times at one-minute intervals by default. Existing retry
policies are preserved. For an older system install, run
`cscript //nologo _task-settings.vbs /apply` from the extracted zip in an
administrator terminal to update the task settings without starting the client.

With a disabled boot task the default upgrade exits before stopping the client.
For manual startup, run `upgrade.cmd /no-start` and then `esurfing-uplink ui`.
The upgrade ends active sessions and leaves the task disabled. Automatic restarts
use `status --check-panel` to verify the new build is answering.

Linux, from the release tarball:

```sh
sudo sh ./install-linux.sh
```

macOS and FreeBSD: `sudo sh ./install-macos.sh` or
`sudo sh ./install-freebsd.sh`. Both place the binary, create the
configuration and start the service (`launchd` / `daemon(8)`). If you prefer to
do it by hand, the `*.plist` / `*.rc` sample from the release.

## First run

One instance is one adapter plus the account that signs in through it:

```sh
esurfing-uplink instance add --name "WAN 1" --iface "Ethernet" --account 13800000000 --password-stdin
esurfing-uplink status
```

The school the portal belongs to (`school_id`, `domain`, `area`) and the
terminal addresses (`wlanuserip`, `wlanacip`, the access controller's name) are
read from the portal's own redirect and stored on the first successful login, so
nothing school specific has to be typed in. The password is sealed with DPAPI on
Windows and never printed back.

Then open the panel, or set its password first:

```sh
esurfing-uplink panel setpass --user admin
```

## Commands

| Command | What it does |
|---|---|
| `init` | write an empty state file |
| `instance add \| set \| remove \| list` | manage adapters and accounts |
| `login` / `logout` | sign in or end the session now |
| `status` | what the daemon sees, or a summary from the file |
| `doctor` | per-instance diagnosis: password, adapter, portal, controller |
| `daemon` | run the manager and the control panel in the foreground |
| `supervise` | restart the daemon if it dies (this is what autostart runs) |
| `stop` | ask the running daemon to stop |
| `ui` | open the control panel in a browser |
| `iface` | list adapters, with what is known about each |
| `panel show \| setpass` | panel address and credentials |
| `path show \| add \| remove` | the executable's directory on `PATH` |
| `version` / `help` | |

`-config <file>` may appear anywhere on the line.

## Control panel

`http://127.0.0.1:8765/` by default (`ui_addr` in the state file). It shows every
instance with its state, adapter, account, throughput and the last error; it can
add, edit, enable, sign in and sign out. Without a panel password it is open to
this machine only; the first visit creates the credentials.

## Configuration

The state file holds file-wide keys (`ui_addr`, `check_interval_sec`, `log_path`,
`panel_user`, `panel_password`) and a list of instances. An instance carries
`id`, `name`, `enabled`, `username`, `password`, `interface`,
`interface_mac`, `wlanuserip`, `wlanacip`, `cdc_server`, `portal_url`,
`school_id`, `domain`, `area`, `keepalive_sec`, `probe_interval_sec`,
`probe_urls`, `check_net_url`.

Defaults: check interval 20 s, keep-alive 60 s, probe interval 10 s, panel on
`0.0.0.0:8765`. Everything school specific defaults to empty and is discovered.

| Environment | Meaning |
|---|---|
| `ESURFING_UPLINK_LOG` | log file path |
| `ESURFING_UPLINK_BUILD_STAMP` | build timestamp folded into the version line |

## How it works

`supervise` → `daemon` → one worker per instance. A worker pins its adapter by
name and MAC, works out the portal and the controller, handshakes for a ticket,
signs in, keeps the session alive on the portal's own interval, and probes the
internet so a dead session is noticed. Failures are classified: a rejection
waits thirty minutes, a broken link retries every interval, an adapter that
disappeared waits for it to come back. The daemon reloads the state file within
a couple of seconds of a change.

## Repository layout

```
crates/esurfing-uplink-core/   configuration, state, adapters, speeds, the portal
crates/esurfing-uplink/        command line, manager, worker, panel assets
web/                           the panel's html, css and js (compiled in, gzipped)
scripts/                       build, package, install, upgrade, uninstall, service files
docs/                          architecture, protocol, build notes, verification
```

## Building

```sh
rustup toolchain install stable --profile minimal
# the workspace is the repository root
cargo build --release
cargo test --workspace
./scripts/build.sh --strict    # fmt + clippy + tests + release
./scripts/package.sh           # every platform this machine can link
```

Cross builds use `cargo zigbuild` with zig on `PATH`; macOS additionally needs
the framework stub in `scripts/macos-framework-stub/`. The full matrix, and what
each target needs, is in [docs/BUILD.md](docs/BUILD.md).

## Downloads

Each release carries ten archives — windows amd64/386/arm64, linux
amd64/arm64/arm/386, darwin amd64/arm64 and freebsd amd64 — plus
`SHA256SUMS.txt`. The installers inside are the same for every platform family.

## Security notes

The password is encrypted with DPAPI (machine scope) on Windows and stored base64
in the state file; on other systems it is stored as written. The panel speaks
plain HTTP: keep it on loopback, or put it behind something that terminates TLS.
The daemon runs as the user who installs it, or as SYSTEM in the machine-wide
install.

## Uninstalling

`uninstall.cmd` on Windows (with `/purge` to drop the state as well),
`uninstall-linux.sh` on Linux, `uninstall-macos.sh` and
`uninstall-freebsd.sh` on the others. Every platform now also has an
`upgrade` script (`upgrade.cmd`, `upgrade-linux.sh`, `upgrade-macos.sh`,
`upgrade-freebsd.sh`), which stops the service, keeps the previous binary as
`.old`, replaces it and starts it again.

## Contributing

`cargo fmt`, `cargo clippy --all-targets` and `cargo test --workspace` must be
clean. Protocol observations are worth more than refactors: if a portal answers
differently, say what it answered.

## License

MIT. See [LICENSE](LICENSE).

This is an independent client. It is not affiliated with, endorsed by, or
supported by China Telecom. Use it only on networks you are entitled to use.
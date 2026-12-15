# Changelog

## 1.0.6

- Bind portal authentication and connectivity checks to the configured uplink interface on Linux.
- Improve recovery after a failed gateway session and retain intentionally disabled Windows tasks across upgrades.
- Add GitHub Actions packages for supported platforms including a static OpenWrt x86_64 build.

## 1.0.5

- **Linux reports the negotiated link speed in the same unit as Windows.** The
  sampler hands the panel bits per second, and the Windows counters already do;
  the Linux path read `/sys/class/net/<iface>/speed` (Mbit/s) and divided by
  eight on the way in, so a 100 Mbit link was printed as `链路 12.5 Mbps`. The
  conversion is gone and the value now scales straight to bits, with a test
  pinning 100 → 100 000 000.
- **The Linux package carries an upgrade script.** Windows had `upgrade.cmd`
  and Linux only had install and uninstall, so the only way to upgrade was to
  rerun the installer and hope it did the right thing. `upgrade-linux.sh` does
  what the Windows one does: it stops the service (which ends the portal
  sessions), moves the old binary to `esurfing-uplink.old`, installs the new
  one, rewrites the unit file, starts the service and prints the version it
  ended up with. `--dry-run` prints the plan; the account configuration is never
  touched, and the `.old` copy is the rollback.
- **macOS and FreeBSD packages carry install, upgrade and uninstall scripts
  too.** They used to ship only the launchd plist and the rc script, which
  assumed the reader would copy files by hand. `install-macos.sh` /
  `install-freebsd.sh` place the binary and the service definition, create the
  configuration and start the service; the `upgrade-*` pair stops the service,
  keeps the old binary as `.old`, replaces it and restarts; the `uninstall-*`
  pair removes the job and the binary and keeps the account configuration
  unless `--purge` is given. All six accept `--dry-run`, and the Unix ones stop
  through the service so the daemon still ends its portal sessions.
- `uninstall-linux.sh` no longer claims the client never logs out — it does, and
  has since 1.0.3 — and it dropped a leftover check for a binary that does not
  exist.

## 1.0.3

- **An instance on the campus subnet no longer reports "campus unknown" for the
  whole session.** The campus verdict is taken early in a login, and on a fresh
  install the terminal address is not known yet — there was nothing to compare
  the adapter against, so the answer was "unknown, the controller is reachable".
  The address arrives a moment later with the portal discovery, but the verdict
  was never taken again, so the instance row (and the panel badge) kept saying
  the machine was not on the campus network even though the adapter table — which
  asks the same question on demand — said it was. After the discovery the client
  now asks once more with the address the portal supplied, and logs when the
  answer settles: `the terminal address settled the campus question`.

## 1.0.2

- **A stop request now reaches the daemon when `supervise` is what was asked to
  stop.** macOS runs `supervise` under launchd, FreeBSD wraps it through
  `daemon(8)`, and the Windows scheduled task starts it the same way. A signal
  used to end the supervisor and leave the daemon behind — either orphaned or
  killed outright — so no `term` was sent and the gateway kept the terminal for
  about three minutes. The supervisor now watches the daemon, asks it to shut
  down through the control panel when a signal arrives, waits up to 25 seconds
  for it to end its sessions, and only then kills it. A daemon that crashes is
  still restarted with the same backoff as before.
- **The FreeBSD rc script stops through the client.** `service esurfing-uplink
  stop` calls `esurfing-uplink stop` first (which now waits) and falls back to
  `SIGTERM` only if the process is still there.

## 1.0.1

- **`stop`, and every installer that calls it, now wait for the daemon to
  finish.** The panel acknowledges a stop before the sessions are ended, and
  ending one is a round trip to the gateway, so the old `stop` returned at once
  and `uninstall.cmd` / `upgrade.cmd` / `install.cmd` killed the process a
  second or two later — in the middle of the `term`, which left the gateway
  holding the terminal for about three minutes and made it look as if the
  uninstaller never ended the session. `stop` now blocks until the panel stops
  answering, and the scripts give the daemon twenty seconds before they fall
  back to a kill. `uninstall-linux.sh` waits the same way before `SIGKILL`.
- **The uninstaller now ends the sessions of the previous name too.** It used
  to kill `gzusnet.exe` outright without asking it to log out, so a machine that
  only had the old build kept its session bound after the uninstall.

## 1.0.0

First release: the same client the campus has been running, under a name that is
not tied to one campus, with nothing school specific left in the binary.

- **The portal now says which school it serves.** The headers of the redirect it
  answers with carry `schoolid`, `domain` and `area`, and the client reads them,
  falls back to asking the portal page the redirect points at, stores them on the
  first successful login and sends `CDC-SchoolId` from then on. The access
  controller's name is taken from the redirect too instead of being hardcoded.
  A machine that has never been configured needs only an adapter and an account.
- **A refused login says why.** The portal states the reason in the `Sub-Error`
  header, which this client now reads: 13012000 is a wrong account or password,
  13016000 an account that does not exist, 13014000 too many terminals, and the
  rest of the table is in `docs/REVERSE-ENGINEERING.md`. Rejections wait thirty
  minutes; the retryable ones follow the normal interval.
- **A terminal the gateway still binds to another account is no longer reported
  as healthy.** The panel names the account that holds it, and the reason the
  client cannot decide the password by itself.
- **The panel keeps a long failure reason inside the header** instead of pushing
  the row off the screen; the badge shortens it and the full text stays in the
  tooltip, the error card and the log.
- **Smaller and steadier.** The panel is compressed at build time (114 867 to
  30 765 bytes), `chrono` and `regex` are gone, and the release profile is
  `opt-level = "z"`. The Windows binary is 2.1 MB, idle resident memory 8.2 MB
  and private commit 1.7 MB in the measurement recorded in `docs/VERIFY.md`.
  UPX was measured and is off by default: it halves the file but raises resident
  memory by 1.4 MB and private commit by 2 MB, and macOS refuses signed-packed
  binaries.
- **Ten platforms**, cross-linked with `cargo zigbuild`: windows amd64/386/arm64,
  linux amd64/arm64/arm/386, darwin amd64/arm64, freebsd amd64.
- **Fixed:** `.gitignore` no longer hides the binary crate, so a source tarball of
  a tag contains everything it takes to rebuild it.

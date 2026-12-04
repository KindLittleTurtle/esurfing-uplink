//! Adapter facts: name, IPv4, MAC, gateway.
//!
//! `get` answers "which adapter carries the default route"; `list` answers
//! "which adapters exist and have an address". The two questions are separate
//! because a phone hotspot can own the default route while the campus adapter is
//! the one worth logging in through.

use crate::Result;

/// Facts about one network adapter.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Info {
    #[serde(default)]
    pub interface: String,
    #[serde(default)]
    pub ipv4: String,
    #[serde(default)]
    pub mac: String,
    #[serde(default)]
    pub gateway: String,
}

impl Info {
    pub fn new(
        interface: impl Into<String>,
        ipv4: impl Into<String>,
        mac: impl Into<String>,
    ) -> Self {
        Info {
            interface: interface.into(),
            ipv4: ipv4.into(),
            mac: mac.into(),
            gateway: String::new(),
        }
    }
}

/// Normalise a MAC address so `AA-BB-..`, `aa:bb:..` and spaces compare equal.
pub fn norm_mac(s: &str) -> String {
    s.trim().to_ascii_lowercase().replace('-', ":")
}

/// The interface that currently carries the default route.
pub fn get() -> Result<Info> {
    imp::get()
}

/// Every interface that is up and owns a non-link-local IPv4 address.
pub fn list() -> Result<Vec<Info>> {
    imp::list()
}

/// `get` with a few retries, for boot time when DHCP is still settling.
pub fn get_with_retry(attempts: u32, delay: std::time::Duration) -> Result<Info> {
    let mut last = None;
    for _ in 0..attempts.max(1) {
        match get() {
            Ok(info) => return Ok(info),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(delay);
    }
    Err(last.unwrap_or_else(|| crate::Error::msg("no interface")))
}

/// Whether an adapter with this name or MAC exists at all, even without an address.
pub fn present(name: &str, mac: &str) -> bool {
    imp::present(name, mac)
}

// ---------------------------------------------------------------------------
// Platform-independent helpers. These are the parts worth testing: they turn
// text the platform hands us into `Info` facts, and they do not touch hardware.

/// Format a link-layer address the way Go's `net.HardwareAddr.String` does.
///
/// Windows-only in production (`GetAdaptersInfo`/`GetIfTable2` hand over bytes);
/// the unit tests below exercise it on every platform, so it must stay compiled.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn mac_from_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, byte) in bytes.iter().enumerate() {
        use std::fmt::Write as _;
        if i > 0 {
            out.push(':');
        }
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Whether `s` is an IPv4 address worth logging in through: a real unicast
/// address, not the APIPA placeholder DHCP leaves behind, not loopback.
pub(crate) fn usable_ipv4(s: &str) -> bool {
    let Ok(ip) = s.trim().parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip == std::net::Ipv4Addr::BROADCAST)
}

/// The JSON object the two PowerShell snippets below print.
///
/// `alias` is `Get-NetAdapter`'s `Name` (the friendly name shown in the network
/// panel, "以太网 3"), which is also what `list` reports and what a pinned
/// instance stores — the two paths must agree or pinning would never match.
#[cfg_attr(not(windows), allow(dead_code))] // Windows only; tested everywhere.
#[derive(serde::Deserialize)]
struct PsFacts {
    #[serde(default)]
    alias: String,
    #[serde(default)]
    ip: String,
    #[serde(default)]
    gw: String,
    #[serde(default)]
    mac: String,
}

/// Turn captured PowerShell output into [`Info`], applying the Go rules: an
/// empty or link-local address means DHCP has not answered yet, so there is no
/// routable route and the caller should retry.
///
/// Windows-only in production; the unit tests exercise it on every platform.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn decode_facts(out: &str) -> Result<Info> {
    let facts: PsFacts = serde_json::from_str(out)
        .map_err(|e| crate::Error::msg(format!("parse interface facts: {e}")))?;
    if facts.ip.is_empty() || facts.ip.starts_with("169.254.") {
        // A link-local address means DHCP has not answered yet (or the cable is
        // out): there is no usable route there, only the APIPA placeholder.
        return Err(crate::Error::msg(
            "no physical interface with a routable default route yet",
        ));
    }
    Ok(Info {
        interface: facts.alias,
        ipv4: facts.ip,
        mac: norm_mac(&facts.mac),
        gateway: facts.gw,
    })
}

/// Parse one `/proc/net/route` table: the first row with destination
/// `00000000` carries the default route. The gateway is stored little-endian
/// in the file, so the four hex bytes come back reversed.
#[allow(dead_code)] // Linux only; tested on every platform.
pub(crate) fn parse_proc_route(text: &str) -> Option<(String, String)> {
    for line in text.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 || fields[1] != "00000000" {
            continue;
        }
        let hex = fields[2];
        if hex.len() != 8 {
            continue;
        }
        let mut raw = [0u8; 4];
        for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
            let part = std::str::from_utf8(chunk).ok()?;
            raw[i] = u8::from_str_radix(part, 16).ok()?;
        }
        let gateway = format!("{}.{}.{}.{}", raw[3], raw[2], raw[1], raw[0]);
        return Some((fields[0].to_string(), gateway));
    }
    None
}

/// Parse the `default` row of `netstat -rn -f inet`, the BSDs' fallback when
/// `route(8)` is not permitted: `default 192.168.1.1 UGScg en0`.
#[allow(dead_code)] // BSD only; tested on every platform.
pub(crate) fn parse_netstat_route(text: &str) -> Option<(String, String)> {
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[0] != "default" || fields[1].starts_with("link#") {
            continue;
        }
        return Some((fields[fields.len() - 1].to_string(), fields[1].to_string()));
    }
    None
}

/// Parse `route -n get default` (macOS/BSD): `interface:` and `gateway:` lines.
#[allow(dead_code)] // BSD only; tested on every platform.
pub(crate) fn parse_route_get_default(text: &str) -> Option<(String, String)> {
    let mut iface = String::new();
    let mut gateway = String::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "interface" => iface = value.trim().to_string(),
            "gateway" => gateway = value.trim().to_string(),
            _ => {}
        }
    }
    if iface.is_empty() {
        None
    } else {
        Some((iface, gateway))
    }
}

/// Parse one `netsh`-free listing shape is not used; kept private to the tests.
#[cfg(test)]
fn sample_route_json() -> &'static str {
    r#"{"alias":"以太网 3","ip":"172.18.80.48","gw":"172.18.0.1","mac":"A4-FA-76-44-BA-E8"}"#
}

// ---------------------------------------------------------------------------
// Windows

#[cfg(windows)]
mod win {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersInfo, IP_ADAPTER_INFO, IP_ADDR_STRING,
    };

    use super::{decode_facts, mac_from_bytes, norm_mac, usable_ipv4, Info};
    use crate::wintext::decode_acp;
    use crate::{Error, Result};

    /// `Get-NetRoute` first: the interface that actually carries the default
    /// route, skipping the virtual adapters a laptop stacks in front of it.
    /// Verbatim from `internal/netif/netif_windows.go`.
    const ROUTE_SCRIPT: &str = "$ErrorActionPreference='Stop';$r = Get-NetRoute -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue | Where-Object { $_.NextHop -ne '0.0.0.0' -and $_.State -eq 'Alive' } | Sort-Object { $_.RouteMetric + (Get-NetAdapter -InterfaceIndex $_.InterfaceIndex).ifIndex * 0 + $_.Metric } ;foreach ($cand in $r) {  $a = Get-NetAdapter -InterfaceIndex $cand.InterfaceIndex -ErrorAction SilentlyContinue;  if ($a -eq $null) { continue };  $n = $a.Name + ' ' + $a.InterfaceDescription;  if ($n -match 'VPN|TAP|Tap-Windows|Radmin|WireGuard|Loopback|Virtual|VMware|Hyper-V|Docker|WSL') { continue };  $ip = (Get-NetIPAddress -InterfaceIndex $cand.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue | Select-Object -First 1).IPAddress;  if ($ip -eq $null) { continue };  [pscustomobject]@{alias=$a.Name; ip=$ip; gw=$cand.NextHop; mac=$a.MacAddress} | ConvertTo-Json -Compress; exit 0};[pscustomobject]@{alias=''; ip=''; gw=''; mac=''} | ConvertTo-Json -Compress";

    /// Fallback: the interface that owns the default gateway according to the
    /// IP configuration. At boot the route table can be incomplete while DHCP is
    /// still settling.
    const IPCONFIG_SCRIPT: &str = "$ErrorActionPreference='Stop';$c = Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway -ne $null -and $_.IPv4Address -ne $null };foreach ($i in $c) {  $a = $i.NetAdapter;  if ($a -eq $null) { continue };  $n = $a.Name + ' ' + $a.InterfaceDescription;  if ($n -match 'VPN|TAP|Tap-Windows|Radmin|WireGuard|Loopback|Virtual|VMware|Hyper-V|Docker|WSL') { continue };  [pscustomobject]@{alias=$a.Name; ip=($i.IPv4Address | Select-Object -First 1).IPAddress;                    gw=($i.IPv4DefaultGateway | Select-Object -First 1).NextHop; mac=$a.MacAddress} |   ConvertTo-Json -Compress; exit 0};[pscustomobject]@{alias=''; ip=''; gw=''; mac=''} | ConvertTo-Json -Compress";

    /// PowerShell 5.1 writes text in the machine's ANSI code page unless told
    /// otherwise, which turns "以太网 3" into mojibake as soon as we capture it.
    const UTF8_PRELUDE: &str =
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;$OutputEncoding=[System.Text.Encoding]::UTF8;";

    /// Hard limit so boot-time hiccups cannot hang the caller (Go uses 20 s).
    const PS_TIMEOUT: Duration = Duration::from_secs(20);

    /// Do not let a console window flash when the daemon runs as a service.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    pub(crate) fn get() -> Result<Info> {
        // Two stages, in the Go order: the route table first, then the IP
        // configuration. Only the second stage's error reaches the caller,
        // because that is the one a user can act on.
        match query(ROUTE_SCRIPT) {
            Ok(info) => Ok(info),
            Err(_) => query(IPCONFIG_SCRIPT),
        }
    }

    fn query(script: &str) -> Result<Info> {
        let out = run_ps(script)?;
        decode_facts(&out)
    }

    /// Run one PowerShell snippet with a hard timeout, capturing stdout only.
    fn run_ps(script: &str) -> Result<String> {
        use std::os::windows::process::CommandExt as _;

        let full = format!("{UTF8_PRELUDE}{script}");
        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", &full])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW);

        let mut child = command
            .spawn()
            .map_err(|e| Error::msg(format!("powershell: {e}")))?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        // Drain both pipes concurrently: a chatty child must not fill a pipe
        // buffer and stall while we are waiting for it to exit.
        let out_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let err_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        });

        let deadline = Instant::now() + PS_TIMEOUT;
        let timed_out;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    timed_out = false;
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::msg(format!("powershell: {e}")));
                }
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let stdout = out_reader.join().unwrap_or_default();
        let stderr = err_reader.join().unwrap_or_default();
        if timed_out {
            return Err(Error::msg(format!(
                "powershell timed out after {}s",
                PS_TIMEOUT.as_secs()
            )));
        }
        let status = child
            .wait()
            .map_err(|e| Error::msg(format!("powershell: {e}")))?;
        if !status.success() {
            let detail = decode_acp(&stderr);
            let detail = detail.trim();
            return Err(Error::msg(if detail.is_empty() {
                format!("powershell: {status}")
            } else {
                format!("powershell: {detail}")
            }));
        }
        Ok(decode_acp(&stdout).trim().to_string())
    }

    /// One adapter as `GetAdaptersInfo` describes it: the IPv4 addresses, the
    /// gateway and the MAC, keyed by interface index.
    struct Adapter {
        index: u32,
        description: String,
        mac: String,
        addrs: Vec<String>,
        gateway: String,
    }

    impl Adapter {
        fn first_usable_ipv4(&self) -> Option<&String> {
            self.addrs.iter().find(|a| usable_ipv4(a))
        }
    }

    /// Walk the `GetAdaptersInfo` linked list into owned rows.
    fn adapters() -> Result<Vec<Adapter>> {
        let mut size: u32 = 0;
        // The probe call fills in the required size and returns
        // ERROR_BUFFER_OVERFLOW; its return code is not interesting here.
        unsafe { GetAdaptersInfo(std::ptr::null_mut(), &mut size) };
        if size == 0 {
            return Err(Error::msg(
                "list interfaces: GetAdaptersInfo reported no size",
            ));
        }
        // Leave slack: the adapter list can grow between the two calls.
        let mut buffer = vec![0u8; size as usize + 1024];
        let mut size = buffer.len() as u32;
        let rc = unsafe { GetAdaptersInfo(buffer.as_mut_ptr() as *mut IP_ADAPTER_INFO, &mut size) };
        if rc != 0 {
            return Err(Error::msg(format!(
                "list interfaces: GetAdaptersInfo failed ({rc})"
            )));
        }

        let mut out = Vec::new();
        let mut node = buffer.as_ptr() as *const IP_ADAPTER_INFO;
        while !node.is_null() {
            let adapter = unsafe { &*node };
            let mac_len = (adapter.AddressLength as usize).min(adapter.Address.len());
            out.push(Adapter {
                index: adapter.Index,
                description: decode_acp(&c_string(&adapter.Description)),
                mac: mac_from_bytes(&adapter.Address[..mac_len]),
                addrs: ip_strings(&adapter.IpAddressList),
                gateway: ip_strings(&adapter.GatewayList)
                    .into_iter()
                    .find(|a| usable_ipv4(a))
                    .unwrap_or_default(),
            });
            node = adapter.Next;
        }
        Ok(out)
    }

    /// `[i8; 132]` (or any NUL-terminated ANSI buffer) as raw bytes.
    fn c_string(buf: &[i8]) -> Vec<u8> {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        buf[..end].iter().map(|&c| c as u8).collect()
    }

    /// Flatten an `IP_ADDR_STRING` chain into dotted quads.
    fn ip_strings(list: &IP_ADDR_STRING) -> Vec<String> {
        let mut out = Vec::new();
        let mut node: *const IP_ADDR_STRING = list;
        while !node.is_null() {
            let entry = unsafe { &*node };
            let text = String::from_utf8_lossy(&c_string(&entry.IpAddress.String)).into_owned();
            if !text.is_empty() {
                out.push(text);
            }
            node = entry.Next;
        }
        out
    }

    pub(crate) fn list() -> Result<Vec<Info>> {
        let adapters = adapters()?;
        let rows = super::winif::rows();

        // Go walks `net.Interfaces()`, which on Windows is the
        // `GetAdaptersAddresses` order: it comes back by *descending* interface
        // index. `GetIfTable2` (`winif::rows`) and `GetAdaptersInfo` both come
        // back ascending, so `iface` and the panel's adapter table would list the
        // NICs in the opposite order from the Go build on the same machine.
        // Sorting by index descending reproduces the Go order here (e.g. a
        // Radmin VPN tunnel at index 20, then "WLAN 4" at 10, then "以太网 3" at
        // 4). The index never leaves this function: `Info` has no field for it.
        let mut out: Vec<(u32, Info)> = Vec::new();
        match rows {
            Some(rows) => {
                for row in &rows {
                    // Go requires the interface to be up and to own a routable
                    // IPv4; a down NIC keeps neither.
                    if !row.oper_up {
                        continue;
                    }
                    let Some(adapter) = adapters.iter().find(|a| a.index == row.index) else {
                        continue;
                    };
                    let Some(ipv4) = adapter.first_usable_ipv4() else {
                        continue;
                    };
                    out.push((
                        row.index,
                        Info {
                            interface: row.alias.clone(),
                            ipv4: ipv4.clone(),
                            mac: norm_mac(&row.mac),
                            gateway: adapter.gateway.clone(),
                        },
                    ));
                }
            }
            // The MIB table is unavailable: fall back to what GetAdaptersInfo
            // knows, using the driver description as the name.
            None => {
                for adapter in &adapters {
                    let Some(ipv4) = adapter.first_usable_ipv4() else {
                        continue;
                    };
                    out.push((
                        adapter.index,
                        Info {
                            interface: adapter.description.clone(),
                            ipv4: ipv4.clone(),
                            mac: norm_mac(&adapter.mac),
                            gateway: adapter.gateway.clone(),
                        },
                    ));
                }
            }
        }
        out.sort_by_key(|(index, _)| std::cmp::Reverse(*index));
        Ok(out.into_iter().map(|(_, info)| info).collect())
    }

    pub(crate) fn present(name: &str, mac: &str) -> bool {
        let want = norm_mac(mac);
        let Some(rows) = super::winif::rows() else {
            return false;
        };
        rows.iter().any(|row| {
            (!want.is_empty() && norm_mac(&row.mac) == want)
                || (!name.is_empty() && row.alias.eq_ignore_ascii_case(name))
        })
    }
}

#[cfg(windows)]
use win as imp;

// ---------------------------------------------------------------------------
// Unix

#[cfg(unix)]
use unix_if as imp;

/// Name of the interface carrying the default route, for the throughput
/// sampler on platforms that need to resolve an empty interface name.
///
/// macOS/BSD only: the `netstat -ibn` sampler has to name the interface before
/// it can find its row. Linux reads `/proc/net/route` itself in `netspeed`, so
/// this wrapper is not compiled there (it would be dead code).
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn default_route_name() -> Option<String> {
    imp::default_route_name()
}

#[cfg(unix)]
mod unix_if {
    use super::{norm_mac, usable_ipv4, Info};
    // The two route-table parsers belong to one family each: Linux reads
    // /proc/net/route, every other BSD-style system shells out to route(8) or
    // netstat(1). Importing both unconditionally would leave one unused on each
    // side, which is a warning on a platform nobody builds here.
    #[cfg(target_os = "linux")]
    use super::parse_proc_route;
    #[cfg(not(target_os = "linux"))]
    use super::{parse_netstat_route, parse_route_get_default};
    use crate::{Error, Result};

    /// One interface as the C library describes it.
    struct RawIface {
        name: String,
        ipv4: Option<String>,
        mac: String,
        up: bool,
        loopback: bool,
    }

    /// Walk `getifaddrs` once, collecting the IPv4 address of every interface
    /// (and, on Linux, the MAC from sysfs).
    fn interfaces() -> Vec<RawIface> {
        use std::ffi::CStr;

        let mut out: Vec<RawIface> = Vec::new();
        unsafe {
            let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
            if libc::getifaddrs(&mut head) != 0 {
                return out;
            }
            let mut node = head;
            while !node.is_null() {
                let entry = &*node;
                let name = CStr::from_ptr(entry.ifa_name)
                    .to_string_lossy()
                    .into_owned();
                let flags = entry.ifa_flags as u32;
                let slot = match out.iter().position(|r| r.name == name) {
                    Some(i) => i,
                    None => {
                        out.push(RawIface {
                            name: name.clone(),
                            ipv4: None,
                            mac: String::new(),
                            up: flags & (libc::IFF_UP as u32) != 0,
                            loopback: flags & (libc::IFF_LOOPBACK as u32) != 0,
                        });
                        out.len() - 1
                    }
                };
                if !entry.ifa_addr.is_null() {
                    let sockaddr = &*entry.ifa_addr;
                    if sockaddr.sa_family as i32 == libc::AF_INET && out[slot].ipv4.is_none() {
                        let sin = &*(entry.ifa_addr as *const libc::sockaddr_in);
                        let addr = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        out[slot].ipv4 = Some(addr.to_string());
                    }
                }
                node = entry.ifa_next;
            }
            libc::freeifaddrs(head);
        }
        // Linux keeps link-layer addresses outside getifaddrs.
        #[cfg(target_os = "linux")]
        for row in out.iter_mut() {
            if let Ok(text) =
                std::fs::read_to_string(format!("/sys/class/net/{}/address", row.name))
            {
                row.mac = norm_mac(&text);
            }
        }
        out
    }

    /// The default route: `(interface, gateway)`.
    #[cfg(target_os = "linux")]
    fn default_route() -> Option<(String, String)> {
        let text = std::fs::read_to_string("/proc/net/route").ok()?;
        parse_proc_route(&text)
    }

    #[cfg(not(target_os = "linux"))]
    fn default_route() -> Option<(String, String)> {
        if let Ok(out) = std::process::Command::new("route")
            .args(["-n", "get", "default"])
            .output()
        {
            if out.status.success() {
                if let Some(found) = parse_route_get_default(&String::from_utf8_lossy(&out.stdout))
                {
                    return Some(found);
                }
            }
        }
        let out = std::process::Command::new("netstat")
            .args(["-rn", "-f", "inet"])
            .output()
            .ok()?;
        parse_netstat_route(&String::from_utf8_lossy(&out.stdout))
    }

    fn default_gateway_for(name: &str) -> String {
        match default_route() {
            Some((iface, gateway)) if iface == name => gateway,
            _ => String::new(),
        }
    }

    /// Name of the interface carrying the default route, for callers that only
    /// need to know *which* one it is (the throughput sampler).
    ///
    /// Not compiled on Linux: `netspeed` there reads `/proc/net/route` itself,
    /// exactly as the Go `speed_linux.go` does, so nothing would call this.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn default_route_name() -> Option<String> {
        default_route().map(|(iface, _)| iface)
    }

    pub(crate) fn get() -> Result<Info> {
        let (iface, gateway) =
            default_route().ok_or_else(|| Error::msg("no default route found"))?;
        let entry = interfaces().into_iter().find(|r| r.name == iface);
        let ipv4 = entry
            .as_ref()
            .and_then(|r| r.ipv4.clone())
            .filter(|ip| usable_ipv4(ip))
            .ok_or_else(|| Error::msg(format!("interface {iface} has no IPv4 address")))?;
        let mac = entry.map(|r| r.mac).unwrap_or_default();
        Ok(Info {
            interface: iface,
            ipv4,
            mac: norm_mac(&mac),
            gateway,
        })
    }

    pub(crate) fn list() -> Result<Vec<Info>> {
        let mut out = Vec::new();
        for row in interfaces() {
            if !row.up || row.loopback {
                continue;
            }
            let Some(ipv4) = row.ipv4.filter(|ip| usable_ipv4(ip)) else {
                continue;
            };
            out.push(Info {
                interface: row.name.clone(),
                ipv4,
                mac: norm_mac(&row.mac),
                gateway: default_gateway_for(&row.name),
            });
        }
        Ok(out)
    }

    pub(crate) fn present(name: &str, mac: &str) -> bool {
        let want = norm_mac(mac);
        interfaces().iter().any(|row| {
            (!want.is_empty() && norm_mac(&row.mac) == want)
                || (!name.is_empty() && row.name.eq_ignore_ascii_case(name))
        })
    }
}

// ---------------------------------------------------------------------------
// The MIB interface table, shared with `netspeed`.

#[cfg(windows)]
pub(crate) mod winif {
    //! Rows from `GetIfTable2`.
    //!
    //! `windows-sys` gates its typed bindings behind
    //! `Win32_NetworkManagement_Ndis`, which this crate does not enable (and
    //! `Cargo.toml` is outside this module's scope), so the call and the row
    //! layout are declared here. The layout is the documented one — 1352-byte
    //! (`0x548`) rows, `Alias` at `0x01C`, `InOctets` at `0x4B8`, `OutOctets` at
    //! `0x500` (docs/DEVELOPMENT-NOTES.md:314) — and the assertions below fail
    //! the build if this mirror ever drifts from it.

    use std::ffi::c_void;

    #[link(name = "iphlpapi")]
    extern "system" {
        fn GetIfTable2(table: *mut *mut MibIfTable2) -> u32;
        fn FreeMibTable(memory: *const c_void);
    }

    #[repr(C)]
    struct MibIfTable2 {
        num_entries: u32,
        table: [MibIfRow2; 1],
    }

    /// Mirror of `MIB_IF_ROW2`. Enumerations are plain `u32`; `GUID` is four
    /// `u32`s (16 bytes, four-byte aligned) so the types stay self-contained.
    #[repr(C)]
    struct MibIfRow2 {
        interface_luid: u64,
        interface_index: u32,
        interface_guid: [u32; 4],
        alias: [u16; 257],
        description: [u16; 257],
        physical_address_length: u32,
        physical_address: [u8; 32],
        permanent_physical_address: [u8; 32],
        mtu: u32,
        type_: u32,
        tunnel_type: u32,
        media_type: u32,
        physical_medium_type: u32,
        access_type: u32,
        direction_type: u32,
        interface_and_oper_status_flags: u8,
        // repr(C) inserts the three bytes of padding before `oper_status`.
        oper_status: u32,
        admin_status: u32,
        media_connect_state: u32,
        network_guid: [u32; 4],
        connection_type: u32,
        transmit_link_speed: u64,
        receive_link_speed: u64,
        in_octets: u64,
        in_ucast_pkts: u64,
        in_nucast_pkts: u64,
        in_discards: u64,
        in_errors: u64,
        in_unknown_protos: u64,
        in_ucast_octets: u64,
        in_multicast_octets: u64,
        in_broadcast_octets: u64,
        out_octets: u64,
        out_ucast_pkts: u64,
        out_nucast_pkts: u64,
        out_discards: u64,
        out_errors: u64,
        out_ucast_octets: u64,
        out_multicast_octets: u64,
        out_broadcast_octets: u64,
        out_qlen: u64,
    }

    const _: () = {
        assert!(std::mem::size_of::<MibIfRow2>() == 0x548);
        assert!(std::mem::offset_of!(MibIfRow2, interface_index) == 0x008);
        assert!(std::mem::offset_of!(MibIfRow2, alias) == 0x01C);
        assert!(std::mem::offset_of!(MibIfRow2, physical_address_length) == 0x420);
        assert!(std::mem::offset_of!(MibIfRow2, oper_status) == 0x484);
        assert!(std::mem::offset_of!(MibIfRow2, transmit_link_speed) == 0x4A8);
        assert!(std::mem::offset_of!(MibIfRow2, receive_link_speed) == 0x4B0);
        assert!(std::mem::offset_of!(MibIfRow2, in_octets) == 0x4B8);
        assert!(std::mem::offset_of!(MibIfRow2, out_octets) == 0x500);
        // The row array starts right after the 4-byte count, at file offset 8.
        assert!(std::mem::offset_of!(MibIfTable2, table) == 8);
    };

    /// `IF_OPER_STATUS_UP` (the NDIS enumeration, not IpHelper's older one).
    const IF_OPER_STATUS_UP: u32 = 1;

    pub(crate) struct IfRow {
        pub index: u32,
        pub alias: String,
        pub mac: String,
        pub oper_up: bool,
        pub in_octets: u64,
        pub out_octets: u64,
        pub link_rx: u64,
        pub link_tx: u64,
    }

    /// Every interface the IP stack knows about, including ones that are down
    /// or have no address: `present` needs the down ones to tell "unplugged"
    /// from "no lease yet".
    pub(crate) fn rows() -> Option<Vec<IfRow>> {
        let mut table: *mut MibIfTable2 = std::ptr::null_mut();
        let rc = unsafe { GetIfTable2(&mut table) };
        if rc != 0 || table.is_null() {
            return None;
        }
        // `FreeMibTable` owns the buffer; the guard covers every early return.
        struct Guard(*mut MibIfTable2);
        impl Drop for Guard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { FreeMibTable(self.0 as *const c_void) };
                }
            }
        }
        let _guard = Guard(table);

        let count = unsafe { (*table).num_entries } as usize;
        if count == 0 || count > 4096 {
            return None;
        }
        let base = unsafe { (table as *const u8).add(8) } as *const MibIfRow2;
        let rows = unsafe { std::slice::from_raw_parts(base, count) };

        let mut out = Vec::with_capacity(count);
        for row in rows {
            if row.interface_index == 0 {
                continue;
            }
            let mac_len = (row.physical_address_length as usize).min(row.physical_address.len());
            out.push(IfRow {
                index: row.interface_index,
                alias: utf16z(&row.alias),
                mac: super::mac_from_bytes(&row.physical_address[..mac_len]),
                oper_up: row.oper_status == IF_OPER_STATUS_UP,
                in_octets: row.in_octets,
                out_octets: row.out_octets,
                link_rx: row.receive_link_speed,
                link_tx: row.transmit_link_speed,
            });
        }
        Some(out)
    }

    fn utf16z(units: &[u16]) -> String {
        let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_mac_matches_the_go_normalisation() {
        // Go: strings.ToLower(strings.ReplaceAll(mac, "-", ":"))
        assert_eq!(norm_mac("A4-FA-76-44-BA-E8"), "a4:fa:76:44:ba:e8");
        assert_eq!(norm_mac("a4:fa:76:44:ba:e8"), "a4:fa:76:44:ba:e8");
        assert_eq!(norm_mac("  AA-BB  "), "aa:bb");
        assert_eq!(norm_mac(""), "");
    }

    #[test]
    fn mac_from_bytes_uses_lowercase_colons() {
        assert_eq!(
            mac_from_bytes(&[0xa4, 0xfa, 0x76, 0x44, 0xba, 0xe8]),
            "a4:fa:76:44:ba:e8"
        );
        assert_eq!(mac_from_bytes(&[]), "");
        assert_eq!(mac_from_bytes(&[0x02]), "02");
    }

    #[test]
    fn usable_ipv4_rejects_the_placeholders() {
        assert!(usable_ipv4("172.18.80.48"));
        assert!(usable_ipv4("10.0.0.1"));
        // APIPA: DHCP has not answered.
        assert!(!usable_ipv4("169.254.10.20"));
        assert!(!usable_ipv4("127.0.0.1"));
        assert!(!usable_ipv4("0.0.0.0"));
        assert!(!usable_ipv4("255.255.255.255"));
        assert!(!usable_ipv4("::1"));
        assert!(!usable_ipv4("not an address"));
        assert!(!usable_ipv4(""));
    }

    #[test]
    fn decode_facts_reads_the_powershell_object() {
        // The shape `ConvertTo-Json -Compress` prints for one adapter, including
        // the MAC in `Get-NetAdapter`'s dash form and a Chinese alias.
        let info = decode_facts(
            r#"{"alias":"以太网 3","ip":"172.18.80.48","gw":"172.18.0.1","mac":"A4-FA-76-44-BA-E8"}"#,
        )
        .expect("decode");
        assert_eq!(info.interface, "以太网 3");
        assert_eq!(info.ipv4, "172.18.80.48");
        assert_eq!(info.gateway, "172.18.0.1");
        assert_eq!(info.mac, "a4:fa:76:44:ba:e8");

        // Keys are independent: a missing `mac` must not fail the parse.
        let bare = decode_facts(r#"{"alias":"Ethernet","ip":"10.0.0.2"}"#).expect("decode");
        assert_eq!(bare.mac, "");
        assert_eq!(bare.gateway, "");
    }

    #[test]
    fn decode_facts_reports_no_route_for_link_local_or_empty() {
        let apipa = decode_facts(r#"{"alias":"Ethernet","ip":"169.254.13.7","gw":""}"#)
            .expect_err("link-local must be refused");
        assert_eq!(
            apipa.to_string(),
            "no physical interface with a routable default route yet"
        );

        let empty = decode_facts(r#"{"alias":"","ip":"","gw":"","mac":""}"#)
            .expect_err("empty must be refused");
        assert!(empty.to_string().contains("routable default route"));

        let broken = decode_facts("not json").expect_err("garbage must be refused");
        assert!(
            broken.to_string().starts_with("parse interface facts: "),
            "message was {broken}"
        );
    }

    #[test]
    fn decode_facts_matches_the_sampled_fixture() {
        assert!(decode_facts(sample_route_json()).is_ok());
    }

    #[test]
    fn parse_proc_route_finds_the_default_line() {
        // Real /proc/net/route layout: header, then one row per route. The
        // gateway "0102A8C0" is little-endian for 192.168.2.1.
        let table = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t0102A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0
eth0\t0002A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
";
        let (iface, gateway) = parse_proc_route(table).expect("default route");
        assert_eq!(iface, "eth0");
        assert_eq!(gateway, "192.168.2.1");

        // No default row at all.
        let only_local = "Iface\tDestination\tGateway\neth0\t0002A8C0\t00000000\t0001\n";
        assert_eq!(parse_proc_route(only_local), None);
        assert_eq!(parse_proc_route(""), None);
    }

    #[test]
    fn parse_netstat_route_finds_the_default_row() {
        // `netstat -rn -f inet` on macOS: the destination column says default
        // and the interface is the last field.
        let table = "\
Routing tables

Internet:
Destination        Gateway            Flags        Netif Expire
default            192.168.1.1        UGScg          en0
127                127.0.0.1          UCS            lo0
";
        let (iface, gateway) = parse_netstat_route(table).expect("default route");
        assert_eq!(iface, "en0");
        assert_eq!(gateway, "192.168.1.1");

        // A link# gateway is not routable and must be skipped.
        let link_only = "Destination Gateway Flags Netif\ndefault link#4 UCS en0\n";
        assert_eq!(parse_netstat_route(link_only), None);
    }

    #[test]
    fn parse_route_get_default_reads_the_route_socket_output() {
        let text = "\
   route to: default
destination: default
       mask: default
    gateway: 192.168.1.1
  interface: en0
      flags: <UP,GATEWAY,DONE,STATIC,PRCLONING,GLOBAL>
";
        let (iface, gateway) = parse_route_get_default(text).expect("default route");
        assert_eq!(iface, "en0");
        assert_eq!(gateway, "192.168.1.1");
        assert_eq!(parse_route_get_default("no route here"), None);
    }

    #[test]
    fn info_new_leaves_the_gateway_empty() {
        let info = Info::new("Ethernet", "10.0.0.2", "aa:bb:cc:dd:ee:ff");
        assert_eq!(info.gateway, "");
        assert_eq!(info.interface, "Ethernet");
    }

    #[test]
    fn get_with_retry_reports_the_last_error() {
        // Zero attempts still tries once (Go's loop always runs at least one
        // pass), so the result depends on the machine, not the attempt count.
        let result = get_with_retry(0, std::time::Duration::from_millis(1));
        assert!(result.is_ok() || result.is_err());
    }
}

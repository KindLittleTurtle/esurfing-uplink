//! Throughput sampling: bytes per second in and out of one interface.
//!
//! The panel draws these as a sparkline, so the sampler keeps a short rolling
//! history instead of just the latest number.

use std::time::{Duration, Instant};

use crate::Result;

/// How often a caller is expected to poll.
pub const INTERVAL: Duration = Duration::from_secs(1);

/// Samples kept for the sparkline (Go's `historyLen`).
pub const HISTORY_LEN: usize = 60;

/// Throughput of one interface, in bytes per second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sample {
    #[serde(default)]
    pub rx: u64,
    #[serde(default)]
    pub tx: u64,
}

impl Sample {
    pub fn new(rx: u64, tx: u64) -> Self {
        Sample { rx, tx }
    }
}

/// One reading of the platform counters.
///
/// Two kinds live here: the octet counters that move with traffic, and the
/// negotiated link speed, which is a property of the cable and only changes when
/// it is re-plugged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub rx: u64,
    pub tx: u64,
    pub link_rx: u64,
    pub link_tx: u64,
}

/// The pure core of one sampling step: counters in, rates out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Step {
    pub rate: Sample,
    /// Bytes gained in this step, before rounding to a rate: the totals the
    /// panel shows must add up even when the sample interval wobbles.
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

/// Byte increase between two readings of a counter.
///
/// A smaller current value means the counter restarted (the adapter reset, or
/// the driver was reloaded), so the new value *is* the traffic seen since then;
/// crediting it is what the Go sampler does, and it keeps the total monotonic.
pub(crate) fn delta(cur: u64, prev: u64) -> u64 {
    if cur < prev {
        cur
    } else {
        cur - prev
    }
}

/// Bytes per second over `elapsed`, rounded to the nearest whole byte.
fn per_second(bytes: u64, seconds: f64) -> u64 {
    if seconds <= 0.0 {
        return 0;
    }
    (bytes as f64 / seconds).round() as u64
}

/// Turn two counter snapshots plus the elapsed time into a rate.
///
/// `None` means the two readings are too close together to divide by (a clock
/// that does not advance, e.g. a mocked timer), which is also how the Go
/// sampler avoids a divide-by-zero.
pub(crate) fn step(prev: &Counters, cur: &Counters, elapsed: Duration) -> Option<Step> {
    let seconds = elapsed.as_secs_f64();
    // NaN or a non-finite span cannot yield a rate; guarding both keeps the
    // comparison total instead of relying on NaN falling through `>`.
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    let rx_bytes = delta(cur.rx, prev.rx);
    let tx_bytes = delta(cur.tx, prev.tx);
    Some(Step {
        rate: Sample {
            rx: per_second(rx_bytes, seconds),
            tx: per_second(tx_bytes, seconds),
        },
        rx_bytes,
        tx_bytes,
    })
}

/// Rolling sampler for one interface.
#[derive(Debug, Default)]
pub struct Sampler {
    /// Newest sample last, at most [`HISTORY_LEN`] entries.
    pub history: Vec<Sample>,
    prev: Option<Counters>,
    prev_at: Option<Instant>,
    /// Cleared and re-read together with `prev`, so totals never mix counters
    /// from two different adapters.
    totals: Sample,
    link: Sample,
}

impl Sampler {
    pub fn new() -> Self {
        Sampler::default()
    }

    /// Read the counters and return the rate since the previous poll.
    ///
    /// The first successful poll only establishes the baseline: it returns zero
    /// rather than a rate measured against process start, which would be a
    /// meaningless spike.
    pub fn poll(&mut self, iface: &str) -> Result<Sample> {
        match self.observe(imp::counters_for(iface), Instant::now()) {
            Some(rate) => Ok(rate),
            None => Err(crate::Error::msg(format!(
                "no counters for interface {iface:?}"
            ))),
        }
    }

    /// Cumulative traffic since the first poll.
    pub fn totals(&self) -> Sample {
        self.totals
    }

    /// Negotiated link speed in bits per second (zero when unknown), the unit the
    /// panel prints and the Windows counters already report.
    pub fn link_speed(&self) -> Sample {
        self.link
    }

    /// One sampling step against counters someone else read.
    ///
    /// `None` for the counters means the platform could not report them (an
    /// interface that vanished, or a platform without counter support): no
    /// sample is recorded and no error state is kept, exactly like the Go
    /// monitor, which simply reports nothing.
    fn observe(&mut self, counters: Option<Counters>, now: Instant) -> Option<Sample> {
        let counters = counters?;
        let Some(prev) = self.prev else {
            self.prev = Some(counters);
            self.prev_at = Some(now);
            self.link = Sample::new(counters.link_rx, counters.link_tx);
            return Some(Sample::default());
        };
        let elapsed = now.saturating_duration_since(self.prev_at.unwrap_or(now));
        self.prev = Some(counters);
        self.prev_at = Some(now);
        self.link = Sample::new(counters.link_rx, counters.link_tx);

        let step = step(&prev, &counters, elapsed)?;
        self.totals.rx = self.totals.rx.saturating_add(step.rx_bytes);
        self.totals.tx = self.totals.tx.saturating_add(step.tx_bytes);
        self.record(step.rate);
        Some(step.rate)
    }

    fn record(&mut self, sample: Sample) {
        self.history.push(sample);
        if self.history.len() > HISTORY_LEN {
            self.history.drain(..self.history.len() - HISTORY_LEN);
        }
    }
}

/// `netstat -ibn` counters, used on the BSDs.
///
/// Both fixtures are real layouts: macOS has no `Idrop` column and FreeBSD
/// inserts one, so the column indexes are looked up by header name rather than
/// assumed. Within one interface the `<Link#N>` row carries the totals for the
/// whole link; the address rows repeat them per address.
#[allow(dead_code)] // BSD only; tested on every platform.
pub(crate) fn parse_netstat_counters(text: &str, iface: &str) -> Option<Counters> {
    let mut in_column: Option<usize> = None;
    let mut out_column: Option<usize> = None;
    let mut link: Option<Counters> = None;
    let mut busiest: Option<Counters> = None;

    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() {
            continue;
        }
        if in_column.is_none() || out_column.is_none() {
            let found = (
                fields.iter().position(|f| *f == "Ibytes"),
                fields.iter().position(|f| *f == "Obytes"),
            );
            if let (Some(rx), Some(tx)) = found {
                in_column = Some(rx);
                out_column = Some(tx);
            }
            continue;
        }
        let (rx_at, tx_at) = (in_column?, out_column?);

        if fields.first() != Some(&iface) {
            continue;
        }
        let Some(rx) = fields.get(rx_at).and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let Some(tx) = fields.get(tx_at).and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let counters = Counters {
            rx,
            tx,
            link_rx: 0,
            link_tx: 0,
        };
        if fields
            .get(2)
            .map(|n| n.starts_with("<Link#"))
            .unwrap_or(false)
        {
            link = Some(counters);
        }
        // Fallback when no `<Link#>` row is present: the busiest address row.
        match busiest {
            Some(current) if current.rx >= rx => {}
            _ => busiest = Some(counters),
        }
    }
    link.or(busiest)
}

// ---------------------------------------------------------------------------
// Windows: the MIB interface table.

#[cfg(windows)]
mod imp {
    use super::Counters;

    /// Octet counters for `iface`, or for the busiest adapter when the name is
    /// empty or unknown — the user who configured no interface means "the one
    /// that is actually carrying traffic".
    pub(crate) fn counters_for(iface: &str) -> Option<Counters> {
        let rows = crate::netif::winif::rows()?;
        if rows.is_empty() {
            return None;
        }
        let want = iface.trim();
        if !want.is_empty() {
            if let Some(row) = rows
                .iter()
                .find(|row| row.alias.trim().eq_ignore_ascii_case(want))
            {
                return Some(from_row(row));
            }
        }
        // Strict `>` keeps the first of equal rows, like the Go loop.
        let mut best = &rows[0];
        for row in &rows[1..] {
            if row.in_octets.saturating_add(row.out_octets)
                > best.in_octets.saturating_add(best.out_octets)
            {
                best = row;
            }
        }
        if best.in_octets == 0 && best.out_octets == 0 {
            // An idle machine looks the same as a broken one; refuse rather than
            // report a permanent 0/0 flat line.
            return None;
        }
        Some(from_row(best))
    }

    fn from_row(row: &crate::netif::winif::IfRow) -> Counters {
        Counters {
            rx: row.in_octets,
            tx: row.out_octets,
            link_rx: row.link_rx,
            link_tx: row.link_tx,
        }
    }
}

/// The `speed` file of a Linux interface is in Mbit/s; the rest of the sampler
/// works in bits per second.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn link_bits(mbit: u64) -> u64 {
    mbit.saturating_mul(1_000_000)
}

// ---------------------------------------------------------------------------
// Linux: sysfs counters.

#[cfg(target_os = "linux")]
mod imp {
    use super::{link_bits, Counters};

    pub(crate) fn counters_for(iface: &str) -> Option<Counters> {
        let name = if iface.trim().is_empty() {
            default_interface()?
        } else {
            iface.trim().to_string()
        };
        let statistics = format!("/sys/class/net/{name}/statistics");
        let rx = read_u64(&format!("{statistics}/rx_bytes"))?;
        let tx = read_u64(&format!("{statistics}/tx_bytes"))?;
        // `speed` holds the negotiated rate in Mbit/s; `link_rx` is bits per
        // second everywhere else (the Windows counters and the panel format), so
        // scale to bits and leave bytes out of it — dividing here made a 100 Mbit
        // link read as 12.5 Mbit.
        let link_rx = read_u64(&format!("/sys/class/net/{name}/speed"))
            .map(link_bits)
            .unwrap_or(0);
        Some(Counters {
            rx,
            tx,
            link_rx,
            link_tx: link_rx,
        })
    }

    fn read_u64(path: &str) -> Option<u64> {
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    }

    fn default_interface() -> Option<String> {
        let text = std::fs::read_to_string("/proc/net/route").ok()?;
        crate::netif::parse_proc_route(&text).map(|(iface, _)| iface)
    }
}

// ---------------------------------------------------------------------------
// BSD and macOS: `netstat -ibn`.

#[cfg(all(unix, not(target_os = "linux")))]
mod imp {
    use super::{parse_netstat_counters, Counters};

    pub(crate) fn counters_for(iface: &str) -> Option<Counters> {
        let out = std::process::Command::new("netstat")
            .args(["-ibn"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let name = if iface.trim().is_empty() {
            crate::netif::default_route_name()?
        } else {
            iface.trim().to_string()
        };
        parse_netstat_counters(&text, &name)
    }
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::Counters;

    /// No counter source on this platform; the caller reports "no counters".
    pub(crate) fn counters_for(_iface: &str) -> Option<Counters> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_and_totals_follow_the_go_test() {
        // netspeed_test.go TestRateAndTotals: baseline at 1000 bytes, then
        // +2000 bytes one second later.
        let prev = Counters {
            rx: 1000,
            tx: 500,
            link_rx: 100_000_000,
            link_tx: 100_000_000,
        };
        let cur = Counters { rx: 3000, ..prev };

        let mut sampler = Sampler::new();
        // The first reading only sets the baseline and reports a zero rate.
        let now = Instant::now();
        assert_eq!(
            sampler.observe(Some(prev), now),
            Some(Sample::default()),
            "first sample must not report a rate"
        );

        let rate = sampler
            .observe(Some(cur), now + Duration::from_secs(1))
            .expect("second sample");
        assert_eq!(rate, Sample { rx: 2000, tx: 0 }, "rate over one second");
        assert_eq!(sampler.totals().rx, 2000, "RxTotal");
        assert_eq!(
            sampler.link_speed(),
            Sample {
                rx: 100_000_000,
                tx: 100_000_000
            }
        );
        assert_eq!(sampler.history.len(), 1, "baseline is not a history entry");
        assert_eq!(sampler.history[0], rate);
    }

    #[test]
    fn a_counter_reset_is_credited_as_new_traffic() {
        // netspeed_test.go TestCounterResetIsTreatedAsRestart: 5000 → 300 must
        // yield a non-negative rate and a total of 300.
        let mut sampler = Sampler::new();
        let now = Instant::now();
        sampler.observe(
            Some(Counters {
                rx: 5000,
                ..Default::default()
            }),
            now,
        );
        let rate = sampler
            .observe(
                Some(Counters {
                    rx: 300,
                    ..Default::default()
                }),
                now + Duration::from_secs(1),
            )
            .expect("second sample");
        assert_eq!(rate.rx, 300, "reset must not go negative");
        assert_eq!(sampler.totals().rx, 300, "reset credited as the new value");
    }

    #[test]
    fn history_is_bounded_to_sixty_samples() {
        // netspeed_test.go TestHistoryIsBounded, driven directly.
        let mut sampler = Sampler::new();
        let now = Instant::now();
        let mut rx = 0u64;
        sampler.observe(Some(Counters::default()), now);
        for i in 1..=(HISTORY_LEN + 25) {
            rx += 100;
            sampler.observe(
                Some(Counters {
                    rx,
                    ..Default::default()
                }),
                now + Duration::from_secs(i as u64),
            );
        }
        assert_eq!(
            sampler.history.len(),
            HISTORY_LEN,
            "history must stay trimmed"
        );
        // Newest last.
        assert_eq!(
            sampler.history.last().copied(),
            Some(Sample { rx: 100, tx: 0 })
        );
    }

    #[test]
    fn unavailable_counters_report_nothing() {
        // netspeed_test.go TestUnavailablePlatformReportsNothing.
        let mut sampler = Sampler::new();
        assert_eq!(sampler.observe(None, Instant::now()), None);
        assert!(sampler.history.is_empty(), "no sample may be recorded");
        assert_eq!(sampler.totals(), Sample::default());
    }

    #[test]
    fn zero_elapsed_time_yields_no_rate() {
        let prev = Counters {
            rx: 10,
            ..Default::default()
        };
        let cur = Counters {
            rx: 20,
            ..Default::default()
        };
        assert_eq!(step(&prev, &cur, Duration::ZERO), None);
        // Sub-second intervals are fine as long as time advanced; a poll that
        // happens 250 ms after the last one must scale, not truncate.
        let quick = step(&prev, &cur, Duration::from_millis(250)).expect("step");
        assert_eq!(quick.rate.rx, 40);
        assert_eq!(quick.rx_bytes, 10);
    }

    #[test]
    fn delta_never_underflows() {
        assert_eq!(delta(100, 40), 60);
        assert_eq!(delta(40, 100), 40);
        assert_eq!(delta(u64::MAX, 0), u64::MAX);
    }

    // The two fixtures are copied verbatim from netstat_test.go.
    const MACOS_FIXTURE: &str = "
Name       Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll
lo0       16384 <Link#1>                          12834     0    1283408    12834     0    1283408     0
lo0       16384 127           127.0.0.1           12834     -    1283408    12834     -    1283408     -
en0       1500  <Link#4>    a4:fa:76:44:ba:e8   9973421     0 2225405286  7654321     0  885766356     0
en0       1500  172.18        172.18.80.48        9973421     - 2225405286  7654321     -  885766356     -
";

    const FREEBSD_FIXTURE: &str = "
Name    Mtu Network       Address              Ipkts Ierrs Idrop     Ibytes    Opkts Oerrs     Obytes  Coll
lo0    16384 <Link#1>                          12834     0     0    1283408    12834     0    1283408     0
em0    1500 <Link#1>     00:11:22:33:44:55  4444129     0     3  9995405286  1114321     0  1885766356     0
";

    #[test]
    fn netstat_counters_macos_prefer_the_link_row() {
        let counters = parse_netstat_counters(MACOS_FIXTURE, "en0").expect("en0");
        assert_eq!(
            (counters.rx, counters.tx),
            (2_225_405_286, 885_766_356),
            "want the <Link#4> row"
        );
    }

    #[test]
    fn netstat_counters_freebsd_handles_the_idrop_column() {
        // The extra Idrop column shifts the indexes; a positional parser would
        // read Ipkts as Ibytes here.
        let counters = parse_netstat_counters(FREEBSD_FIXTURE, "em0").expect("em0");
        assert_eq!((counters.rx, counters.tx), (9_995_405_286, 1_885_766_356));
    }

    #[test]
    fn the_linux_speed_file_is_reported_in_bits() {
        // sysfs says 100 (Mbit/s) for a 100BASE-T link; the panel prints
        // "链路 100 Mbps" from bits per second, so this must stay 1e8 and not
        // 1.25e7 (which is what dividing by eight produced on Linux only).
        assert_eq!(link_bits(100), 100_000_000);
        assert_eq!(link_bits(1000), 1_000_000_000);
        assert_eq!(link_bits(0), 0);
    }

    #[test]
    fn netstat_counters_reject_an_unknown_interface() {
        assert!(parse_netstat_counters(MACOS_FIXTURE, "en9").is_none());
        assert!(parse_netstat_counters("", "en0").is_none());
    }
}

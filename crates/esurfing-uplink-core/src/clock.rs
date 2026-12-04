//! Local time stamps without a date-time crate.
//!
//! The client only needs four shapes - `2026-12-04 10:48:25`, the log form with
//! slashes, RFC 3339 for the diagnostics document, and `20261204-104825` for its
//! file name - so a civil-date conversion is cheaper than linking a whole
//! timezone database. Windows hands out the local wall clock directly; elsewhere
//! `localtime_r` does.

/// One instant, kept as the local wall clock plus the offset it was read at, so
/// both the plain forms and RFC 3339 can be produced from it later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// Seconds since the Unix epoch of the *local* wall clock (i.e. UTC plus
    /// `offset`), which is what the text forms print.
    local_unix: i64,
    /// Seconds east of UTC in force at that instant.
    offset: i32,
    nanos: u32,
}

impl Stamp {
    /// Read the clock.
    pub fn now() -> Stamp {
        let (local_unix, offset, nanos) = platform_now();
        Stamp {
            local_unix,
            offset,
            nanos,
        }
    }

    /// Build a stamp from civil fields, for tests and for formatting checks.
    pub fn from_civil(
        year: i64,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        offset: i32,
    ) -> Stamp {
        Stamp {
            local_unix: civil_to_unix(year, month, day, hour, minute, second),
            offset,
            nanos: 0,
        }
    }

    /// `2026-12-04 10:48:25` - the form the log lines and the panel use.
    pub fn text(&self) -> String {
        let (y, mo, d, h, mi, s) = unix_to_civil(self.local_unix);
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
    }

    /// `2026/12/04 10:48:25` - the prefix the logger writes.
    pub fn log_text(&self) -> String {
        let (y, mo, d, h, mi, s) = unix_to_civil(self.local_unix);
        format!("{y:04}/{mo:02}/{d:02} {h:02}:{mi:02}:{s:02}")
    }

    /// `2026-12-04T10:48:25+08:00`, matching what the Go build wrote.
    pub fn rfc3339(&self) -> String {
        let (y, mo, d, h, mi, s) = unix_to_civil(self.local_unix);
        let (sign, hours, minutes) = offset_parts(self.offset);
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}{sign}{hours:02}:{minutes:02}")
    }

    /// `2026-12-04T10:48:25.123456700+08:00` - the fractional form the speed
    /// sample carries.
    pub fn rfc3339_nanos(&self) -> String {
        let (y, mo, d, h, mi, s) = unix_to_civil(self.local_unix);
        let (sign, hours, minutes) = offset_parts(self.offset);
        format!(
            "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:09}{sign}{hours:02}:{minutes:02}",
            self.nanos
        )
    }

    /// `20261204-104825` - the diagnostics file name.
    pub fn compact(&self) -> String {
        let (y, mo, d, h, mi, s) = unix_to_civil(self.local_unix);
        format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
    }
}

/// The timestamp the log lines and `last_ok` use, read once per call.
pub fn now_text() -> String {
    Stamp::now().text()
}

/// The logger prefix form.
pub fn now_log_text() -> String {
    Stamp::now().log_text()
}

fn offset_parts(offset: i32) -> (char, i32, i32) {
    let sign = if offset < 0 { '-' } else { '+' };
    let abs = offset.abs();
    (sign, abs / 3600, (abs % 3600) / 60)
}

/// Days since 1970-01-01 to a civil date, by Howard Hinnant's `civil_from_days`.
fn unix_to_civil(unix: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    let h = (secs / 3600) as u32;
    let mi = ((secs % 3600) / 60) as u32;
    let s = (secs % 60) as u32;
    (year, m, d, h, mi, s)
}

/// A civil date to seconds since the epoch, by `days_from_civil`.
fn civil_to_unix(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
extern "system" {
    fn GetLocalTime(lp_system_time: *mut SystemTime);
    fn GetSystemTime(lp_system_time: *mut SystemTime);
}

#[cfg(windows)]
fn platform_now() -> (i64, i32, u32) {
    use std::time::{SystemTime as StdSystemTime, UNIX_EPOCH};
    let mut local = SystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    let mut utc = local;
    // Both calls read the same clock; a one-second skew can only move the
    // offset, never the printed time, because the text forms use the local
    // wall clock that Windows already handed us.
    unsafe {
        GetLocalTime(&mut local);
        GetSystemTime(&mut utc);
    }
    let local_unix = civil_to_unix(
        local.year as i64,
        local.month as u32,
        local.day as u32,
        local.hour as u32,
        local.minute as u32,
        local.second as u32,
    );
    let utc_unix = civil_to_unix(
        utc.year as i64,
        utc.month as u32,
        utc.day as u32,
        utc.hour as u32,
        utc.minute as u32,
        utc.second as u32,
    );
    let nanos = StdSystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    (local_unix, (local_unix - utc_unix) as i32, nanos)
}

#[cfg(unix)]
fn platform_now() -> (i64, i32, u32) {
    use std::time::{SystemTime as StdSystemTime, UNIX_EPOCH};
    let now = StdSystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as libc::time_t;
    let nanos = now.subsec_nanos();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let local_unix = unsafe {
        if libc::localtime_r(&secs, &mut tm).is_null() {
            secs as i64
        } else {
            civil_to_unix(
                tm.tm_year as i64 + 1900,
                (tm.tm_mon + 1) as u32,
                tm.tm_mday as u32,
                tm.tm_hour as u32,
                tm.tm_min as u32,
                tm.tm_sec as u32,
            )
        }
    };
    let offset = (local_unix - secs as i64) as i32;
    (local_unix, offset, nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_round_trip() {
        // 2026-12-04 10:48:25 in UTC is 1796371705.
        let stamp = Stamp::from_civil(2026, 12, 4, 10, 48, 25, 0);
        assert_eq!(stamp.local_unix, 1_796_381_305);
        assert_eq!(stamp.text(), "2026-12-04 10:48:25");
        assert_eq!(stamp.log_text(), "2026/12/04 10:48:25");
        assert_eq!(stamp.compact(), "20261204-104825");
    }

    #[test]
    fn rfc3339_carries_the_offset() {
        let east = Stamp::from_civil(2026, 12, 4, 10, 48, 25, 8 * 3600);
        assert_eq!(east.rfc3339(), "2026-12-04T10:48:25+08:00");
        let west = Stamp::from_civil(2026, 12, 4, 10, 48, 25, -(5 * 3600 + 30 * 60));
        assert_eq!(west.rfc3339(), "2026-12-04T10:48:25-05:30");
    }

    #[test]
    fn leap_days_survive_the_conversion() {
        let leap = Stamp::from_civil(2024, 2, 29, 0, 0, 0, 0);
        assert_eq!(leap.text(), "2024-02-29 00:00:00");
        let next = Stamp::from_civil(2024, 3, 1, 0, 0, 0, 0);
        assert_eq!(next.local_unix - leap.local_unix, 86_400);
    }

    #[test]
    fn the_epoch_is_a_thursday_in_january() {
        let epoch = Stamp::from_civil(1970, 1, 1, 0, 0, 0, 0);
        assert_eq!(epoch.local_unix, 0);
        assert_eq!(epoch.text(), "1970-01-01 00:00:00");
    }

    #[test]
    fn now_is_close_to_the_clock() {
        use std::time::{SystemTime as StdSystemTime, UNIX_EPOCH};
        let stamp = Stamp::now();
        let utc = StdSystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let skew = (stamp.local_unix - stamp.offset as i64) - utc;
        assert!(skew.abs() <= 2, "clock skew of {skew} s");
        assert_eq!(stamp.text().len(), 19);
    }
}

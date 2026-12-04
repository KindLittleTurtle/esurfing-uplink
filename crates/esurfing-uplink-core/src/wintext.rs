//! Console code page handling. PowerShell 5.1 prints in the machine ANSI code
//! page; decoding it as UTF-8 turns "以太网 3" into mojibake before it ever
//! reaches a config file.
//!
//! Two problems are solved together, as in the Go package:
//!
//! - child processes (Windows PowerShell 5.1) write text in the ANSI/OEM code
//!   page, so capturing a `Get-NetAdapter` name yields GBK bytes that are not
//!   valid UTF-8 — [`decode_acp`] fixes that;
//! - this program writes UTF-8 while `cmd.exe` renders it with a code page such
//!   as 936 — [`enable_utf8_console`] switches the console to 65001.

/// The UTF-8 code page.
#[cfg(windows)]
const CP_UTF8: u32 = 65001;

/// `MultiByteToWideChar` flags: no flags means "substitute invalid sequences
/// with U+FFFD", which is what the Go code asks for too.
#[cfg(windows)]
const MB_ERR_NONE: u32 = 0;

// `windows-sys` gates `MultiByteToWideChar`/`GetACP` behind `Win32_Globalization`,
// which this crate does not enable (and `Cargo.toml` is outside this module's
// scope), so the two kernel32 entry points are declared here. kernel32 is linked
// by every Windows target, so no `#[link]` attribute is needed.
#[cfg(windows)]
extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        flags: u32,
        string: *const u8,
        char_count: i32,
        buffer: *mut u16,
        buffer_count: i32,
    ) -> i32;
    fn GetACP() -> u32;
}

/// The ANSI code page of this machine (936 on Chinese Windows).
#[cfg(windows)]
pub fn acp() -> u32 {
    match unsafe { GetACP() } {
        0 => 936,
        cp => cp,
    }
}

/// Off Windows every console is UTF-8 already; `GetACP` has no equivalent.
#[cfg(not(windows))]
pub fn acp() -> u32 {
    65001
}

/// Drop a UTF-8 byte order mark, which PowerShell sometimes prepends.
pub fn trim_bom(bytes: &[u8]) -> &[u8] {
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => rest,
        _ => bytes,
    }
}

/// Decode bytes produced by a Windows ANSI code page into a `String`.
///
/// Valid UTF-8 is returned unchanged, so calling this on already-UTF-8 text is
/// safe (Go's `DecodeACP` relies on the same property).
pub fn decode_acp(bytes: &[u8]) -> String {
    let bytes = trim_bom(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    from_code_page(acp(), bytes)
}

/// Interpret `bytes` as `cp`, replacing anything undecodable instead of failing.
#[cfg(windows)]
fn from_code_page(cp: u32, bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let len = match i32::try_from(bytes.len()) {
        Ok(n) => n,
        // Beyond i32::MAX the buffer is not something PowerShell produced; fall
        // back to the lossy UTF-8 reading rather than failing.
        Err(_) => return String::from_utf8_lossy(bytes).into_owned(),
    };
    let wide_len = unsafe {
        MultiByteToWideChar(
            cp,
            MB_ERR_NONE,
            bytes.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
        )
    };
    if wide_len <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut wide = vec![0u16; wide_len as usize];
    let written = unsafe {
        MultiByteToWideChar(
            cp,
            MB_ERR_NONE,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            wide_len,
        )
    };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    String::from_utf16_lossy(&wide[..written as usize])
}

#[cfg(not(windows))]
fn from_code_page(_cp: u32, bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Switch our own console output to UTF-8 (no-op when there is no console).
///
/// Like the Go `UseUTF8` this happens at most once per process and does nothing
/// when stdout is redirected (a log file or a pipe should stay UTF-8 bytes, and
/// changing the code page there would only affect the pipe).
pub fn enable_utf8_console() {
    #[cfg(windows)]
    {
        use std::sync::Once;

        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
            use windows_sys::Win32::System::Console::{
                GetConsoleMode, GetConsoleOutputCP, GetStdHandle, SetConsoleCP, SetConsoleOutputCP,
                STD_OUTPUT_HANDLE,
            };

            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            if out.is_null() || out == INVALID_HANDLE_VALUE {
                return;
            }
            let mut mode: u32 = 0;
            if GetConsoleMode(out, &mut mode) == 0 {
                // Not a console (redirected to a file or a pipe): leave it alone.
                return;
            }
            if GetConsoleOutputCP() == CP_UTF8 {
                return;
            }
            SetConsoleOutputCP(CP_UTF8);
            SetConsoleCP(CP_UTF8);
        });
    }
    #[cfg(not(windows))]
    {
        // Consoles are UTF-8 already and child processes do not use legacy code
        // pages, so there is nothing to switch.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_passes_through_unchanged() {
        assert_eq!(decode_acp(b"Ethernet 3"), "Ethernet 3");
        assert_eq!(decode_acp(b""), "");
    }

    #[test]
    fn valid_utf8_is_not_re_decoded() {
        // The PowerShell prelude asks for UTF-8, so this is the normal case: a
        // Chinese adapter name arriving as proper UTF-8 must survive untouched.
        let text = "以太网 3";
        assert_eq!(decode_acp(text.as_bytes()), text);
    }

    #[test]
    fn utf8_bom_is_stripped() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"{\"ip\":\"1.2.3.4\"}");
        assert_eq!(decode_acp(&bytes), "{\"ip\":\"1.2.3.4\"}");
        assert_eq!(trim_bom(b"plain"), b"plain");
    }

    #[test]
    fn legacy_code_page_bytes_do_not_panic() {
        // "以太网 3" in GBK/CP936 — invalid UTF-8, and the sequence the ANSI
        // decode path exists for. CP437 machines render it differently; the
        // contract is only that it decodes to *something* complete.
        let gbk: Vec<u8> = vec![0xD2, 0xD4, 0xCC, 0xAB, 0xCD, 0xF8, b' ', b'3'];
        assert!(
            std::str::from_utf8(&gbk).is_err(),
            "fixture must not be valid UTF-8"
        );
        let text = decode_acp(&gbk);
        assert!(!text.is_empty(), "decoded text was empty");
        assert!(
            !text.contains('\u{FFFD}'),
            "unexpected replacement char in {text:?}"
        );

        // An orphaned lead byte and a lone high byte: the decoder must substitute
        // rather than fail or panic.
        let broken = [0x81u8, 0xFF, 0x41];
        let _ = decode_acp(&broken);
    }

    #[test]
    fn acp_is_a_sane_code_page() {
        assert!(acp() == 65001 || acp() > 0);
    }
}

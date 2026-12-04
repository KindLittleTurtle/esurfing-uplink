//! Platform password protection. Windows uses DPAPI with machine scope, so a
//! boot-time task can read it with no user signed in; elsewhere the caller falls
//! back to clear text (an empty string means "not protected").

use crate::Result;

/// Protect a secret, returning a base64 blob. An empty return means the platform
/// has no protection available and the caller must store clear text.
pub fn protect(plain: &str) -> Result<String> {
    imp::protect(plain)
}

/// Resolve a blob produced by [`protect`].
///
/// An empty blob is not an error: there is nothing protected, so the empty
/// string is the answer.
pub fn unprotect(blob: &str) -> Result<String> {
    if blob.is_empty() {
        return Ok(String::new());
    }
    imp::unprotect(blob)
}

#[cfg(windows)]
mod imp {
    use std::ptr;

    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use windows_sys::Win32::Foundation::{LocalFree, BOOL, HLOCAL};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPT_INTEGER_BLOB,
    };

    use crate::{Error, Result};

    /// `CRYPTPROTECT_LOCAL_MACHINE`: the blob is bound to the machine, not to the
    /// user who encrypted it, so a service/SYSTEM task can decrypt it. There is
    /// deliberately no `CRYPTPROTECT_UI_FORBIDDEN`-driven prompt: with no prompt
    /// structure supplied DPAPI never shows UI, it just fails.
    const FLAGS: u32 = CRYPTPROTECT_LOCAL_MACHINE;

    fn last_error(what: &str) -> Error {
        Error::Crypto(format!("{what}: {}", std::io::Error::last_os_error()))
    }

    /// A `DATA_BLOB` over a caller-owned buffer. `pbData` stays null for an empty
    /// slice, which DPAPI accepts as an empty input.
    fn blob(buffer: &mut [u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: buffer.len() as u32,
            pbData: if buffer.is_empty() {
                ptr::null_mut()
            } else {
                buffer.as_mut_ptr()
            },
        }
    }

    /// Copy DPAPI's output out and release it with `LocalFree`, as the API requires.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let bytes = if out.cbData == 0 || out.pbData.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec()
        };
        if !out.pbData.is_null() {
            // Freeing a null pointer is a no-op; freeing anything else here is
            // mandatory or the blob leaks in our own process.
            LocalFree(out.pbData as HLOCAL);
        }
        bytes
    }

    pub fn protect(plain: &str) -> Result<String> {
        if plain.is_empty() {
            // Nothing to protect; the caller treats "" as "no protection".
            return Ok(String::new());
        }
        let mut input_bytes = plain.as_bytes().to_vec();
        let input = blob(&mut input_bytes);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        let ok: BOOL = unsafe {
            CryptProtectData(
                &input,
                ptr::null(), // no description
                ptr::null(), // no optional entropy
                ptr::null(), // reserved
                ptr::null(), // no prompt structure -> never shows UI
                FLAGS,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(last_error("CryptProtectData"));
        }
        let blob_bytes = unsafe { take(out) };
        if blob_bytes.is_empty() {
            return Err(Error::Crypto(
                "CryptProtectData returned an empty blob".into(),
            ));
        }
        Ok(STANDARD.encode(blob_bytes))
    }

    pub fn unprotect(blob_text: &str) -> Result<String> {
        let mut raw = STANDARD
            .decode(blob_text)
            .map_err(|e| Error::Crypto(format!("protected secret is not base64: {e}")))?;
        if raw.is_empty() {
            return Err(Error::Crypto("empty protected secret".into()));
        }
        let input = blob(&mut raw);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };

        let ok: BOOL = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(), // description out (discarded)
                ptr::null(),     // no optional entropy: must match the encryptor
                ptr::null(),     // reserved
                ptr::null(),     // no prompt structure
                0,               // flags must be 0 when decrypting
                &mut out,
            )
        };
        if ok == 0 {
            return Err(last_error("CryptUnprotectData"));
        }
        let plain = unsafe { take(out) };
        String::from_utf8(plain)
            .map_err(|e| Error::Crypto(format!("protected secret is not UTF-8: {e}")))
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::Result;

    /// No platform protection off Windows: the config file itself is written
    /// with mode 0600, and the caller keeps the password in clear text.
    pub fn protect(_plain: &str) -> Result<String> {
        Ok(String::new())
    }

    pub fn unprotect(_blob: &str) -> Result<String> {
        Ok(String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;

    #[test]
    fn empty_input_protects_to_nothing() {
        assert_eq!(protect("").expect("protect empty"), "");
    }

    #[test]
    fn empty_blob_unprotects_to_the_empty_string() {
        assert_eq!(unprotect("").expect("unprotect empty"), "");
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip() {
        let sealed = protect("your-password").expect("protect");
        assert!(!sealed.is_empty(), "DPAPI produced no blob");
        // The blob really is base64 of DPAPI output, not the plain text.
        assert_ne!(sealed, "your-password");
        let raw = STANDARD.decode(&sealed).expect("blob is base64");
        assert!(!raw.is_empty());
        assert_eq!(unprotect(&sealed).expect("unprotect"), "your-password");
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip_handles_non_ascii_and_long_secrets() {
        let secrets = ["密码 with spaces".to_string(), "x".repeat(1024)];
        for secret in &secrets {
            let sealed = protect(secret).expect("protect");
            assert_eq!(unprotect(&sealed).expect("unprotect"), *secret);
        }
    }

    #[cfg(windows)]
    #[test]
    fn unprotect_rejects_a_corrupt_blob() {
        assert!(unprotect("not-base64!!").is_err());
        let bogus = STANDARD.encode(b"this is not a dpapi blob");
        assert!(unprotect(&bogus).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_falls_back_to_clear_text() {
        assert_eq!(protect("hunter2").expect("protect"), "");
        assert_eq!(unprotect("anything").expect("unprotect"), "");
    }
}

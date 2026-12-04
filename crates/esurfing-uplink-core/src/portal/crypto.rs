//! Body ciphers: triple modified-TEA (CBC and ECB) and double AES-128-CBC, all
//! with the vendor's zero padding, plus the uppercase-hex framing the portal
//! expects.
//!
//! Ported one-for-one from `internal/portal/cdc_crypto.go`. The wire format is
//! unforgiving: a reversed key-slice order or a zero IV still round-trips against
//! itself, so only the fixed vectors in the tests prove the port is the vendor's
//! cipher and not merely self-consistent.

use crate::portal::keytable::{
    lookup, AlgoEntry, ALGO_TABLE, FAM_AES_CBC, FAM_TEA_CBC, FAM_TEA_ECB,
};
use crate::{Error, Result};

const TEA_DELTA: u32 = 0x9E37_79B9;

/// Forward byte swap: what the Go `bswap32` does, applied so that the little-endian
/// words the vendor stores in its key/IV buffers line up with the big-endian words
/// the TEA rounds work on.
fn bswap32(x: u32) -> u32 {
    x.swap_bytes()
}

/// One 32-round encryption layer of the vendor variant. The round sum grows by
/// delta, and both the key index and the sum are re-derived inside the round.
fn tea_enc_layer(mut v0: u32, mut v1: u32, k: &[u32; 4]) -> (u32, u32) {
    let mut s: u32 = 0;
    for _ in 0..32 {
        v0 = v0.wrapping_add(
            (v1 << 4 ^ v1 >> 5)
                .wrapping_add(v1 ^ s)
                .wrapping_add(k[(s & 3) as usize]),
        );
        s = s.wrapping_add(TEA_DELTA);
        v1 = v1.wrapping_add(
            (v0 << 4 ^ v0 >> 5)
                .wrapping_add(v0 ^ s)
                .wrapping_add(k[((s >> 11) & 3) as usize]),
        );
    }
    (v0, v1)
}

/// The matching decryption layer. Note the separate `kidx` counter: the vendor's
/// decrypt walks the key with its own accumulator rather than reusing `s`, and the
/// two drift apart by design.
fn tea_dec_layer(mut v0: u32, mut v1: u32, k: &[u32; 4]) -> (u32, u32) {
    let mut s: u32 = 0xC6EF_3720; // 32 * delta
    let mut kidx: u32 = 0x28B7_BD67;
    for _ in 0..32 {
        v1 = v1.wrapping_sub(
            (v0 << 4 ^ v0 >> 5)
                .wrapping_add(v0 ^ s)
                .wrapping_add(k[((s >> 11) & 3) as usize]),
        );
        s = s.wrapping_add(0x61C8_8647); // sum -= delta
        v0 = v0.wrapping_sub(
            k[(kidx & 3) as usize]
                .wrapping_add(v1 ^ kidx)
                .wrapping_add(v1 << 4 ^ v1 >> 5),
        );
        kidx = kidx.wrapping_add(0x61C8_8647);
    }
    (v0, v1)
}

/// Split the 48-byte key into the three 16-byte sub-keys, each word byte-swapped.
fn tea_layers(key: &[u8]) -> Result<[[u32; 4]; 3]> {
    if key.len() < 48 {
        return Err(Error::Crypto(format!(
            "algo key is {} bytes, triple modified-TEA needs 48",
            key.len()
        )));
    }
    let mut out = [[0u32; 4]; 3];
    for (layer, words) in out.iter_mut().enumerate() {
        for (i, word) in words.iter_mut().enumerate() {
            let off = layer * 16 + i * 4;
            *word = bswap32(u32::from_le_bytes([
                key[off],
                key[off + 1],
                key[off + 2],
                key[off + 3],
            ]));
        }
    }
    Ok(out)
}

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn wr32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn zero_pad_blocks(data: &[u8], block: usize) -> Vec<u8> {
    let mut total = data.len().div_ceil(block) * block;
    if total == 0 {
        total = block;
    }
    let mut buf = vec![0u8; total];
    buf[..data.len()].copy_from_slice(data);
    buf
}

fn tea_triple_cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let k = tea_layers(key)?;
    let mut buf = zero_pad_blocks(data, 8);
    let mut prev = [0u8; 8];
    for (i, slot) in prev.iter_mut().enumerate() {
        *slot = *iv.get(i).unwrap_or(&0);
    }
    let total = buf.len();
    for off in (0..total).step_by(8) {
        let mut v0 = bswap32(rd32(&buf, off)) ^ bswap32(rd32(&prev, 0));
        let mut v1 = bswap32(rd32(&buf, off + 4)) ^ bswap32(rd32(&prev, 4));
        let (a, b) = tea_enc_layer(v0, v1, &k[2]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_enc_layer(v0, v1, &k[1]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_enc_layer(v0, v1, &k[0]);
        v0 = a;
        v1 = b;
        let mut block = [0u8; 8];
        wr32(&mut block, 0, bswap32(v0));
        wr32(&mut block, 4, bswap32(v1));
        buf[off..off + 8].copy_from_slice(&block);
        prev = block;
    }
    Ok(buf)
}

fn tea_triple_cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() || data.len() % 8 != 0 {
        return Err(Error::Crypto(format!(
            "ciphertext length {} is not a multiple of 8",
            data.len()
        )));
    }
    let k = tea_layers(key)?;
    let mut buf = data.to_vec();
    let mut prev = [0u8; 8];
    for (i, slot) in prev.iter_mut().enumerate() {
        *slot = *iv.get(i).unwrap_or(&0);
    }
    let total = data.len();
    for off in (0..total).step_by(8) {
        let mut cur = [0u8; 8];
        cur.copy_from_slice(&data[off..off + 8]);
        let mut v0 = bswap32(rd32(&buf, off));
        let mut v1 = bswap32(rd32(&buf, off + 4));
        let (a, b) = tea_dec_layer(v0, v1, &k[0]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_dec_layer(v0, v1, &k[1]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_dec_layer(v0, v1, &k[2]);
        v0 = a;
        v1 = b;
        let mut out = [0u8; 8];
        wr32(&mut out, 0, bswap32(v0 ^ bswap32(rd32(&prev, 0))));
        wr32(&mut out, 4, bswap32(v1 ^ bswap32(rd32(&prev, 4))));
        buf[off..off + 8].copy_from_slice(&out);
        prev = cur;
    }
    Ok(buf)
}

fn tea_triple_ecb_encrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let k = tea_layers(key)?;
    let mut buf = zero_pad_blocks(data, 8);
    let total = buf.len();
    for off in (0..total).step_by(8) {
        let mut v0 = bswap32(rd32(&buf, off));
        let mut v1 = bswap32(rd32(&buf, off + 4));
        // The ECB variant walks the key forwards, unlike CBC which starts at the
        // last 16-byte slice. Getting this backwards produced a self-consistent
        // round trip and a portal reply of "Error-Code 1 with an empty body".
        let (a, b) = tea_enc_layer(v0, v1, &k[0]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_enc_layer(v0, v1, &k[1]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_enc_layer(v0, v1, &k[2]);
        v0 = a;
        v1 = b;
        wr32(&mut buf, off, bswap32(v0));
        wr32(&mut buf, off + 4, bswap32(v1));
    }
    Ok(buf)
}

fn tea_triple_ecb_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() || data.len() % 8 != 0 {
        return Err(Error::Crypto(format!(
            "ciphertext length {} is not a multiple of 8",
            data.len()
        )));
    }
    let k = tea_layers(key)?;
    let mut buf = data.to_vec();
    let total = buf.len();
    for off in (0..total).step_by(8) {
        let mut v0 = bswap32(rd32(&buf, off));
        let mut v1 = bswap32(rd32(&buf, off + 4));
        let (a, b) = tea_dec_layer(v0, v1, &k[2]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_dec_layer(v0, v1, &k[1]);
        v0 = a;
        v1 = b;
        let (a, b) = tea_dec_layer(v0, v1, &k[0]);
        v0 = a;
        v1 = b;
        wr32(&mut buf, off, bswap32(v0));
        wr32(&mut buf, off + 4, bswap32(v1));
    }
    Ok(buf)
}

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;

/// One CBC layer of double AES-128, with the protocol's zero padding (not PKCS#7:
/// the vendor pads with 0x00 and strips trailing zeros after decryption).
fn aes_cbc_layer_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if key.len() < 16 || iv.len() < 16 {
        return Err(Error::Crypto(
            "algo key/iv too short for double AES-128-CBC".into(),
        ));
    }
    let cipher = Aes128::new_from_slice(&key[..16])
        .map_err(|_| Error::Crypto("invalid AES-128 key length".into()))?;
    let mut buf = zero_pad_blocks(data, 16);
    let mut prev = [0u8; 16];
    prev.copy_from_slice(&iv[..16]);
    let total = buf.len();
    for off in (0..total).step_by(16) {
        for i in 0..16 {
            buf[off + i] ^= prev[i];
        }
        let mut block = aes::Block::default();
        block.copy_from_slice(&buf[off..off + 16]);
        cipher.encrypt_block(&mut block);
        buf[off..off + 16].copy_from_slice(&block);
        prev.copy_from_slice(&buf[off..off + 16]);
    }
    Ok(buf)
}

fn aes_cbc_layer_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if key.len() < 16 || iv.len() < 16 {
        return Err(Error::Crypto(
            "algo key/iv too short for double AES-128-CBC".into(),
        ));
    }
    if data.is_empty() || data.len() % 16 != 0 {
        return Err(Error::Crypto(format!(
            "ciphertext length {} is not a multiple of 16",
            data.len()
        )));
    }
    let cipher = Aes128::new_from_slice(&key[..16])
        .map_err(|_| Error::Crypto("invalid AES-128 key length".into()))?;
    let mut buf = data.to_vec();
    let mut prev = [0u8; 16];
    prev.copy_from_slice(&iv[..16]);
    let total = buf.len();
    for off in (0..total).step_by(16) {
        let mut cur = [0u8; 16];
        cur.copy_from_slice(&data[off..off + 16]);
        let mut block = aes::Block::default();
        block.copy_from_slice(&cur);
        cipher.decrypt_block(&mut block);
        // The IV matters: a zero IV corrupts the first block of every layer, which
        // on a double-CBC reply is the first 32 bytes - the opening of the XML.
        for i in 0..16 {
            buf[off + i] = block[i] ^ prev[i];
        }
        prev = cur;
    }
    Ok(buf)
}

fn aes_double_cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if key.len() < 32 || iv.len() < 16 {
        return Err(Error::Crypto(
            "algo key/iv too short for double AES-128-CBC".into(),
        ));
    }
    let first = aes_cbc_layer_encrypt(&key[..16], &iv[..16], data)?;
    aes_cbc_layer_encrypt(&key[16..32], &iv[..16], &first)
}

fn aes_double_cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if key.len() < 32 || iv.len() < 16 {
        return Err(Error::Crypto(
            "algo key/iv too short for double AES-128-CBC".into(),
        ));
    }
    let second = aes_cbc_layer_decrypt(&key[16..32], iv, data)?;
    aes_cbc_layer_decrypt(&key[..16], iv, &second)
}

/// Whether this build implements this entry's family.
fn family_supported(family: &str) -> bool {
    family == FAM_TEA_CBC || family == FAM_TEA_ECB || family == FAM_AES_CBC
}

/// Uppercase hex, the framing the portal expects in both directions.
pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decode hex, tolerating lower case and surrounding blanks such as a trailing CRLF
/// from the portal. `hex.DecodeString` semantics otherwise.
fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let bytes = text.trim().as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(Error::Crypto("reply is not hex: odd length".into()));
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_val(bytes[i]);
        let lo = hex_val(bytes[i + 1]);
        match (hi, lo) {
            (Some(h), Some(l)) => out.push(h << 4 | l),
            _ => {
                return Err(Error::Crypto(format!(
                    "reply is not hex: invalid byte at offset {i}"
                )))
            }
        }
        i += 2;
    }
    Ok(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn entry_for(id: &str) -> Result<&'static AlgoEntry> {
    lookup(id).ok_or_else(|| Error::Unsupported(format!("no cipher for algo id {id}")))
}

/// Encrypt plaintext XML into the uppercase-hex body the portal expects.
pub fn encrypt_body(id: &str, plain: &[u8]) -> Result<String> {
    let e = entry_for(id)?;
    let ct = match e.family {
        FAM_TEA_CBC => tea_triple_cbc_encrypt(e.key, e.iv, plain)?,
        FAM_TEA_ECB => tea_triple_ecb_encrypt(e.key, plain)?,
        FAM_AES_CBC => aes_double_cbc_encrypt(e.key, e.iv, plain)?,
        other => {
            return Err(Error::Unsupported(format!(
                "unsupported cipher family {other:?} for algo id {id}"
            )))
        }
    };
    Ok(hex_upper(&ct))
}

/// Decrypt the portal's hex reply back into XML.
pub fn decrypt_body(id: &str, hex_body: &[u8]) -> Result<String> {
    let e = entry_for(id)?;
    let text = String::from_utf8_lossy(hex_body);
    let raw = hex_decode(&text)?;
    let pt = match e.family {
        FAM_TEA_CBC => tea_triple_cbc_decrypt(e.key, e.iv, &raw)?,
        FAM_TEA_ECB => tea_triple_ecb_decrypt(e.key, &raw)?,
        FAM_AES_CBC => aes_double_cbc_decrypt(e.key, e.iv, &raw)?,
        other => {
            return Err(Error::Unsupported(format!(
                "unsupported cipher family {other:?} for algo id {id}"
            )))
        }
    };
    // Zero padding: the vendor pads with NUL and the caller wants the XML only.
    let end = pt.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    Ok(String::from_utf8_lossy(&pt[..end]).into_owned())
}

/// Whether this build can speak the cipher assigned for `id`.
pub fn algo_supported(id: &str) -> bool {
    lookup(id).is_some_and(|e| family_supported(e.family))
}

/// Human-readable family, for logs: `double AES-128-CBC/Windows`.
pub fn algo_family(id: &str) -> String {
    match lookup(id) {
        Some(e) => format!("{}/{}", e.family, e.platform),
        None => "unknown".to_string(),
    }
}

/// Every algorithm id this build can encrypt for, in table order.
pub fn algorithm_ids() -> Vec<&'static str> {
    ALGO_TABLE
        .iter()
        .filter(|(_, e)| family_supported(e.family))
        .map(|(id, _)| *id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every supported cipher must survive a round trip for payloads longer than one
    /// block. A one-block payload hides an IV mistake: the first block of a CBC layer
    /// decrypts to garbage but the rest looks fine, which is exactly how a broken
    /// double-AES reply stayed unnoticed until a multi-block mock reply was decrypted.
    #[test]
    fn ciphers_round_trip_long_payloads() {
        let payloads = [
            "<response><ticket>t</ticket></response>",
            "<response><ticket>mockticket0001</ticket><expire>9999999999</expire></response>",
            "<response><userid>x</userid><keep-retry>5</keep-retry>\
             <keep-url><![CDATA[http://127.0.0.1:8700/keep.cgi]]></keep-url>\
             <term-url><![CDATA[http://127.0.0.1:8700/term.cgi]]></term-url></response>",
        ];
        let mut tested = 0;
        for id in algorithm_ids() {
            for want in payloads {
                let enc = encrypt_body(id, want.as_bytes())
                    .unwrap_or_else(|e| panic!("{id} encrypt: {e}"));
                let got = decrypt_body(id, enc.as_bytes())
                    .unwrap_or_else(|e| panic!("{id} decrypt: {e} ({})", algo_family(id)));
                assert_eq!(got, want, "{id} ({}) round trip mismatch", algo_family(id));
            }
            tested += 1;
        }
        assert!(tested >= 20, "only {tested} algorithms exercised");
    }

    /// The CBC flavour has to round-trip for a realistic XML request too, on every
    /// assignment that uses it.
    #[test]
    fn tea_triple_cbc_round_trip() {
        let plain = "<?xml version=\"1.0\"?><request><userid>13800000000</userid></request>";
        let mut n = 0;
        for (id, e) in ALGO_TABLE {
            if e.family != FAM_TEA_CBC {
                continue;
            }
            let ct = tea_triple_cbc_encrypt(e.key, e.iv, plain.as_bytes())
                .unwrap_or_else(|err| panic!("{id}: {err}"));
            assert!(
                ct.len() % 8 == 0 && ct.len() >= plain.len(),
                "{id}: bad ciphertext length {}",
                ct.len()
            );
            let back = tea_triple_cbc_decrypt(e.key, e.iv, &ct)
                .unwrap_or_else(|err| panic!("{id}: {err}"));
            let got = String::from_utf8_lossy(&back);
            assert_eq!(got.trim_end_matches('\u{0}'), plain, "{id}: round trip");
            n += 1;
        }
        assert!(
            n >= 10,
            "expected at least 10 TEA-CBC assignments, found {n}"
        );
    }

    /// The vectors come from the vendor cipher (esc__tea_triple_ecb.c) driven with
    /// the key 00 01 02 .. 2f and an independent implementation. The ECB variant
    /// applies the three key slices forwards; reversing them still round trips, so
    /// only a fixed vector catches it. Reversed order is exactly what made the
    /// portal answer "Error-Code 1 with an empty body" to ticket requests.
    #[test]
    fn tea_triple_ecb_matches_the_reference_vectors() {
        let key: Vec<u8> = (0u8..48).collect();
        let cases: [(&str, &str); 2] = [
            (
                "<ticket-request><user-agent>test</user-agent></ticket-request>",
                "041FC536D1BA3AC13B1DEE06EFBFAD594DB53FBC7E84C3EB6032B1FA65EA9ED3\
                 9021D377F3C6284F64EBE79548773C2571CD2F13F9807BA4C4DDFB4E94E7352B",
            ),
            ("abc", "E6CA9A85F003C06E"),
        ];
        for (plain, want) in cases {
            let got = tea_triple_ecb_encrypt(&key, plain.as_bytes()).expect("encrypt");
            assert_eq!(hex_upper(&got), want, "ECB encrypt of {plain:?}");
            let back = tea_triple_ecb_decrypt(&key, &got).expect("decrypt");
            assert_eq!(
                String::from_utf8_lossy(&back).trim_end_matches('\u{0}'),
                plain,
                "ECB round trip of {plain:?}"
            );
        }
    }

    /// Only the three Windows families are implemented; the table still carries the
    /// Android/iOS/macOS assignments and the exotic families verbatim, and asking for
    /// one of those must be a typed `Unsupported`, not a wrong ciphertext.
    #[test]
    fn unsupported_families_are_refused_by_name() {
        let mut exotic = 0;
        for (id, e) in ALGO_TABLE {
            if family_supported(e.family) {
                assert!(algo_supported(id), "{id} should be supported");
                assert!(!algo_family(id).starts_with("unknown"));
                continue;
            }
            exotic += 1;
            assert!(!algo_supported(id), "{id} must not claim support");
            match encrypt_body(id, b"<x/>") {
                Err(Error::Unsupported(m)) => {
                    assert!(m.contains(id), "{id}: message {m:?} should name the id");
                }
                other => panic!("{id}: expected Unsupported, got {other:?}"),
            }
        }
        assert!(exotic >= 5, "the table lost its unsupported families");
        assert!(!algo_supported("00000000-0000-0000-0000-000000000000"));
        assert_eq!(algo_family("not-an-id"), "unknown");
    }

    /// The portal prints ids in the case it likes; the lookup must not care.
    #[test]
    fn lookup_is_case_insensitive() {
        let id = "03F8A638-5C23-418B-972C-A2BA6927EF77";
        assert!(lookup(id).is_some());
        assert!(lookup(&id.to_lowercase()).is_some());
        assert_eq!(
            algo_family(&id.to_lowercase()),
            "triple modified-TEA CBC/Windows"
        );
    }

    /// A reply whose length does not fit the block size must be a typed crypto
    /// error, never a panic and never silent garbage.
    #[test]
    fn short_ciphertext_is_refused() {
        let id = "03F8A638-5C23-418B-972C-A2BA6927EF77";
        assert!(matches!(decrypt_body(id, b"00"), Err(Error::Crypto(_))));
        assert!(matches!(decrypt_body(id, b"zz"), Err(Error::Crypto(_))));
    }
}

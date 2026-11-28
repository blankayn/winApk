//! `ResStringPool` decoding, shared by AXML and resources.arsc.

use crate::bytes::{u16_at, u32_at, u8_at};
use crate::error::{fmt_err, Result};

pub const RES_STRING_POOL_TYPE: u16 = 0x0001;
const UTF8_FLAG: u32 = 0x100;

/// Decode a string pool chunk starting at `start`. Individual strings that
/// point out of bounds decode as empty instead of failing the whole pool, so
/// one damaged string can't hide the package name.
pub fn read_string_pool(buf: &[u8], start: usize) -> Result<Vec<String>> {
    if u16_at(buf, start)? != RES_STRING_POOL_TYPE {
        return fmt_err("string pool chunk has the wrong type");
    }
    let header_size = u16_at(buf, start + 2)? as usize;
    let chunk_size = u32_at(buf, start + 4)? as usize;
    let count = u32_at(buf, start + 8)? as usize;
    let flags = u32_at(buf, start + 16)?;
    let strings_start = u32_at(buf, start + 20)? as usize;
    let utf8 = flags & UTF8_FLAG != 0;

    // A count larger than the chunk could hold is a lie; cap it.
    let max_count = chunk_size.saturating_sub(header_size) / 4;
    let count = count.min(max_count).min(buf.len() / 4);
    let base = start.saturating_add(strings_start);

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = u32_at(buf, start + header_size + i * 4).unwrap_or(u32::MAX) as usize;
        out.push(decode_one(buf, base.saturating_add(off), utf8).unwrap_or_default());
    }
    Ok(out)
}

fn decode_one(buf: &[u8], mut p: usize, utf8: bool) -> Result<String> {
    if utf8 {
        // UTF-16 length (1-2 bytes, unused), then UTF-8 byte length (1-2 bytes).
        let len = u8_at(buf, p)?;
        p += 1;
        if len & 0x80 != 0 {
            p += 1;
        }
        let mut byte_len = u8_at(buf, p)? as usize;
        p += 1;
        if byte_len & 0x80 != 0 {
            byte_len = ((byte_len & 0x7f) << 8) | u8_at(buf, p)? as usize;
            p += 1;
        }
        let end = p.checked_add(byte_len).filter(|&e| e <= buf.len());
        match end {
            Some(e) => Ok(String::from_utf8_lossy(&buf[p..e]).into_owned()),
            None => fmt_err("utf8 string out of bounds"),
        }
    } else {
        let mut len = u16_at(buf, p)? as usize;
        p += 2;
        if len & 0x8000 != 0 {
            len = ((len & 0x7fff) << 16) | u16_at(buf, p)? as usize;
            p += 2;
        }
        let end = len.checked_mul(2).and_then(|n| p.checked_add(n)).filter(|&e| e <= buf.len());
        let Some(end) = end else { return fmt_err("utf16 string out of bounds") };
        let units: Vec<u16> = buf[p..end].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        Ok(String::from_utf16_lossy(&units))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::string_pool;

    #[test]
    fn utf16_and_utf8_round_trip() {
        let strs = ["manifest", "", "\u{4e2d}\u{6587}\u{540d}", "emoji \u{1f600}"];
        for utf8 in [false, true] {
            let pool = string_pool(&strs, utf8);
            assert_eq!(read_string_pool(&pool, 0).unwrap(), strs, "utf8={utf8}");
        }
    }

    #[test]
    fn lying_count_is_capped() {
        let mut pool = string_pool(&["a"], false);
        pool[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        let s = read_string_pool(&pool, 0).unwrap();
        assert!(s.len() < 100);
    }
}

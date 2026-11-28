//! Bounds-checked little/big-endian readers over byte slices.

use crate::error::{Error, Result};

#[inline]
fn oob(what: &str, off: usize, len: usize, total: usize) -> Error {
    Error::Format(format!("{what}: read of {len} bytes at offset {off} exceeds buffer of {total}"))
}

#[inline]
pub fn slice(b: &[u8], off: usize, len: usize) -> Result<&[u8]> {
    let end = off.checked_add(len).ok_or_else(|| oob("slice", off, len, b.len()))?;
    b.get(off..end).ok_or_else(|| oob("slice", off, len, b.len()))
}

#[inline]
pub fn u8_at(b: &[u8], off: usize) -> Result<u8> {
    b.get(off).copied().ok_or_else(|| oob("u8", off, 1, b.len()))
}

#[inline]
pub fn u16_at(b: &[u8], off: usize) -> Result<u16> {
    let s = slice(b, off, 2)?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
pub fn u32_at(b: &[u8], off: usize) -> Result<u32> {
    let s = slice(b, off, 4)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
pub fn u64_at(b: &[u8], off: usize) -> Result<u64> {
    let s = slice(b, off, 8)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(s);
    Ok(u64::from_le_bytes(a))
}

#[inline]
pub fn u32be_at(b: &[u8], off: usize) -> Result<u32> {
    let s = slice(b, off, 4)?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// Convert a u64 file quantity to usize, failing on 32-bit overflow.
#[inline]
pub fn usize_of(v: u64) -> Result<usize> {
    usize::try_from(v).map_err(|_| Error::Format(format!("value {v} does not fit in memory")))
}

pub fn hex(bytes: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(H[(b >> 4) as usize] as char);
        s.push(H[(b & 15) as usize] as char);
    }
    s
}

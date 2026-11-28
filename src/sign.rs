//! Signing-certificate extraction (new; the JS original never reads signatures).
//!
//! Android refuses an update whose signing certificate differs from the
//! installed app's (`INSTALL_FAILED_UPDATE_INCOMPATIBLE`), and the only
//! way round that is uninstalling, which wipes the app's data. ApkStart's
//! `adb install -r` just fails on this. Reading the certificates up front
//! lets `apkstart diff` report it before anything is installed.
//!
//! Sources, in order of preference:
//! * APK Signature Scheme v3.1 / v3 / v2: the "APK Sig Block 42" that sits
//!   immediately before the ZIP central directory;
//! * JAR (v1) signatures: the PKCS#7 `SignedData` in `META-INF/*.RSA|DSA|EC`.
//!
//! **Fingerprints are extracted, not verified.** Nothing here checks a
//! signature cryptographically; use `apksigner verify` for that. The SHA-256
//! fingerprints match what `apksigner verify --print-certs` reports.

use std::io::{Read, Seek};

use sha2::{Digest, Sha256};

use crate::bytes::{hex, u32_at, u64_at, usize_of};
use crate::error::{fmt_err, Result};
use crate::zip::ZipFile;

const SIG_BLOCK_MAGIC: &[u8; 16] = b"APK Sig Block 42";
const ID_V2: u32 = 0x7109_871a;
const ID_V3: u32 = 0xf053_68c0;
const ID_V31: u32 = 0x1b93_ad61;
const MAX_SIG_BLOCK: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    /// Lower-case hex SHA-256 of the DER certificate.
    pub sha256: String,
    pub subject: String,
    pub issuer: String,
    pub not_before: String,
    pub not_after: String,
    /// Schemes this certificate was found in, e.g. `["v3", "v2", "v1"]`.
    pub schemes: Vec<String>,
}

impl Certificate {
    /// The Android SDK's debug keystore uses `CN=Android Debug`.
    pub fn is_debug(&self) -> bool {
        self.subject.contains("CN=Android Debug")
    }
}

#[derive(Debug, Clone, Default)]
pub struct Signing {
    pub schemes: Vec<String>,
    pub certificates: Vec<Certificate>,
}

impl Signing {
    pub fn is_signed(&self) -> bool {
        !self.certificates.is_empty()
    }

    /// The certificate set Android compares on update: the newest scheme present.
    pub fn primary_fingerprints(&self) -> Vec<&str> {
        let Some(top) = self.schemes.first() else { return Vec::new() };
        self.certificates.iter().filter(|c| c.schemes.contains(top)).map(|c| c.sha256.as_str()).collect()
    }
}

pub fn read_signing<R: Read + Seek>(zip: &ZipFile<R>) -> Signing {
    let mut found: Vec<(&'static str, Vec<u8>)> = Vec::new();
    if let Ok(Some(block)) = find_signing_block(zip) {
        for (id, value) in sig_block_pairs(&block) {
            let scheme = match id {
                ID_V31 => "v3.1",
                ID_V3 => "v3",
                ID_V2 => "v2",
                _ => continue,
            };
            for der in certs_from_scheme_block(value) {
                found.push((scheme, der));
            }
        }
    }
    let v1_files: Vec<String> = zip
        .names()
        .filter(|n| {
            let u = n.to_ascii_uppercase();
            u.starts_with("META-INF/") && !u[9..].contains('/') && (u.ends_with(".RSA") || u.ends_with(".DSA") || u.ends_with(".EC"))
        })
        .map(str::to_string)
        .collect();
    for f in v1_files {
        if let Ok(p7) = zip.read(&f) {
            for der in certs_from_pkcs7(&p7) {
                found.push(("v1", der));
            }
        }
    }

    let order = ["v3.1", "v3", "v2", "v1"];
    let mut s = Signing::default();
    for want in order {
        if found.iter().any(|(sch, _)| *sch == want) {
            s.schemes.push(want.to_string());
        }
    }
    for (scheme, der) in found {
        let fp = hex(&Sha256::digest(&der));
        if let Some(c) = s.certificates.iter_mut().find(|c| c.sha256 == fp) {
            if !c.schemes.iter().any(|x| x == scheme) {
                c.schemes.push(scheme.to_string());
            }
            continue;
        }
        let info = parse_cert(&der).unwrap_or_default();
        s.certificates.push(Certificate {
            sha256: fp,
            subject: info.subject,
            issuer: info.issuer,
            not_before: info.not_before,
            not_after: info.not_after,
            schemes: vec![scheme.to_string()],
        });
    }
    s
}

/// Raw APK Signing Block (including both size fields), if present.
fn find_signing_block<R: Read + Seek>(zip: &ZipFile<R>) -> Result<Option<Vec<u8>>> {
    let cd = zip.cd_offset;
    if cd < 32 {
        return Ok(None);
    }
    let footer = zip.read_at(cd - 24, 24)?;
    if footer.len() < 24 || &footer[8..24] != SIG_BLOCK_MAGIC {
        return Ok(None);
    }
    let size = u64_at(&footer, 0)?;
    if !(24..=MAX_SIG_BLOCK).contains(&size) || size + 8 > cd {
        return fmt_err("APK signing block size out of range");
    }
    let start = cd - (size + 8);
    let block = zip.read_at(start, size + 8)?;
    if block.len() as u64 != size + 8 || u64_at(&block, 0)? != size {
        return fmt_err("APK signing block size mismatch");
    }
    Ok(Some(block))
}

/// Iterate `(id, value)` pairs of the signing block.
fn sig_block_pairs(block: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    let end = block.len().saturating_sub(24);
    let mut p = 8usize;
    while p + 12 <= end {
        let Ok(len) = u64_at(block, p).and_then(usize_of) else { break };
        if len < 4 || p + 8 + len > end {
            break;
        }
        let Ok(id) = u32_at(block, p + 8) else { break };
        out.push((id, &block[p + 12..p + 8 + len]));
        p += 8 + len;
    }
    out
}

/// Split a sequence of u32-length-prefixed items.
fn lp_items(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 4 <= b.len() {
        let Ok(n) = u32_at(b, p) else { break };
        let n = n as usize;
        if p + 4 + n > b.len() {
            break;
        }
        out.push(&b[p + 4..p + 4 + n]);
        p += 4 + n;
    }
    out
}

/// One length-prefixed field at the start of `b`.
fn lp_first(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = u32_at(b, 0).ok()? as usize;
    let rest = b.get(4..)?;
    (n <= rest.len()).then(|| (&rest[..n], &rest[n..]))
}

/// v2/v3 value: signers -> signer -> signed data -> (digests, certificates, ...).
fn certs_from_scheme_block(value: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let Some((signers, _)) = lp_first(value) else { return out };
    for signer in lp_items(signers) {
        let Some((signed_data, _)) = lp_first(signer) else { continue };
        let Some((_digests, rest)) = lp_first(signed_data) else { continue };
        let Some((certs, _)) = lp_first(rest) else { continue };
        for c in lp_items(certs) {
            out.push(c.to_vec());
        }
    }
    out
}

// ---------------------------------------------------------------- DER

#[derive(Clone, Copy)]
struct Tlv<'a> {
    tag: u8,
    content: &'a [u8],
    /// The whole TLV including tag and length bytes.
    raw: &'a [u8],
}

fn read_tlv(b: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    let tag = *b.first()?;
    let l0 = *b.get(1)? as usize;
    let (len, hdr) = if l0 < 0x80 {
        (l0, 2)
    } else {
        let n = l0 & 0x7f;
        if n == 0 || n > 4 {
            return None; // indefinite length (BER) or absurd
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *b.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let end = hdr.checked_add(len)?;
    if end > b.len() {
        return None;
    }
    Some((Tlv { tag, content: &b[hdr..end], raw: &b[..end] }, &b[end..]))
}

fn children(b: &[u8]) -> Vec<Tlv<'_>> {
    let mut out = Vec::new();
    let mut rest = b;
    while !rest.is_empty() {
        let Some((t, r)) = read_tlv(rest) else { break };
        out.push(t);
        rest = r;
    }
    out
}

/// PKCS#7 ContentInfo -> [0] SignedData -> [0] IMPLICIT certificates.
fn certs_from_pkcs7(p7: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let Some((ci, _)) = read_tlv(p7) else { return out };
    let ci = children(ci.content);
    let Some(explicit) = ci.iter().find(|t| t.tag == 0xa0) else { return out };
    let Some((signed_data, _)) = read_tlv(explicit.content) else { return out };
    for t in children(signed_data.content) {
        if t.tag == 0xa0 {
            for cert in children(t.content) {
                if cert.tag == 0x30 {
                    out.push(cert.raw.to_vec());
                }
            }
        }
    }
    out
}

#[derive(Default)]
struct CertInfo {
    subject: String,
    issuer: String,
    not_before: String,
    not_after: String,
}

fn parse_cert(der: &[u8]) -> Option<CertInfo> {
    let (cert, _) = read_tlv(der)?;
    let (tbs, _) = read_tlv(cert.content)?;
    let mut f = children(tbs.content).into_iter();
    let mut first = f.next()?;
    if first.tag == 0xa0 {
        first = f.next()?; // explicit version, then serial
    }
    let _serial = first;
    let _sig_alg = f.next()?;
    let issuer = f.next()?;
    let validity = f.next()?;
    let subject = f.next()?;
    let times = children(validity.content);
    Some(CertInfo {
        subject: format_name(subject.content),
        issuer: format_name(issuer.content),
        not_before: times.first().map(format_time).unwrap_or_default(),
        not_after: times.get(1).map(format_time).unwrap_or_default(),
    })
}

fn format_name(rdn_seq: &[u8]) -> String {
    let mut parts = Vec::new();
    for set in children(rdn_seq) {
        for atv in children(set.content) {
            let kv = children(atv.content);
            let (Some(oid), Some(val)) = (kv.first(), kv.get(1)) else { continue };
            let key = match oid.content {
                [0x55, 0x04, 0x03] => "CN".to_string(),
                [0x55, 0x04, 0x06] => "C".to_string(),
                [0x55, 0x04, 0x07] => "L".to_string(),
                [0x55, 0x04, 0x08] => "ST".to_string(),
                [0x55, 0x04, 0x0a] => "O".to_string(),
                [0x55, 0x04, 0x0b] => "OU".to_string(),
                [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01] => "E".to_string(),
                other => format!("OID.{}", hex(other)),
            };
            let text = match val.tag {
                0x1e => {
                    let u: Vec<u16> = val.content.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                    String::from_utf16_lossy(&u)
                }
                _ => String::from_utf8_lossy(val.content).into_owned(),
            };
            parts.push(format!("{key}={text}"));
        }
    }
    parts.join(", ")
}

/// UTCTime `YYMMDDHHMMSSZ` or GeneralizedTime `YYYYMMDDHHMMSSZ` -> `YYYY-MM-DD HH:MM:SS UTC`.
fn format_time(t: &Tlv<'_>) -> String {
    let s = String::from_utf8_lossy(t.content);
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let full = match (t.tag, digits.len()) {
        (0x17, n) if n >= 12 => {
            let yy: u32 = digits[..2].parse().unwrap_or(0);
            format!("{}{}", if yy >= 50 { 1900 + yy } else { 2000 + yy }, &digits[2..])
        }
        (0x18, n) if n >= 14 => digits,
        _ => return s.into_owned(),
    };
    format!("{}-{}-{} {}:{}:{} UTC", &full[0..4], &full[4..6], &full[6..8], &full[8..10], &full[10..12], &full[12..14])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{fake_cert, pkcs7_with, v2_signing_block, ZipBuilder};

    #[test]
    fn parses_fake_cert_fields() {
        let der = fake_cert("Android Debug", "250101000000Z", "491231235959Z");
        let info = parse_cert(&der).unwrap();
        assert_eq!(info.subject, "CN=Android Debug, O=Android");
        assert_eq!(info.not_before, "2025-01-01 00:00:00 UTC");
        assert_eq!(info.not_after, "2049-12-31 23:59:59 UTC", "UTCTime YY<50 is 20YY (RFC 5280)");
    }

    #[test]
    fn reads_v2_block_and_v1_pkcs7() {
        let cert = fake_cert("Release", "250101000000Z", "491231235959Z");
        let zip = ZipBuilder::new()
            .stored("AndroidManifest.xml", b"x")
            .stored("META-INF/CERT.RSA", &pkcs7_with(&cert))
            .signing_block(v2_signing_block(&[&cert]))
            .build();
        let z = ZipFile::from_bytes(zip).unwrap();
        let s = read_signing(&z);
        assert_eq!(s.schemes, ["v2", "v1"]);
        assert_eq!(s.certificates.len(), 1, "same cert in both schemes is merged");
        let c = &s.certificates[0];
        assert_eq!(c.schemes, ["v2", "v1"]);
        assert_eq!(c.sha256, hex(&Sha256::digest(&cert)));
        assert!(!c.is_debug());
        assert_eq!(s.primary_fingerprints(), [c.sha256.as_str()]);
    }

    #[test]
    fn unsigned_and_garbage() {
        let z = ZipFile::from_bytes(ZipBuilder::new().stored("META-INF/X.RSA", b"\x30\x84garbage").build()).unwrap();
        let s = read_signing(&z);
        assert!(!s.is_signed());
        assert!(certs_from_pkcs7(&[]).is_empty());
        assert!(parse_cert(&[0x30, 0x80]).is_none());
    }
}

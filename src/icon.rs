//! Icons: image sniffing, PNG encoding, ApkStart's placeholder icon, and
//! PNG-in-ICO (ports of `src/core/png.js` and `pngBytesToIco` in `shortcut.js`).
//!
//! The Electron app also builds multi-size DIB ICOs through Chromium's image
//! decoder; a CLI has no decoder, so we use PNG-in-ICO (valid since Windows
//! Vista and lossless) and fall back to the drawn placeholder for WebP/JPEG,
//! which matches the JS app's third fallback tier.

use crate::bytes::u32be_at;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Webp,
    Jpeg,
    Unknown,
}

impl ImageKind {
    pub fn sniff(b: &[u8]) -> Self {
        if b.starts_with(b"\x89PNG\r\n\x1a\n") {
            ImageKind::Png
        } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
            ImageKind::Webp
        } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
            ImageKind::Jpeg
        } else {
            ImageKind::Unknown
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ImageKind::Png => "png",
            ImageKind::Webp => "webp",
            ImageKind::Jpeg => "jpg",
            ImageKind::Unknown => "bin",
        }
    }
}

/// PNG width/height from the IHDR chunk.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if ImageKind::sniff(png) != ImageKind::Png || png.len() < 24 {
        return None;
    }
    Some((u32be_at(png, 16).ok()?, u32be_at(png, 20).ok()?))
}

fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    for (n, slot) in t.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    t
}

pub fn crc32(data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c = t[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// RGBA8 pixels (`w * h * 4` bytes) to a PNG file.
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    assert_eq!(rgba.len(), (width * height * 4) as usize, "rgba buffer size");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit, RGBA, deflate, no filter, no interlace
    let stride = width as usize * 4;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for row in rgba.chunks_exact(stride) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 9));
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn in_round_rect(x: f64, y: f64, w: f64, h: f64, r: f64, px: f64, py: f64) -> bool {
    let cx = px.max(x + r).min(x + w - r);
    let cy = py.max(y + r).min(y + h - r);
    let (dx, dy) = (px - cx, py - cy);
    dx * dx + dy * dy <= r * r
}

#[allow(clippy::too_many_arguments)]
fn in_triangle(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64, cx: f64, cy: f64) -> bool {
    let d1 = (px - bx) * (ay - by) - (ax - bx) * (py - by);
    let d2 = (px - cx) * (by - cy) - (bx - cx) * (py - cy);
    let d3 = (px - ax) * (cy - ay) - (cx - ax) * (py - ay);
    let neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(neg && pos)
}

/// ApkStart's placeholder icon: dark rounded square with an Android-green
/// play triangle, 4x supersampled. Same geometry and colours as `drawAppIcon`.
pub fn draw_app_icon(size: u32) -> Vec<u8> {
    const SS: u32 = 4;
    let s = (size * SS) as f64;
    let n = size as usize;
    let mut acc = vec![0f32; n * n * 4];
    let pad = s * 0.06;
    let (bx, by, bw, bh, br) = (pad, pad, s - pad * 2.0, s - pad * 2.0, s * 0.24);
    let (tw, th) = (s * 0.30, s * 0.34);
    let (tcx, tcy) = (s * 0.5 + s * 0.02, s * 0.5);
    let (ax, ay) = (tcx - tw * 0.38, tcy - th / 2.0);
    let (qx, qy) = (tcx - tw * 0.38, tcy + th / 2.0);
    let (cx, cy) = (tcx + tw * 0.62, tcy);

    for y in 0..size * SS {
        for x in 0..size * SS {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            if !in_round_rect(bx, by, bw, bh, br, px, py) {
                continue;
            }
            let t = (x as f64 / s) * 0.6 + (y as f64 / s) * 0.4;
            let (mut r, mut g, mut b) = ((20.0 + t * 14.0).round(), (26.0 + t * 18.0).round(), (33.0 + t * 24.0).round());
            if in_triangle(px, py, ax, ay, qx, qy, cx, cy) {
                (r, g, b) = (61.0, 220.0, 132.0); // #3ddc84
            }
            let idx = ((y / SS) as usize * n + (x / SS) as usize) * 4;
            acc[idx] += r as f32;
            acc[idx + 1] += g as f32;
            acc[idx + 2] += b as f32;
            acc[idx + 3] += 255.0;
        }
    }
    let k = (SS * SS) as f32;
    let px: Vec<u8> = acc.iter().map(|v| (v / k).round() as u8).collect();
    encode_png(size, size, &px)
}

/// Wrap a PNG (up to 1024x1024) as a single-image ICO.
pub fn png_to_ico(png: &[u8]) -> Option<Vec<u8>> {
    let (w, h) = png_size(png)?;
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    let mut ico = Vec::with_capacity(22 + png.len());
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    ico.extend_from_slice(&1u16.to_le_bytes()); // count
    ico.push(if w >= 256 { 0 } else { w as u8 });
    ico.push(if h >= 256 { 0 } else { h as u8 });
    ico.push(0); // palette
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
    ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes()); // offset
    ico.extend_from_slice(png);
    Some(ico)
}

/// Any APK icon to ICO. Returns `(ico, used_placeholder)`.
pub fn icon_to_ico(raw: Option<&[u8]>) -> (Vec<u8>, bool) {
    if let Some(ico) = raw.and_then(png_to_ico) {
        return (ico, false);
    }
    (png_to_ico(&draw_app_icon(256)).expect("placeholder is a valid 256px PNG"), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }

    #[test]
    fn placeholder_is_valid_png_with_correct_crcs() {
        let png = draw_app_icon(64);
        assert_eq!(png_size(&png), Some((64, 64)));
        // Walk all chunks and recheck their CRCs.
        let mut p = 8;
        let mut kinds = Vec::new();
        while p + 12 <= png.len() {
            let len = u32::from_be_bytes(png[p..p + 4].try_into().unwrap()) as usize;
            let body = &png[p + 4..p + 8 + len];
            let crc = u32::from_be_bytes(png[p + 8 + len..p + 12 + len].try_into().unwrap());
            assert_eq!(crc32(body), crc);
            kinds.push(String::from_utf8_lossy(&body[..4]).into_owned());
            p += 12 + len;
        }
        assert_eq!(kinds, ["IHDR", "IDAT", "IEND"]);
        // Decode IDAT and check a corner pixel is transparent and the centre is green.
        let start = 8 + 25 + 8;
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&png[start..start + idat_len]).unwrap();
        let px = |x: usize, y: usize| &raw[y * (64 * 4 + 1) + 1 + x * 4..][..4];
        assert_eq!(px(0, 0)[3], 0);
        assert_eq!(px(34, 32), [61, 220, 132, 255]);
    }

    #[test]
    fn ico_header() {
        let png = draw_app_icon(256);
        let ico = png_to_ico(&png).unwrap();
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!((ico[6], ico[7]), (0, 0), "256 is stored as 0");
        assert_eq!(u32::from_le_bytes(ico[14..18].try_into().unwrap()) as usize, png.len());
        assert_eq!(&ico[22..], &png[..]);
        assert!(png_to_ico(b"RIFF....WEBP").is_none());
    }

    #[test]
    fn non_png_falls_back_to_placeholder() {
        let (_, placeholder) = icon_to_ico(Some(b"RIFF\0\0\0\0WEBPVP8 "));
        assert!(placeholder);
        let (_, placeholder) = icon_to_ico(Some(&draw_app_icon(48)));
        assert!(!placeholder);
    }

    #[test]
    fn sniffing() {
        assert_eq!(ImageKind::sniff(&draw_app_icon(8)), ImageKind::Png);
        assert_eq!(ImageKind::sniff(b"RIFF\0\0\0\0WEBP"), ImageKind::Webp);
        assert_eq!(ImageKind::sniff(&[0xff, 0xd8, 0xff, 0xe0]), ImageKind::Jpeg);
        assert_eq!(ImageKind::sniff(b"<vector"), ImageKind::Unknown);
    }
}

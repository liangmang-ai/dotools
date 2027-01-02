//! Bounded PNG validation, ICNS chunk selection and RGBA encoding.
use super::{MAX_CACHED_PNG_BYTES, MAX_ICON_DIMENSION};

/// Validates that `bytes` is a complete, bounded PNG image (signature, valid IHDR within
/// `MAX_ICON_DIMENSION`, and an IEND chunk terminator).
pub(super) fn is_valid_bounded_png(bytes: &[u8]) -> bool {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 33 || bytes.len() as u64 > MAX_CACHED_PNG_BYTES || &bytes[..8] != PNG_SIG {
        return false;
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > MAX_ICON_DIMENSION || height > MAX_ICON_DIMENSION {
        return false;
    }
    let mut offset = 8usize;
    while offset + 12 <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let Some(next) = offset.checked_add(12).and_then(|v| v.checked_add(len)) else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        if chunk_type == b"IEND" {
            return len == 0 && next == bytes.len();
        }
        offset = next;
    }
    false
}

/// Extracts the best valid, bounded PNG icon chunk from an Apple `.icns` container in pure Rust
/// without spawning any subprocesses. Rejects oversized (>512px) or truncated PNG chunks.
#[cfg(any(target_os = "macos", test))]
pub(super) fn extract_png_from_icns(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 8 || &data[0..4] != b"icns" {
        return None;
    }
    let declared_len = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let limit = declared_len.min(data.len());
    let mut offset = 8usize;
    let mut best: Option<(u8, &[u8])> = None;

    while offset + 8 <= limit {
        let tag = &data[offset..offset + 4];
        let chunk_len = u32::from_be_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;
        if chunk_len < 8 || offset + chunk_len > limit {
            break;
        }
        let payload = &data[offset + 8..offset + chunk_len];
        if is_valid_bounded_png(payload) {
            let rank = match tag {
                b"ic07" => 1, // 128x128 PNG
                b"ic13" => 2, // 128x128@2x (256x256) PNG
                b"ic08" => 3, // 256x256 PNG
                b"ic12" => 4, // 32x32@2x (64x64) PNG
                b"ic09" => 5, // 512x512 PNG
                b"ic14" => 6, // 256x256@2x (512x512) PNG
                _ => 7,
            };
            if best.is_none_or(|(best_rank, _)| rank < best_rank) {
                best = Some((rank, payload));
            }
        }
        offset += chunk_len;
    }
    best.map(|(_, bytes)| bytes.to_vec())
}

/// Converts top-down 32-bit BGRA pixels (with optional Windows AND mask) into straight RGBA32.
#[cfg(any(target_os = "windows", test))]
pub(super) fn bgra_and_mask_to_rgba(color_bgra: &[u8], and_mask_bgra: Option<&[u8]>) -> Vec<u8> {
    let pixels = color_bgra.as_chunks::<4>().0;
    let has_alpha = pixels.iter().any(|px| px[3] != 0);
    let mut out = Vec::with_capacity(color_bgra.len());
    for (idx, px) in pixels.iter().enumerate() {
        let b = px[0];
        let g = px[1];
        let r = px[2];
        let a = if has_alpha {
            px[3]
        } else if let Some(mask) = and_mask_bgra {
            let off = idx * 4;
            if mask.get(off).copied().unwrap_or(0) != 0 {
                0
            } else {
                255
            }
        } else {
            255
        };
        out.extend_from_slice(&[r, g, b, a]);
    }
    out
}

/// Pure-Rust lossless uncompressed RGBA32 PNG encoder (RFC 2083 + RFC 1950 stored deflate blocks).
#[cfg(any(target_os = "windows", test))]
pub(in crate::launcher) fn encode_rgba32_png(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Option<Vec<u8>> {
    if width == 0
        || height == 0
        || width > MAX_ICON_DIMENSION
        || height > MAX_ICON_DIMENSION
        || rgba.len()
            != (width as usize)
                .checked_mul(height as usize)?
                .checked_mul(4)?
    {
        return None;
    }

    let stride = (width as usize) * 4;
    let mut raw_scanlines = Vec::with_capacity((stride + 1) * (height as usize));
    for row in rgba.chunks_exact(stride) {
        raw_scanlines.push(0u8);
        raw_scanlines.extend_from_slice(row);
    }

    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut pos = 0usize;
    while pos < raw_scanlines.len() {
        let take = (raw_scanlines.len() - pos).min(65_535);
        let is_final = pos + take == raw_scanlines.len();
        zlib.push(u8::from(is_final));
        let len = take as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw_scanlines[pos..pos + take]);
        pos += take;
    }
    zlib.extend_from_slice(&adler32(&raw_scanlines).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8);
    ihdr.push(6);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

#[cfg(any(target_os = "windows", test))]
fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc = 0xffff_ffffu32;
    crc = crc32_update(crc, chunk_type);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

#[cfg(any(target_os = "windows", test))]
fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

#[cfg(any(target_os = "windows", test))]
fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_icns(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (tag, payload) in chunks {
            let len = (8 + payload.len()) as u32;
            body.extend_from_slice(*tag);
            body.extend_from_slice(&len.to_be_bytes());
            body.extend_from_slice(payload);
        }
        let total = (8 + body.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(b"icns");
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn icns_png_extractor_prefers_valid_128px_chunk_and_rejects_corrupt_or_oversized() {
        let valid_64 = encode_rgba32_png(64, 64, &vec![0xffu8; 64 * 64 * 4]).unwrap();
        let valid_128 = encode_rgba32_png(128, 128, &vec![0x80u8; 128 * 128 * 4]).unwrap();
        let fake_sig_only = b"\x89PNG\r\n\x1a\nTRUNCATED";

        let icns = make_icns(&[
            (b"ic07", fake_sig_only),
            (b"ic12", &valid_64),
            (b"ic08", &valid_128),
        ]);
        assert_eq!(extract_png_from_icns(&icns), Some(valid_128));
        assert_eq!(extract_png_from_icns(b"bad"), None);
    }

    #[test]
    fn rgba_png_encoder_preserves_alpha_and_and_mask_transparency() {
        let color_bgra = vec![
            0, 0, 255, 0, // (0,0) red
            99, 99, 99, 0, // (1,0) masked out
            0, 255, 0, 0, // (0,1) green
            255, 0, 0, 0, // (1,1) blue
        ];
        let and_mask = vec![
            0, 0, 0, 0, // opaque
            255, 255, 255, 0, // transparent
            0, 0, 0, 0, // opaque
            0, 0, 0, 0, // opaque
        ];
        let rgba = bgra_and_mask_to_rgba(&color_bgra, Some(&and_mask));
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(rgba[7], 0);
        assert_eq!(&rgba[8..12], &[0, 255, 0, 255]);
        assert_eq!(&rgba[12..16], &[0, 0, 255, 255]);

        let png = encode_rgba32_png(2, 2, &rgba).expect("encode valid png");
        assert!(is_valid_bounded_png(&png));
        let img = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
        let decoded = img
            .to_image_data(gpui::SvgRenderer::new(std::sync::Arc::new(())))
            .unwrap();
        assert_eq!(
            decoded.size(0),
            gpui::size(gpui::DevicePixels(2), gpui::DevicePixels(2))
        );
    }
}

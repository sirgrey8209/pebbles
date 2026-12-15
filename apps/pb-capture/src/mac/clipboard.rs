//! macOS용 `crate::clipboard` (Windows는 `src/clipboard.rs`).
//!
//! 이미지를 PNG와 TIFF로 함께 넣는다 (PNG만 읽는 앱, TIFF만 읽는 앱이 모두 있다).
//! 기록 제외: 클립보드 관리 앱들이 따르는 관례 <http://nspasteboard.org> 의
//! `org.nspasteboard.TransientType`(잠깐 쓰는 값)을 함께 넣는다. 붙여넣기는 그대로 된다.
//! 순번: Windows의 클립보드 순번 대신 `NSPasteboard.changeCount`.

use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF};
use objc2_foundation::{NSData, NSString};

use crate::util::HWND;

/// 클립보드에 넣는다 (클립보드 관리 앱 기록에도 남김)
pub fn copy_bgra(owner: HWND, w: i32, h: i32, px: &[u32]) -> Result<(), String> {
    copy_bgra_ex(owner, w, h, px, true).map(|_| ())
}

/// `history`가 false면 클립보드 관리 앱의 기록에서 빠지게 표시한다. 넣은 뒤의 순번을 돌려준다.
pub fn copy_bgra_ex(_owner: HWND, w: i32, h: i32, px: &[u32], history: bool) -> Result<u32, String> {
    if w <= 0 || h <= 0 || px.len() != (w * h) as usize {
        return Err("잘못된 이미지".into());
    }
    let png = encode_png(w as u32, h as u32, px)?;
    let tiff = encode_tiff(w as u32, h as u32, px);
    unsafe {
        let pb = NSPasteboard::generalPasteboard();
        pb.clearContents();
        let ok_png = pb.setData_forType(Some(&NSData::with_bytes(&png)), NSPasteboardTypePNG);
        let ok_tiff = pb.setData_forType(Some(&NSData::with_bytes(&tiff)), NSPasteboardTypeTIFF);
        if !history {
            let transient = NSString::from_str("org.nspasteboard.TransientType");
            pb.setData_forType(Some(&NSData::new()), &transient);
        }
        if !ok_png && !ok_tiff {
            return Err("클립보드에 넣지 못했어요".into());
        }
    }
    Ok(sequence())
}

/// 클립보드가 바뀔 때마다 늘어나는 순번 (그 사이 다른 앱이 복사했는지 확인용)
pub fn sequence() -> u32 {
    NSPasteboard::generalPasteboard().changeCount() as u32
}

fn encode_png(w: u32, h: u32, px: &[u32]) -> Result<Vec<u8>, String> {
    let mut rgba = Vec::with_capacity(px.len() * 4);
    for p in px {
        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        // 클립보드는 속도가 중요하다 (편집 중 자동 복사)
        enc.set_compression(png::Compression::Fast);
        let mut wr = enc.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(&rgba).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// 압축하지 않은 RGB TIFF (리틀 엔디언, 한 덩어리)
fn encode_tiff(w: u32, h: u32, px: &[u32]) -> Vec<u8> {
    const ENTRIES: u16 = 10;
    let ifd_off = 8u32;
    let ifd_len = 2 + ENTRIES as u32 * 12 + 4;
    let bps_off = ifd_off + ifd_len; // BitsPerSample 8,8,8
    let data_off = bps_off + 6;
    let data_len = w * h * 3;
    let mut b = Vec::with_capacity((data_off + data_len) as usize);
    b.extend_from_slice(b"II");
    b.extend_from_slice(&42u16.to_le_bytes());
    b.extend_from_slice(&ifd_off.to_le_bytes());
    b.extend_from_slice(&ENTRIES.to_le_bytes());
    // (태그, 형식 3=SHORT 4=LONG, 개수, 값)
    let mut entry = |tag: u16, typ: u16, count: u32, val: u32| {
        b.extend_from_slice(&tag.to_le_bytes());
        b.extend_from_slice(&typ.to_le_bytes());
        b.extend_from_slice(&count.to_le_bytes());
        if typ == 3 && count == 1 {
            b.extend_from_slice(&(val as u16).to_le_bytes());
            b.extend_from_slice(&[0, 0]);
        } else {
            b.extend_from_slice(&val.to_le_bytes());
        }
    };
    entry(256, 4, 1, w); // ImageWidth
    entry(257, 4, 1, h); // ImageLength
    entry(258, 3, 3, bps_off); // BitsPerSample
    entry(259, 3, 1, 1); // Compression: 없음
    entry(262, 3, 1, 2); // Photometric: RGB
    entry(273, 4, 1, data_off); // StripOffsets
    entry(277, 3, 1, 3); // SamplesPerPixel
    entry(278, 4, 1, h); // RowsPerStrip
    entry(279, 4, 1, data_len); // StripByteCounts
    entry(284, 3, 1, 1); // PlanarConfig: 섞어서
    b.extend_from_slice(&0u32.to_le_bytes());
    for _ in 0..3 {
        b.extend_from_slice(&8u16.to_le_bytes());
    }
    for p in px {
        b.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
    }
    b
}

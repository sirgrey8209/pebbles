//! 이미지를 클립보드에 넣는다 (CF_DIB, 24bpp).

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::CF_DIB;

use crate::screen::Dib;
use crate::util::*;

/// Dib의 `r` 영역을 복사한다.
pub fn copy_rect(owner: HWND, src: &Dib, r: &RECT) -> Result<(), String> {
    if rect_empty(r) {
        return Err("빈 영역".into());
    }
    let px = src.pixels();
    copy_rows(owner, rect_w(r), rect_h(r), |y| {
        let sy = r.top + y;
        &px[(sy * src.w + r.left) as usize..(sy * src.w + r.right) as usize]
    })
}

/// 연속된 BGRA 픽셀 버퍼(w*h)를 복사한다.
pub fn copy_bgra(owner: HWND, w: i32, h: i32, px: &[u32]) -> Result<(), String> {
    if w <= 0 || h <= 0 || px.len() != (w * h) as usize {
        return Err("잘못된 이미지".into());
    }
    copy_rows(owner, w, h, |y| &px[(y * w) as usize..((y + 1) * w) as usize])
}

/// `row(y)`는 위에서부터 y번째 행의 BGRA 픽셀(w개)을 돌려준다.
fn copy_rows<'a>(owner: HWND, w: i32, h: i32, row: impl Fn(i32) -> &'a [u32]) -> Result<(), String> {
    let stride = ((w * 3 + 3) & !3) as usize;
    let header = std::mem::size_of::<BITMAPINFOHEADER>();
    let total = header + stride * h as usize;

    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total).map_err(|e| format!("GlobalAlloc: {e}"))?;
        let base = GlobalLock(hmem) as *mut u8;
        if base.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err("GlobalLock 실패".into());
        }
        let bih = BITMAPINFOHEADER {
            biSize: header as u32,
            biWidth: w,
            biHeight: h, // bottom-up
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            biSizeImage: (stride * h as usize) as u32,
            ..Default::default()
        };
        std::ptr::write_unaligned(base as *mut BITMAPINFOHEADER, bih);
        let data = std::slice::from_raw_parts_mut(base.add(header), stride * h as usize);
        for out_row in 0..h {
            let src_row = row(h - 1 - out_row);
            let dst_row = &mut data[out_row as usize * stride..out_row as usize * stride + w as usize * 3];
            for (d, s) in dst_row.chunks_exact_mut(3).zip(src_row) {
                d[0] = (*s & 0xFF) as u8;
                d[1] = ((*s >> 8) & 0xFF) as u8;
                d[2] = ((*s >> 16) & 0xFF) as u8;
            }
        }
        let _ = GlobalUnlock(hmem);

        // 다른 앱이 클립보드를 잡고 있을 수 있으니 잠깐 재시도
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(Some(owner)).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            let _ = GlobalFree(Some(hmem));
            return Err("클립보드를 열 수 없음".into());
        }
        let _ = EmptyClipboard();
        let res = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hmem.0)));
        let _ = CloseClipboard();
        if let Err(e) = res {
            let _ = GlobalFree(Some(hmem));
            return Err(format!("SetClipboardData: {e}"));
        }
    }
    Ok(())
}

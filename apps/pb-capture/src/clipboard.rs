//! 이미지를 클립보드에 넣는다 (CF_DIB, 24bpp). 필요하면 클립보드 기록에서 빠지게 표시한다.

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
    copy_rows(owner, rect_w(r), rect_h(r), true, |y| {
        let sy = r.top + y;
        &px[(sy * src.w + r.left) as usize..(sy * src.w + r.right) as usize]
    })
}

/// 연속된 BGRA 픽셀 버퍼(w*h)를 복사한다.
pub fn copy_bgra(owner: HWND, w: i32, h: i32, px: &[u32]) -> Result<(), String> {
    copy_bgra_ex(owner, w, h, px, true).map(|_| ())
}

/// `history`가 false면 Win+V 기록·클라우드 동기화·클립보드 관리 프로그램에서 빠지게 표시한다 (붙여넣기는 그대로 됨).
/// 편집 중 자동 복사처럼 중간 단계를 계속 넣을 때 쓴다. 넣은 뒤의 클립보드 순번을 돌려준다.
pub fn copy_bgra_ex(owner: HWND, w: i32, h: i32, px: &[u32], history: bool) -> Result<u32, String> {
    if w <= 0 || h <= 0 || px.len() != (w * h) as usize {
        return Err("잘못된 이미지".into());
    }
    copy_rows(owner, w, h, history, |y| &px[(y * w) as usize..((y + 1) * w) as usize])?;
    Ok(sequence())
}

/// 클립보드가 바뀔 때마다 늘어나는 순번 (그 사이 다른 앱이 복사했는지 확인용)
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// 기록 제외 표시. 클립보드를 연 상태에서 부른다.
/// <https://learn.microsoft.com/windows/win32/dataxchg/clipboard-formats#cloud-clipboard-and-clipboard-history-formats>
unsafe fn mark_no_history() {
    use windows::core::w;
    unsafe {
        for (name, value) in [
            (w!("ExcludeClipboardContentFromMonitorProcessing"), 0u32),
            (w!("CanIncludeInClipboardHistory"), 0u32),
            (w!("CanUploadToCloudClipboard"), 0u32),
        ] {
            let fmt = RegisterClipboardFormatW(name);
            if fmt == 0 {
                continue;
            }
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, 4) else { continue };
            let p = GlobalLock(hmem) as *mut u32;
            if p.is_null() {
                let _ = GlobalFree(Some(hmem));
                continue;
            }
            std::ptr::write_unaligned(p, value);
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(fmt, Some(HANDLE(hmem.0))).is_err() {
                let _ = GlobalFree(Some(hmem));
            }
        }
    }
}

/// `row(y)`는 위에서부터 y번째 행의 BGRA 픽셀(w개)을 돌려준다.
fn copy_rows<'a>(owner: HWND, w: i32, h: i32, history: bool, row: impl Fn(i32) -> &'a [u32]) -> Result<(), String> {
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
        if res.is_ok() && !history {
            mark_no_history();
        }
        let _ = CloseClipboard();
        if let Err(e) = res {
            let _ = GlobalFree(Some(hmem));
            return Err(format!("SetClipboardData: {e}"));
        }
    }
    Ok(())
}

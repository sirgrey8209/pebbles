//! 화면 정지 캡처 (GDI BitBlt → 32bpp DIB)

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// 메모리 DC에 선택된 top-down 32bpp DIB section.
pub struct Dib {
    pub hdc: HDC,
    hbmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Dib {
    pub fn new(w: i32, h: i32) -> Option<Dib> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return None;
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let hbmp = match CreateDIBSection(Some(hdc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if !bits.is_null() => b,
                _ => {
                    let _ = DeleteDC(hdc);
                    return None;
                }
            };
            let old = SelectObject(hdc, hbmp.into());
            Some(Dib {
                hdc,
                hbmp,
                old,
                bits: bits as *mut u32,
                w,
                h,
            })
        }
    }

    pub fn pixels(&self) -> &[u32] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h) as usize) }
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    pub fn pixel(&self, x: i32, y: i32) -> u32 {
        self.pixels()[(y * self.w + x) as usize]
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old);
            let _ = DeleteObject(self.hbmp.into());
            let _ = DeleteDC(self.hdc);
        }
    }
}

/// 가상 데스크톱(모든 모니터) 전체의 정지 화면.
pub struct Frame {
    /// 가상 데스크톱 원점 (화면 좌표)
    pub origin_x: i32,
    pub origin_y: i32,
    pub bright: Dib,
    pub dim: Dib,
}

impl Frame {
    pub fn bounds(&self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.bright.w,
            bottom: self.bright.h,
        }
    }
}

pub fn virtual_screen() -> RECT {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }
}

/// grab 단계별 소요 시간 (ms)
#[derive(Clone, Copy, Debug, Default)]
pub struct GrabTimes {
    pub alloc: f64,
    pub blit: f64,
    pub dim: f64,
}

/// 현재 화면을 정지 캡처한다. 오버레이에 쓸 어두운 사본도 함께 만든다.
pub fn grab() -> Option<(Frame, GrabTimes)> {
    let mut times = GrabTimes::default();
    let t = std::time::Instant::now();
    let vs = virtual_screen();
    let w = vs.right - vs.left;
    let h = vs.bottom - vs.top;
    let bright = Dib::new(w, h)?;
    let mut dim = Dib::new(w, h)?;
    times.alloc = t.elapsed().as_secs_f64() * 1000.0;
    let t = std::time::Instant::now();
    unsafe {
        let screen = GetDC(None);
        let ok = BitBlt(
            bright.hdc,
            0,
            0,
            w,
            h,
            Some(screen),
            vs.left,
            vs.top,
            SRCCOPY | CAPTUREBLT,
        );
        ReleaseDC(None, screen);
        if ok.is_err() {
            return None;
        }
    }
    times.blit = t.elapsed().as_secs_f64() * 1000.0;
    let t = std::time::Instant::now();
    // 50% 어둡게: 채널마다 >>1
    for (d, s) in dim.pixels_mut().iter_mut().zip(bright.pixels()) {
        *d = (*s >> 1) & 0x007F_7F7F;
    }
    times.dim = t.elapsed().as_secs_f64() * 1000.0;
    Some((
        Frame {
            origin_x: vs.left,
            origin_y: vs.top,
            bright,
            dim,
        },
        times,
    ))
}

//! CoreGraphics C 함수 직접 선언 (필요한 것만). 좌표는 전역 화면 좌표(포인트, 주 화면 왼쪽 위가 원점, y는 아래로).

use std::ffi::c_void;

pub type CGContextRef = *mut c_void;
pub type CGImageRef = *mut c_void;
pub type CGColorSpaceRef = *mut c_void;
pub type CGDisplayModeRef = *mut c_void;
pub type CFTypeRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Rect { origin: Point { x, y }, size: Size { w, h } }
    }
    pub fn right(&self) -> f64 {
        self.origin.x + self.size.w
    }
    pub fn bottom(&self) -> f64 {
        self.origin.y + self.size.h
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.origin.x && x < self.right() && y >= self.origin.y && y < self.bottom()
    }
}

pub const ALPHA_PREMUL_FIRST: u32 = 2;
pub const BYTE_ORDER_32_LITTLE: u32 = 2 << 12;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
    pub fn CGColorSpaceRelease(cs: CGColorSpaceRef);
    pub fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    pub fn CGContextRelease(c: CGContextRef);
    pub fn CGContextDrawImage(c: CGContextRef, rect: Rect, image: CGImageRef);
    pub fn CGContextScaleCTM(c: CGContextRef, sx: f64, sy: f64);
    pub fn CGImageGetWidth(image: CGImageRef) -> usize;
    pub fn CGImageGetHeight(image: CGImageRef) -> usize;
    pub fn CGImageRelease(image: CGImageRef);
    pub fn CGBitmapContextCreateImage(c: CGContextRef) -> CGImageRef;
    pub fn CGDisplayBounds(display: u32) -> Rect;
    pub fn CGMainDisplayID() -> u32;
    pub fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    pub fn CGDisplayCopyDisplayMode(display: u32) -> CGDisplayModeRef;
    pub fn CGDisplayModeGetPixelWidth(mode: CGDisplayModeRef) -> usize;
    pub fn CGDisplayModeGetPixelHeight(mode: CGDisplayModeRef) -> usize;
    pub fn CGDisplayModeRelease(mode: CGDisplayModeRef);
    pub fn CGPreflightScreenCaptureAccess() -> bool;
    pub fn CGRequestScreenCaptureAccess() -> bool;
    pub fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
    pub fn CGEventCreate(source: *const c_void) -> CFTypeRef;
    pub fn CGEventGetLocation(event: CFTypeRef) -> Point;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFRelease(cf: CFTypeRef);
}

/// 지금 마우스 위치 (전역 포인트)
pub fn cursor() -> Point {
    unsafe {
        let ev = CGEventCreate(std::ptr::null());
        if ev.is_null() {
            return Point::default();
        }
        let p = CGEventGetLocation(ev);
        CFRelease(ev);
        p
    }
}

/// 켜져 있는 화면 목록 (주 화면이 먼저)
pub fn displays() -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    unsafe {
        if CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n) != 0 {
            return vec![CGMainDisplayID()];
        }
    }
    let main = unsafe { CGMainDisplayID() };
    let mut v: Vec<u32> = ids[..n as usize].to_vec();
    v.sort_by_key(|&d| d != main);
    v
}

/// 화면의 실제 픽셀 크기 (Retina면 포인트의 2배)
pub fn display_pixels(display: u32) -> (usize, usize) {
    unsafe {
        let mode = CGDisplayCopyDisplayMode(display);
        if mode.is_null() {
            let b = CGDisplayBounds(display);
            return (b.size.w as usize, b.size.h as usize);
        }
        let r = (CGDisplayModeGetPixelWidth(mode), CGDisplayModeGetPixelHeight(mode));
        CGDisplayModeRelease(mode);
        r
    }
}

/// CGImage → BGRA 픽셀 (u32 = 0xAARRGGBB, Windows와 같은 배열)
pub fn image_to_bgra(image: CGImageRef) -> (u32, u32, Vec<u32>) {
    unsafe {
        let (w, h) = (CGImageGetWidth(image), CGImageGetHeight(image));
        let mut px = vec![0u32; w * h];
        let cs = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(px.as_mut_ptr() as *mut c_void, w, h, 8, w * 4, cs, ALPHA_PREMUL_FIRST | BYTE_ORDER_32_LITTLE);
        if !ctx.is_null() {
            CGContextDrawImage(ctx, Rect::new(0.0, 0.0, w as f64, h as f64), image);
            CGContextRelease(ctx);
        }
        CGColorSpaceRelease(cs);
        (w as u32, h as u32, px)
    }
}

/// BGRA 픽셀 → CGImage (오버레이에 그릴 때). 돌려받은 것은 `CGImageRelease`로 놓는다.
pub fn bgra_to_image(w: u32, h: u32, px: &[u32]) -> CGImageRef {
    unsafe {
        let cs = CGColorSpaceCreateDeviceRGB();
        let ctx = CGBitmapContextCreate(
            px.as_ptr() as *mut c_void,
            w as usize,
            h as usize,
            8,
            w as usize * 4,
            cs,
            ALPHA_PREMUL_FIRST | BYTE_ORDER_32_LITTLE,
        );
        let img = if ctx.is_null() { std::ptr::null_mut() } else { CGBitmapContextCreateImage(ctx) };
        if !ctx.is_null() {
            CGContextRelease(ctx);
        }
        CGColorSpaceRelease(cs);
        img
    }
}

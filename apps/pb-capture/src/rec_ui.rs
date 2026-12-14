//! 녹화용 UI
//!
//! 1. 영역 선택 오버레이 (라이브): 화면이 계속 움직이도록 반투명 레이어드 창으로 덮는다.
//!    드래그 = 영역, 클릭 = 창/Unity Game 뷰/모니터, Esc·우클릭 = 취소. 놓는 즉시 녹화 시작.
//! 2. 녹화 표시: 영역 테두리 + 경과 시간. 화면 캡처에서 제외(WDA_EXCLUDEFROMCAPTURE)되어 녹화본에 안 찍힌다.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::screen::{Dib, Frame};
use crate::targets::{self, Targets};
use crate::util::*;

const DRAG_THRESHOLD: i32 = 4;
const DIM: u32 = 0x7000_0000; // 프리멀티플라이드 검정 44%
const HOLE: u32 = 0x0100_0000; // 거의 투명하지만 마우스는 받는다 (alpha 0이면 클릭이 통과함)
const BORDER_SEL: u32 = 0xFF0A_84FF;
const BORDER_REC: u32 = 0xFFFF_3B30;
const LABEL_BG: u32 = 0xFF20_2020;
const LABEL_H: i32 = 24;
const TIMER_TICK: usize = 7;

struct Select {
    targets: Targets,
    origin: (i32, i32),
    dib: Dib,
    drag_start: Option<(i32, i32)>,
    dragging: bool,
    active: Option<(RECT, &'static str)>,
}

struct Indicator {
    region: RECT, // 화면 좌표
    win: RECT,    // 표시 창 (화면 좌표)
    dib: Dib,
    started: Instant,
}

thread_local! {
    static SEL_HWND: Cell<HWND> = Cell::new(HWND::default());
    static IND_HWND: Cell<HWND> = Cell::new(HWND::default());
    static FONT: Cell<HFONT> = Cell::new(HFONT::default());
    static SEL: RefCell<Option<Select>> = const { RefCell::new(None) };
    static IND: RefCell<Option<Indicator>> = const { RefCell::new(None) };
}

pub fn init(hinst: HINSTANCE) {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(select_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: w!("PbCaptureRecSelect"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let sel = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("PbCaptureRecSelect"),
            w!("pb-capture rec select"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("rec select window");
        let _ = SetWindowDisplayAffinity(sel, WDA_EXCLUDEFROMCAPTURE);
        SEL_HWND.with(|c| c.set(sel));

        let class = WNDCLASSW {
            lpfnWndProc: Some(indicator_proc),
            hInstance: hinst,
            lpszClassName: w!("PbCaptureRecIndicator"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let ind = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            w!("PbCaptureRecIndicator"),
            w!("pb-capture rec"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("rec indicator window");
        let _ = SetWindowDisplayAffinity(ind, WDA_EXCLUDEFROMCAPTURE);
        IND_HWND.with(|c| c.set(ind));

        let font = CreateFontW(
            -15,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Malgun Gothic"),
        );
        FONT.with(|f| f.set(font));
    }
}

pub fn is_selecting() -> bool {
    SEL.with(|s| s.borrow().is_some())
}

// ---------- 공통 그리기 ----------

fn fill(dib: &mut Dib, r: &RECT, color: u32) {
    let b = RECT {
        left: 0,
        top: 0,
        right: dib.w,
        bottom: dib.h,
    };
    let r = rect_intersect(r, &b);
    if rect_empty(&r) {
        return;
    }
    let w = dib.w;
    let px = dib.pixels_mut();
    for y in r.top..r.bottom {
        px[(y * w + r.left) as usize..(y * w + r.right) as usize].fill(color);
    }
}

fn frame_rect(dib: &mut Dib, r: &RECT, thick: i32, color: u32) {
    fill(dib, &RECT { bottom: r.top + thick, ..*r }, color);
    fill(dib, &RECT { top: r.bottom - thick, ..*r }, color);
    fill(dib, &RECT { right: r.left + thick, ..*r }, color);
    fill(dib, &RECT { left: r.right - thick, ..*r }, color);
}

/// 불투명 라벨 (GDI 글자는 알파를 0으로 만드므로 그린 뒤 알파를 다시 채운다)
fn label(dib: &mut Dib, x: i32, y: i32, wdt: i32, text: &str) {
    let r = RECT {
        left: x,
        top: y,
        right: x + wdt,
        bottom: y + LABEL_H,
    };
    fill(dib, &r, LABEL_BG);
    unsafe {
        let old = SelectObject(dib.hdc, FONT.with(|f| f.get()).into());
        SetBkMode(dib.hdc, TRANSPARENT);
        SetTextColor(dib.hdc, COLORREF(0x00FF_FFFF));
        let t: Vec<u16> = text.encode_utf16().collect();
        let _ = TextOutW(dib.hdc, x + 8, y + 3, &t);
        SelectObject(dib.hdc, old);
        let _ = GdiFlush();
    }
    let b = rect_intersect(
        &r,
        &RECT {
            left: 0,
            top: 0,
            right: dib.w,
            bottom: dib.h,
        },
    );
    let w = dib.w;
    let px = dib.pixels_mut();
    for yy in b.top..b.bottom {
        for p in &mut px[(yy * w + b.left) as usize..(yy * w + b.right) as usize] {
            *p |= 0xFF00_0000;
        }
    }
}

fn push_layered(hwnd: HWND, dib: &Dib, x: i32, y: i32) {
    unsafe {
        let screen = GetDC(None);
        let pos = POINT { x, y };
        let size = SIZE { cx: dib.w, cy: dib.h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            Some(screen),
            Some(&pos),
            Some(&size),
            Some(dib.hdc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(None, screen);
    }
}

// ---------- 영역 선택 ----------

/// `frame`은 창 인식(Unity 레터박스 판정)에만 쓰고 바로 버려도 된다.
pub fn begin_select(frame: &Frame) {
    if is_selecting() {
        return;
    }
    let hwnd = SEL_HWND.with(|c| c.get());
    let targets = targets::snapshot(hwnd, frame);
    let (w, h) = (frame.bright.w, frame.bright.h);
    let Some(dib) = Dib::new(w, h) else { return };
    let origin = (frame.origin_x, frame.origin_y);
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let active = targets
        .hit(cursor.x - origin.0, cursor.y - origin.1)
        .map(|h| (h.rect, h.kind.label()));
    SEL.with(|s| {
        *s.borrow_mut() = Some(Select {
            targets,
            origin,
            dib,
            drag_start: None,
            dragging: false,
            active,
        })
    });
    redraw_select();
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), origin.0, origin.1, w, h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    crate::metrics::log("rec select shown");
}

fn redraw_select() {
    let hwnd = SEL_HWND.with(|c| c.get());
    SEL.with(|c| {
        let Ok(mut b) = c.try_borrow_mut() else { return };
        let Some(s) = b.as_mut() else { return };
        s.dib.pixels_mut().fill(DIM);
        if let Some((r, kind)) = s.active {
            fill(&mut s.dib, &r, HOLE);
            frame_rect(&mut s.dib, &rect_inflate(&r, 2), 2, BORDER_SEL);
            let ly = if r.top - LABEL_H - 4 >= 0 { r.top - LABEL_H - 4 } else { r.top + 4 };
            label(
                &mut s.dib,
                r.left,
                ly,
                330,
                &format!("녹화 · {kind}  {} × {}", rect_w(&r), rect_h(&r)),
            );
        } else {
            label(&mut s.dib, 16, 16, 420, "녹화할 영역을 드래그하거나 창을 클릭하세요 (Esc 취소)");
        }
        push_layered(hwnd, &s.dib, s.origin.0, s.origin.1);
    });
}

fn finish_select(rect: Option<RECT>) {
    let Some(s) = SEL.with(|c| c.borrow_mut().take()) else { return };
    let hwnd = SEL_HWND.with(|c| c.get());
    unsafe {
        let _ = ReleaseCapture();
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    let origin = s.origin;
    drop(s);
    match rect {
        Some(r) if !rect_empty(&r) => {
            crate::flow::start_recording(rect_offset(&r, origin.0, origin.1));
        }
        _ => {
            crate::metrics::log("rec select cancelled");
            crate::flow::cancel_record_select();
        }
    }
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn select_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                let changed = SEL.with(|c| {
                    let Ok(mut b) = c.try_borrow_mut() else { return false };
                    let Some(s) = b.as_mut() else { return false };
                    let active = match s.drag_start {
                        Some((x0, y0)) => {
                            if !s.dragging && ((x - x0).abs() >= DRAG_THRESHOLD || (y - y0).abs() >= DRAG_THRESHOLD) {
                                s.dragging = true;
                            }
                            if s.dragging {
                                let b = RECT { left: 0, top: 0, right: s.dib.w, bottom: s.dib.h };
                                Some((rect_intersect(&rect_from_points(x0, y0, x, y), &b), "영역"))
                            } else {
                                s.active
                            }
                        }
                        None => s.targets.hit(x, y).map(|h| (h.rect, h.kind.label())),
                    };
                    let same = match (&s.active, &active) {
                        (Some((a, la)), Some((b, lb))) => a == b && la == lb,
                        (None, None) => true,
                        _ => false,
                    };
                    s.active = active;
                    !same
                });
                if changed {
                    redraw_select();
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp);
                SEL.with(|c| {
                    if let Ok(mut b) = c.try_borrow_mut() {
                        if let Some(s) = b.as_mut() {
                            s.drag_start = Some((x, y));
                            s.dragging = false;
                        }
                    }
                });
                SetCapture(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let rect = SEL.with(|c| c.try_borrow().ok().and_then(|b| b.as_ref().and_then(|s| s.active.map(|(r, _)| r))));
                finish_select(rect);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                finish_select(None);
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                finish_select(None);
                LRESULT(0)
            }
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                finish_select(None);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

// ---------- 녹화 표시 ----------

pub fn show_indicator(region: RECT) {
    let hwnd = IND_HWND.with(|c| c.get());
    let pad = 4;
    let above = region.top - LABEL_H - pad - 2 >= crate::screen::virtual_screen().top;
    let win = RECT {
        left: region.left - pad,
        top: if above { region.top - pad - LABEL_H - 2 } else { region.top - pad },
        right: (region.right + pad).max(region.left - pad + 300),
        bottom: region.bottom + pad,
    };
    let Some(dib) = Dib::new(rect_w(&win), rect_h(&win)) else { return };
    IND.with(|c| {
        *c.borrow_mut() = Some(Indicator {
            region,
            win,
            dib,
            started: Instant::now(),
        })
    });
    redraw_indicator();
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            win.left,
            win.top,
            rect_w(&win),
            rect_h(&win),
            SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        SetTimer(Some(hwnd), TIMER_TICK, 500, None);
    }
}

pub fn hide_indicator() {
    let hwnd = IND_HWND.with(|c| c.get());
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_TICK);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    IND.with(|c| c.borrow_mut().take());
}

fn redraw_indicator() {
    let hwnd = IND_HWND.with(|c| c.get());
    IND.with(|c| {
        let Ok(mut b) = c.try_borrow_mut() else { return };
        let Some(s) = b.as_mut() else { return };
        s.dib.pixels_mut().fill(0);
        let r = rect_offset(&s.region, -s.win.left, -s.win.top);
        frame_rect(&mut s.dib, &rect_inflate(&r, 3), 3, BORDER_REC);
        let secs = s.started.elapsed().as_secs();
        let text = format!("● REC {:02}:{:02}   단축키를 짧게 눌러 정지", secs / 60, secs % 60);
        let ly = if r.top - 3 - LABEL_H >= 0 { r.top - 3 - LABEL_H } else { r.top + 4 };
        label(&mut s.dib, (r.left - 3).max(0), ly, 300, &text);
        push_layered(hwnd, &s.dib, s.win.left, s.win.top);
    });
}

unsafe extern "system" fn indicator_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TIMER if wp.0 == TIMER_TICK => {
                crate::flow::poll_recording();
                redraw_indicator();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

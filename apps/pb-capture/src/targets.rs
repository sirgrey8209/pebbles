//! 클릭 한 번으로 잡을 수 있는 영역 후보 (창 / Unity Game 뷰 / 모니터)
//!
//! 오버레이를 띄우기 직전에 창 목록을 z-order 순으로 스냅샷해 둔다.
//! 좌표는 모두 Frame 기준(가상 데스크톱 원점 = 0,0)이다.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

use crate::screen::Frame;
use crate::util::*;

/// Unity Game 뷰 창에서 실제 게임 화면 위에 있는 UI 높이(96 DPI 기준).
/// 도킹 탭(약 20px) + Game 뷰 툴바(약 21px). 대략값이며 정밀 보정은 하지 않는다.
const UNITY_TOP_UI_PX: f64 = 41.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Window,
    UnityGame,
    Monitor,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Window => "창",
            Kind::UnityGame => "Unity Game",
            Kind::Monitor => "모니터",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Sub {
    pub hit: RECT,
    pub capture: RECT,
}

#[derive(Clone, Debug)]
pub struct Target {
    pub title: String,
    pub class: String,
    /// 창 외곽(그림자 제외)
    pub frame_rect: RECT,
    /// 창 클릭 시 잡을 영역(클라이언트 영역)
    pub capture: RECT,
    /// 창 안의 특수 영역 (Unity Game 뷰)
    pub subs: Vec<Sub>,
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub rect: RECT,
    pub kind: Kind,
}

pub struct Targets {
    pub windows: Vec<Target>,
    pub monitors: Vec<RECT>,
}

impl Targets {
    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        for t in &self.windows {
            if !rect_contains(&t.frame_rect, x, y) {
                continue;
            }
            for s in &t.subs {
                if rect_contains(&s.hit, x, y) && !rect_empty(&s.capture) {
                    return Some(Hit {
                        rect: s.capture,
                        kind: Kind::UnityGame,
                    });
                }
            }
            if !rect_empty(&t.capture) {
                return Some(Hit {
                    rect: t.capture,
                    kind: Kind::Window,
                });
            }
            return None;
        }
        self.monitors
            .iter()
            .find(|m| rect_contains(m, x, y))
            .map(|m| Hit {
                rect: *m,
                kind: Kind::Monitor,
            })
    }
}

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn frame_bounds(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(hwnd, &mut r);
        }
    }
    r
}

fn client_screen_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
        let mut pt = POINT { x: 0, y: 0 };
        let _ = ClientToScreen(hwnd, &mut pt);
        rect_offset(&r, pt.x, pt.y)
    }
}

struct EnumCtx {
    exclude: HWND,
    out: Vec<(HWND, String, String)>,
}

unsafe extern "system" fn enum_top(hwnd: HWND, lp: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lp.0 as *mut EnumCtx) };
    unsafe {
        if hwnd == ctx.exclude || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true.into();
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        // 클릭이 통과하는 투명 오버레이, 활성화되지 않는 떠 있는 창(GPU 오버레이·툴팁·알림)은 제외
        if ex & (WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) != 0 {
            return true.into();
        }
        if is_cloaked(hwnd) {
            return true.into();
        }
    }
    let class = class_name(hwnd);
    if class == "Progman" || class == "WorkerW" {
        return true.into();
    }
    ctx.out.push((hwnd, window_text(hwnd), class));
    true.into()
}

unsafe extern "system" fn enum_child(hwnd: HWND, lp: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
    unsafe {
        if IsWindowVisible(hwnd).as_bool()
            && class_name(hwnd) == "UnityGUIViewWndClass"
            && window_text(hwnd) == "UnityEditor.GameView"
        {
            out.push(hwnd);
        }
    }
    true.into()
}

unsafe extern "system" fn enum_monitor(_m: HMONITOR, _dc: HDC, r: *mut RECT, lp: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lp.0 as *mut Vec<RECT>) };
    out.push(unsafe { *r });
    true.into()
}

/// 단색 레터박스로 보이는 가장자리를 잘라낸다.
/// Unity는 게임 화면을 가운데 정렬하므로 레터박스는 양쪽이 거의 대칭이다.
/// 축마다 대칭이 아니거나 너무 많이 잘리면(= 게임 화면 자체가 단색) 그 축은 되돌린다.
fn trim_letterbox(r: &mut RECT, frame: &Frame) {
    let orig = *r;
    trim_letterbox_raw(r, frame);
    let sym = |a: i32, b: i32| (a - b).abs() <= 2;
    let v_ok = sym(r.top - orig.top, orig.bottom - r.bottom) && rect_h(r) * 2 >= rect_h(&orig);
    let h_ok = sym(r.left - orig.left, orig.right - r.right) && rect_w(r) * 2 >= rect_w(&orig);
    if !v_ok {
        r.top = orig.top;
        r.bottom = orig.bottom;
    }
    if !h_ok {
        r.left = orig.left;
        r.right = orig.right;
    }
}

fn trim_letterbox_raw(r: &mut RECT, frame: &Frame) {
    let px = &frame.bright;
    let close = |a: u32, b: u32| {
        let d = |s: u32| ((a >> s) & 0xFF).abs_diff((b >> s) & 0xFF);
        d(0) <= 4 && d(8) <= 4 && d(16) <= 4
    };
    let row_uniform = |y: i32, l: i32, rr: i32, c: u32| (l..rr).all(|x| close(px.pixel(x, y), c));
    let col_uniform = |x: i32, t: i32, b: i32, c: u32| (t..b).all(|y| close(px.pixel(x, y), c));

    let max_trim_v = (rect_h(r) as f64 * 0.45) as i32;
    let max_trim_h = (rect_w(r) as f64 * 0.45) as i32;
    if rect_empty(r) {
        return;
    }
    let edge = px.pixel(r.left, r.top);

    let (mut t, mut b, mut l, mut rr) = (r.top, r.bottom, r.left, r.right);
    while t - r.top < max_trim_v && t < b - 1 && row_uniform(t, l, rr, edge) {
        t += 1;
    }
    while r.bottom - b < max_trim_v && b - 1 > t && row_uniform(b - 1, l, rr, edge) {
        b -= 1;
    }
    while l - r.left < max_trim_h && l < rr - 1 && col_uniform(l, t, b, edge) {
        l += 1;
    }
    while r.right - rr < max_trim_h && rr - 1 > l && col_uniform(rr - 1, t, b, edge) {
        rr -= 1;
    }
    *r = RECT {
        left: l,
        top: t,
        right: rr,
        bottom: b,
    };
}

fn unity_game_rect(view_hwnd: HWND, ox: i32, oy: i32, frame: &Frame) -> Sub {
    let view = rect_offset(&client_screen_rect(view_hwnd), -ox, -oy);
    let dpi = unsafe { GetDpiForWindow(view_hwnd) }.max(96);
    let top_ui = (UNITY_TOP_UI_PX * dpi as f64 / 96.0).round() as i32;
    let mut cap = rect_intersect(
        &RECT {
            top: view.top + top_ui,
            ..view
        },
        &frame.bounds(),
    );
    trim_letterbox(&mut cap, frame);
    Sub {
        hit: rect_intersect(&view, &frame.bounds()),
        capture: cap,
    }
}

/// 현재 창 배치를 스냅샷한다. `exclude`는 자기 오버레이 창.
pub fn snapshot(exclude: HWND, frame: &Frame) -> Targets {
    let (ox, oy) = (frame.origin_x, frame.origin_y);
    let bounds = frame.bounds();

    let mut ctx = EnumCtx {
        exclude,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_top), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }

    let mut windows = Vec::with_capacity(ctx.out.len());
    for (hwnd, title, class) in ctx.out {
        let frame_rect = rect_intersect(&rect_offset(&frame_bounds(hwnd), -ox, -oy), &bounds);
        if rect_empty(&frame_rect) {
            continue;
        }
        let capture = rect_intersect(&rect_offset(&client_screen_rect(hwnd), -ox, -oy), &frame_rect);

        let mut subs = Vec::new();
        if class == "UnityContainerWndClass" {
            let mut views: Vec<HWND> = Vec::new();
            unsafe {
                let _ = EnumChildWindows(
                    Some(hwnd),
                    Some(enum_child),
                    LPARAM(&mut views as *mut Vec<HWND> as isize),
                );
            }
            subs = views
                .into_iter()
                .map(|v| unity_game_rect(v, ox, oy, frame))
                .collect();
        }

        windows.push(Target {
            title,
            class,
            frame_rect,
            capture,
            subs,
        });
    }

    let mut monitors: Vec<RECT> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor),
            LPARAM(&mut monitors as *mut Vec<RECT> as isize),
        );
    }
    let monitors = monitors
        .into_iter()
        .map(|m| rect_intersect(&rect_offset(&m, -ox, -oy), &bounds))
        .collect();

    Targets { windows, monitors }
}

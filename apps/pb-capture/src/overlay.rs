//! 영역 선택 오버레이
//!
//! - 시작 시 미리 만들어 숨겨 둔다 (단축키 반응 속도).
//! - 단축키 → 화면 정지 캡처 → 창 스냅샷 → 오버레이 표시.
//! - 드래그: 박스 영역 / 클릭: 마우스 아래 대상(Unity Game 뷰 > 창 > 모니터).
//! - Esc·우클릭: 취소. 결과는 클립보드로.
//! - 끝나면 정지 화면·버퍼를 모두 해제해 상주 메모리를 돌려준다.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::metrics;
use crate::screen::{self, Dib, Frame};
use crate::targets::{self, Targets};
use crate::util::*;

const DRAG_THRESHOLD: i32 = 4;
const LABEL_W: i32 = 260;
const LABEL_H: i32 = 24;
const COLOR_BORDER: u32 = 0x00FF_AE00; // BGR → (0,174,255) 파랑
const COLOR_LABEL_BG: u32 = 0x0020_2020;

struct Session {
    frame: Frame,
    targets: Targets,
    back: Dib,
    drag_start: Option<(i32, i32)>,
    dragging: bool,
    active: Option<(RECT, &'static str)>,
    deco: RECT,
    t0: Instant,
}

impl Session {
    fn new(frame: Frame, targets: Targets, back: Dib, active: Option<(RECT, &'static str)>, t0: Instant) -> Self {
        Session {
            frame,
            targets,
            back,
            drag_start: None,
            dragging: false,
            // 처음 밝게 그린 대상도 장식 영역으로 기억해야, 드래그를 시작할 때 그 영역을 다시 어둡게 그린다
            deco: deco_rect(&active),
            active,
            t0,
        }
    }
}

thread_local! {
    static OVERLAY: Cell<HWND> = Cell::new(HWND::default());
    static FONT: Cell<HFONT> = Cell::new(HFONT::default());
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

fn hwnd() -> HWND {
    OVERLAY.with(|h| h.get())
}

pub fn init(hinst: HINSTANCE) {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: w!("PbCaptureOverlay"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let h = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("PbCaptureOverlay"),
            w!("pb-capture overlay"),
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
        .expect("overlay window");
        OVERLAY.with(|c| c.set(h));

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

pub fn is_active() -> bool {
    SESSION.with(|s| s.borrow().is_some())
}

/// 트레이에서 호출: 지금 화면을 정지시키고 오버레이를 띄운다.
pub fn begin() {
    if is_active() {
        return;
    }
    let t0 = Instant::now();
    let Some((frame, gt)) = screen::grab() else {
        metrics::log("grab 실패");
        return;
    };
    begin_with(frame, gt, t0);
}

/// 이미 정지 캡처한 화면으로 오버레이를 띄운다. `t0`는 단축키를 누른 시각.
pub fn begin_with(frame: Frame, gt: screen::GrabTimes, t0: Instant) {
    if is_active() {
        return;
    }
    let t_grab = gt.alloc + gt.blit + gt.dim;

    let t1 = Instant::now();
    let targets = targets::snapshot(hwnd(), &frame);
    let t_snap = metrics::ms(t1);
    let unity_views: usize = targets.windows.iter().map(|w| w.subs.len()).sum();

    let Some(back) = Dib::new(frame.bright.w, frame.bright.h) else {
        metrics::log("back buffer 생성 실패");
        return;
    };

    let (ox, oy, w, h) = (frame.origin_x, frame.origin_y, frame.bright.w, frame.bright.h);
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let (cx, cy) = (cursor.x - ox, cursor.y - oy);
    let active = hover_active(&targets, cx, cy);

    SESSION.with(|s| {
        *s.borrow_mut() = Some(Session::new(frame, targets, back, active, t0));
    });

    unsafe {
        let h_ov = hwnd();
        let _ = SetWindowPos(h_ov, Some(HWND_TOPMOST), ox, oy, w, h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(h_ov);
        let _ = SetFocus(Some(h_ov));
        let _ = InvalidateRect(Some(h_ov), None, false);
        let _ = UpdateWindow(h_ov);
    }
    metrics::log(&format!(
        "overlay shown: total {:.1}ms (grab {:.1}ms [alloc {:.1} blit {:.1} dim {:.1}] {}x{}, snapshot {:.1}ms, {} windows, {} unity game views)",
        metrics::ms(t0),
        t_grab,
        gt.alloc,
        gt.blit,
        gt.dim,
        w,
        h,
        t_snap,
        SESSION.with(|s| s.borrow().as_ref().map(|s| s.targets.windows.len()).unwrap_or(0)),
        unity_views
    ));
}

fn hover_active(t: &Targets, x: i32, y: i32) -> Option<(RECT, &'static str)> {
    t.hit(x, y).map(|h| (h.rect, h.kind.label()))
}

fn label_rect(r: &RECT) -> RECT {
    let top = if r.top - LABEL_H - 3 >= 0 {
        r.top - LABEL_H - 3
    } else {
        r.top + 3
    };
    RECT {
        left: r.left - 2,
        top,
        right: r.left - 2 + LABEL_W,
        bottom: top + LABEL_H,
    }
}

fn deco_rect(active: &Option<(RECT, &'static str)>) -> RECT {
    match active {
        Some((r, _)) => rect_union(&rect_inflate(r, 3), &label_rect(r)),
        None => RECT::default(),
    }
}

/// active가 바뀌었으면 이전/새 장식 영역만 다시 그리게 한다.
fn set_active(s: &mut Session, active: Option<(RECT, &'static str)>) {
    if let Some(dirty) = update_active(s, active) {
        unsafe {
            let _ = InvalidateRect(Some(hwnd()), Some(&dirty), false);
        }
    }
}

/// active를 바꾸고 다시 그려야 할 영역을 돌려준다 (안 바뀌었으면 None)
fn update_active(s: &mut Session, active: Option<(RECT, &'static str)>) -> Option<RECT> {
    let same = match (&s.active, &active) {
        (Some((a, la)), Some((b, lb))) => a == b && la == lb,
        (None, None) => true,
        _ => false,
    };
    if same {
        return None;
    }
    let new_deco = deco_rect(&active);
    let dirty = rect_union(&s.deco, &new_deco);
    s.active = active;
    s.deco = new_deco;
    Some(dirty)
}

/// `--overlay-test`: 화면 없이 드래그 중 부분 다시 그리기가 전체 다시 그리기와 같은지 점검한다.
pub fn run_test() {
    let (w, h) = (3840, 2160);
    let (Some(mut bright), Some(mut dim), Some(back), Some(screen), Some(full)) =
        (Dib::new(w, h), Dib::new(w, h), Dib::new(w, h), Dib::new(w, h), Dib::new(w, h))
    else {
        metrics::log("overlay-test: DIB 생성 실패");
        return;
    };
    for (i, p) in bright.pixels_mut().iter_mut().enumerate() {
        let (x, y) = (i as i32 % w, i as i32 / w);
        *p = 0xFF00_0000 | (((x * 255 / w) as u32) << 16) | (((y * 255 / h) as u32) << 8) | 0x80;
    }
    for (d, s) in dim.pixels_mut().iter_mut().zip(bright.pixels()) {
        *d = (*s >> 1) & 0x007F_7F7F;
    }
    let frame = Frame { origin_x: 0, origin_y: 0, bright, dim };
    let bounds = frame.bounds();
    // 오버레이를 띄울 때와 같은 방식으로 시작: 마우스 아래 대상(모니터)이 밝게 그려진 상태
    let targets = Targets { windows: Vec::new(), monitors: vec![bounds] };
    let first = hover_active(&targets, 800, 450);
    let mut s = Session::new(frame, targets, back, first, Instant::now());
    paint(&mut s, screen.hdc, bounds);
    // 누르고 여러 방향으로 끌기 (시작점 넘어 뒤집기, 위 가장자리에서 라벨 위치 바뀜, 화면 밖)
    s.drag_start = Some((800, 450));
    let path = [
        (801, 451), (803, 452), (820, 470), (900, 520), (1200, 700), (1100, 650), (790, 440),
        (600, 300), (400, 40), (380, 10), (390, 5), (500, 30), (700, 200), (1590, 890), (1700, 1000),
        (-50, -50), (805, 455), (802, 452),
    ];
    let mut worst = 0usize;
    for (k, &(x, y)) in path.iter().enumerate() {
        let (x0, y0) = s.drag_start.unwrap();
        if !s.dragging && ((x - x0).abs() >= DRAG_THRESHOLD || (y - y0).abs() >= DRAG_THRESHOLD) {
            s.dragging = true;
        }
        let active = if s.dragging {
            Some((rect_intersect(&rect_from_points(x0, y0, x, y), &s.frame.bounds()), "영역"))
        } else {
            s.active
        };
        let t = Instant::now();
        if let Some(dirty) = update_active(&mut s, active) {
            paint(&mut s, screen.hdc, dirty);
        }
        let paint_ms = metrics::ms(t);
        paint(&mut s, full.hdc, bounds);
        let diff = screen.pixels().iter().zip(full.pixels()).filter(|(a, b)| a != b).count();
        worst = worst.max(diff);
        metrics::log(&format!("overlay-test step {k} ({x},{y}) active={:?} diff={diff} paint {paint_ms:.1}ms", s.active.map(|a| a.0)));
    }
    metrics::log(&format!("overlay-test done: worst diff {worst} px"));
}

fn paint(s: &mut Session, hdc: HDC, rc: RECT) {
    let rc = rect_intersect(&rc, &s.frame.bounds());
    if rect_empty(&rc) {
        return;
    }
    unsafe {
        let back = s.back.hdc;
        let _ = BitBlt(
            back,
            rc.left,
            rc.top,
            rect_w(&rc),
            rect_h(&rc),
            Some(s.frame.dim.hdc),
            rc.left,
            rc.top,
            SRCCOPY,
        );
        if let Some((r, label)) = s.active {
            let ir = rect_intersect(&r, &rc);
            if !rect_empty(&ir) {
                let _ = BitBlt(
                    back,
                    ir.left,
                    ir.top,
                    rect_w(&ir),
                    rect_h(&ir),
                    Some(s.frame.bright.hdc),
                    ir.left,
                    ir.top,
                    SRCCOPY,
                );
            }
            let brush = CreateSolidBrush(COLORREF(COLOR_BORDER));
            FrameRect(back, &rect_inflate(&r, 1), brush);
            FrameRect(back, &rect_inflate(&r, 2), brush);
            let _ = DeleteObject(brush.into());

            let lr = label_rect(&r);
            let bg = CreateSolidBrush(COLORREF(COLOR_LABEL_BG));
            FillRect(back, &lr, bg);
            let _ = DeleteObject(bg.into());
            let old_font = SelectObject(back, FONT.with(|f| f.get()).into());
            SetBkMode(back, TRANSPARENT);
            SetTextColor(back, COLORREF(0x00FF_FFFF));
            let text: Vec<u16> = format!("{label}  {} × {}", rect_w(&r), rect_h(&r))
                .encode_utf16()
                .collect();
            let _ = TextOutW(back, lr.left + 8, lr.top + 3, &text);
            SelectObject(back, old_font);
        }
        let _ = BitBlt(
            hdc,
            rc.left,
            rc.top,
            rect_w(&rc),
            rect_h(&rc),
            Some(back),
            rc.left,
            rc.top,
            SRCCOPY,
        );
    }
}

/// 세션을 끝낸다. `rect`가 있으면 클립보드로 복사.
fn finish(rect: Option<RECT>) {
    // 먼저 세션을 꺼내서 borrow를 풀어 둔다 (창 숨기기가 메시지를 재진입시킴).
    let Some(s) = SESSION.with(|c| c.borrow_mut().take()) else {
        return;
    };
    let h_ov = hwnd();
    unsafe {
        let _ = ReleaseCapture();
        let _ = ShowWindow(h_ov, SW_HIDE);
    }
    if let Some(r) = rect {
        let r = rect_intersect(&r, &s.frame.bounds());
        let t = Instant::now();
        match crate::clipboard::copy_rect(h_ov, &s.frame.bright, &r) {
            Ok(()) => metrics::log(&format!(
                "copied {}x{} in {:.1}ms (session {:.0}ms)",
                rect_w(&r),
                rect_h(&r),
                metrics::ms(t),
                metrics::ms(s.t0)
            )),
            Err(e) => metrics::log(&format!("copy 실패: {e}")),
        }
        if !rect_empty(&r) {
            if open_editor(&s.frame.bright, &r) {
                crate::flow::editor_taken();
            } else {
                crate::flow::restore_editor();
            }
        } else {
            crate::flow::restore_editor();
        }
    } else {
        metrics::log("cancelled");
        crate::flow::restore_editor();
    }
    drop(s);
    metrics::log(&format!("after release: {}", metrics::memory_summary()));
}

/// 캡처 결과를 임시 파일로 넘기고 편집기에 연다 (떠 있으면 거기로, 없으면 새로). 성공하면 true.
fn open_editor(src: &Dib, r: &RECT) -> bool {
    let t = Instant::now();
    let path = match crate::handoff::write_rect(src, r) {
        Ok(p) => p,
        Err(e) => {
            metrics::log(&format!("handoff 쓰기 실패: {e}"));
            return false;
        }
    };
    let t_write = metrics::ms(t);
    let now = crate::handoff::unix_ms().to_string();
    // 편집기가 떠 있으면 거기로, 없으면 새로 띄운다
    let cmd = format!("image	{}	{now}", path.display());
    let args = ["--edit".into(), path.clone().into_os_string(), "--t".into(), now.into()];
    match crate::editor::open_or_spawn(&cmd, &args) {
        Ok(()) => {
            metrics::log(&format!("editor opened (handoff write {t_write:.1}ms)"));
            true
        }
        Err(e) => {
            metrics::log(&format!("editor spawn 실패: {e}"));
            let _ = std::fs::remove_file(&path);
            false
        }
    }
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                SESSION.with(|c| {
                    if let Ok(mut b) = c.try_borrow_mut() {
                        if let Some(s) = b.as_mut() {
                            paint(s, hdc, ps.rcPaint);
                        }
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                SESSION.with(|c| {
                    if let Ok(mut b) = c.try_borrow_mut() {
                        if let Some(s) = b.as_mut() {
                            let active = match s.drag_start {
                                Some((x0, y0)) => {
                                    if !s.dragging
                                        && ((x - x0).abs() >= DRAG_THRESHOLD
                                            || (y - y0).abs() >= DRAG_THRESHOLD)
                                    {
                                        s.dragging = true;
                                    }
                                    if s.dragging {
                                        // 화면 밖으로 끌어도 크기 표시가 실제 잡히는 영역과 같게
                                        let r = rect_intersect(&rect_from_points(x0, y0, x, y), &s.frame.bounds());
                                        Some((r, "영역"))
                                    } else {
                                        s.active
                                    }
                                }
                                None => hover_active(&s.targets, x, y),
                            };
                            set_active(s, active);
                        }
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp);
                SESSION.with(|c| {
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
                // 드래그였으면 드래그 영역, 클릭이었으면 hover 대상
                let rect = SESSION.with(|c| {
                    c.try_borrow()
                        .ok()
                        .and_then(|b| b.as_ref().and_then(|s| s.active.map(|(r, _)| r)))
                });
                finish(rect);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                finish(None);
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                finish(None);
                LRESULT(0)
            }
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                // 다른 창으로 포커스가 넘어가면 취소
                finish(None);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

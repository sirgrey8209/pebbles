//! Win32 쪽 일: 영상 칸, 입력 전달, 단일 창 수신, 종료.
//!
//! 창 구성
//! - 메인 창: eframe(winit)이 만든다. egui가 왼쪽 패널 등을 그린다.
//! - 영상 칸: 메인 창 안의 자식 창(VIDEO_CLASS). mpv는 `wid`로 받은 창을 자기 자식 창으로 꽉
//!   채우므로, 메인 창이 아니라 이 칸을 넘겨야 패널 자리를 비워 둘 수 있다. 칸의 위치·크기는
//!   UI가 매 화면 egui 가운데 영역에 맞춘다 (place_video).
//! - 수신 창: 보이지 않는 최상위 창(CLASS). 뒤에 뜬 실행이 FindWindow로 찾아 파일 경로를
//!   보낸다 (single.rs). winit 창은 클래스 이름을 정할 수 없어서 따로 둔다.
//!
//! mpv가 만든 창은 일부러 비활성이라 입력을 받지 못한다 (input.rs 참고).
//! - 마우스: 영상 칸이 받아 mpv로 넘긴다. 커서 자동 숨김도 여기서.
//! - 키보드: 포커스는 메인 창에 있으므로, 메인 창을 가로채서(SetWindowSubclass) 키를 전부 mpv로
//!   넘긴다. 패널에는 글자 입력칸이 없으니 egui는 키를 몰라도 된다.

use std::cell::RefCell;
use std::ffi::c_void;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::{HIMC, ImmAssociateContext};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_F4;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::input::Input;
use crate::mpv::Mpv;
use crate::settings::{self, Settings};

/// 수신 창 클래스 (single.rs가 이 이름으로 대표 창을 찾는다)
pub const CLASS: PCWSTR = w!("pb-player");
const VIDEO_CLASS: PCWSTR = w!("pb-player.video");

const WM_MPV_GONE: u32 = WM_APP + 2; // mpv 종료가 끝났음 (종료 스레드가 보냄)
/// windows 크레이트에서는 UI_Controls 기능에 들어 있어서, 이것 하나 때문에 기능을 늘리지 않고 직접 적는다
const WM_MOUSELEAVE: u32 = 0x02A3;

const CURSOR_TIMER: usize = 1;
const CURSOR_HIDE_MS: u32 = 1000;
/// 열 파일을 모으는 시간: 탐색기에서 여러 개를 골라 열면 exe가 파일마다 따로 떠서 경로가
/// 하나씩 도착한다. 마지막 도착 뒤 이만큼 더 오는 게 없으면 한 번에 연다.
const OPEN_TIMER: usize = 2;
const OPEN_DELAY_MS: u32 = 500;

struct State {
    mpv: Option<Mpv>,
    main: HWND,
    video: HWND,
    receiver: HWND,
    closing: bool,
    input: Input,
    /// 마우스가 가만히 있어 커서를 숨긴 상태
    cursor_hidden: bool,
    /// 마지막 마우스 위치 — 창이 바뀌며 생기는 가짜 WM_MOUSEMOVE로 커서가 다시 나타나지 않게
    last_mouse: (i32, i32),
    /// 열려고 모으는 중인 파일 (OPEN_TIMER가 열면 비운다)
    pending: Vec<String>,
    /// 단일 창 대표 뮤텍스 — 창을 닫기 시작할 때 놓는다
    instance_mutex: Option<HANDLE>,
    /// 전체 화면에 들어가기 전 창 배치 (닫을 때 이걸 저장한다)
    before_fullscreen: Option<WINDOWPLACEMENT>,
    /// 닫을 때 저장할 패널 상태 (UI가 매 화면 알려 준다)
    panel: (bool, f32, settings::Tab),
    video_rect: (i32, i32, i32, i32),
    /// 영상 칸에 뚫어 둔 구멍 (패널 자리, 영상 칸 좌표). 바깥 None = 아직 모름(다시 적용해야 함) —
    /// 영상 칸 크기가 바뀌면 영역도 다시 만들어야 해서
    hole: Option<Option<(i32, i32, i32, i32)>>,
}

thread_local! {
    static STATE: RefCell<State> = const {
        RefCell::new(State {
            mpv: None,
            main: HWND(std::ptr::null_mut()),
            video: HWND(std::ptr::null_mut()),
            receiver: HWND(std::ptr::null_mut()),
            closing: false,
            input: Input::new(),
            cursor_hidden: false,
            last_mouse: (i32::MIN, i32::MIN),
            pending: Vec::new(),
            instance_mutex: None,
            before_fullscreen: None,
            panel: (true, 270.0, settings::Tab::Files),
            video_rect: (0, 0, 0, 0),
            hole: None,
        })
    };
}

/// 상태를 빌린다. 창 프로시저는 다른 처리 도중에 다시 불릴 수 있어서, 이미 빌려 있으면
/// 패닉 대신 None (그 메시지는 건너뛴다).
fn st<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut s| f(&mut s)))
}

/// mpv가 살아 있을 때만 (닫는 중이면 None)
pub fn with_mpv<R>(f: impl FnOnce(&Mpv) -> R) -> Option<R> {
    st(|s| s.mpv.as_ref().map(f)).flatten()
}

fn with_input<R>(f: impl FnOnce(&mut Input, &Mpv) -> R) -> Option<R> {
    st(|s| {
        let State { mpv, input, .. } = s;
        mpv.as_ref().map(|m| f(input, m))
    })
    .flatten()
}

// ── 시작 ───────────────────────────────────────────

/// 영상 칸·수신 창을 만들고 메인 창을 가로챈다. 돌려준 영상 칸을 mpv의 `wid`로 넘긴다.
pub fn create_windows(main: HWND) -> windows::core::Result<HWND> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(video_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // mpv가 그리기 전 잠깐 보이는 바탕 — 흰색 번쩍임 대신 검정
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: VIDEO_CLASS,
            ..Default::default()
        });
        let video = CreateWindowExW(
            WINDOW_EX_STYLE(0), VIDEO_CLASS, None,
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0, 0, 0, 0, Some(main), None, Some(hinst), None,
        )?;

        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(receiver_proc),
            hInstance: hinst,
            lpszClassName: CLASS,
            ..Default::default()
        });
        // 보이지 않는 최상위 창 (메시지 전용 창은 FindWindow로 찾을 수 없어서 이렇게)
        let receiver = CreateWindowExW(
            WINDOW_EX_STYLE(0), CLASS, w!("pb-player"), WS_POPUP,
            0, 0, 0, 0, None, None, Some(hinst), None,
        )?;

        // 자식 창(영상 칸) 위에는 egui가 그리지 않도록
        let style = GetWindowLongW(main, GWL_STYLE);
        SetWindowLongW(main, GWL_STYLE, style | WS_CLIPCHILDREN.0 as i32);
        let _ = SetWindowSubclass(main, Some(main_subclass), 1, 0);
        // 한글 입력 상태에서도 l·m 같은 글자 단축키가 그대로 오도록 IME를 끈다
        let _ = ImmAssociateContext(main, HIMC::default());

        st(|s| {
            s.main = main;
            s.video = video;
            s.receiver = receiver;
        });
        Ok(video)
    }
}

/// mpv 준비가 끝난 뒤 넘겨 받는다
pub fn install(mpv: Mpv, instance_mutex: Option<HANDLE>, saved: &Settings) {
    st(|s| {
        s.mpv = Some(mpv);
        s.instance_mutex = instance_mutex;
        s.panel = (saved.panel_open, saved.panel_width, saved.tab);
    });
}

/// 저장된 위치·크기로 창을 놓는다 (처음 실행이면 주 모니터 가운데)
pub fn place_main(main: HWND, saved: &Settings) {
    unsafe {
        let rect = saved
            .rect
            .map(|(x, y, w, h)| RECT { left: x, top: y, right: x + w, bottom: y + h })
            .filter(|r| !MonitorFromRect(r, MONITOR_DEFAULTTONULL).is_invalid())
            .unwrap_or_else(default_rect);
        // 최대화가 아니면 숨긴 채로 자리만 잡는다 — 첫 화면을 그린 뒤 eframe이 보여 준다
        let wp = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            showCmd: if saved.maximized { SW_SHOWMAXIMIZED.0 as u32 } else { SW_HIDE.0 as u32 },
            rcNormalPosition: rect,
            ..Default::default()
        };
        let _ = SetWindowPlacement(main, &wp);
        // 앱 아이콘 = exe 리소스 1번 (build.rs가 넣는다). 없으면 그대로
        if let Ok(hinst) = GetModuleHandleW(None) {
            for (which, cx, cy) in [(ICON_BIG, SM_CXICON, SM_CYICON), (ICON_SMALL, SM_CXSMICON, SM_CYSMICON)] {
                if let Ok(h) = LoadImageW(Some(hinst.into()), PCWSTR(1 as *const u16), IMAGE_ICON, GetSystemMetrics(cx), GetSystemMetrics(cy), LR_DEFAULTCOLOR) {
                    SendMessageW(main, WM_SETICON, Some(WPARAM(which as usize)), Some(LPARAM(h.0 as isize)));
                }
            }
        }
    }
}

/// 처음 실행: 주 모니터 작업 영역 가로 60%, 16:9, 가운데
fn default_rect() -> RECT {
    unsafe {
        let mon = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let (aw, ah) = (wa.right - wa.left, wa.bottom - wa.top);
        let w = aw * 6 / 10;
        let h = (w * 9 / 16).min(ah * 9 / 10);
        let (x, y) = (wa.left + (aw - w) / 2, wa.top + (ah - h) / 2);
        // SetWindowPlacement는 작업 영역 기준 좌표를 쓴다
        RECT { left: x - wa.left, top: y - wa.top, right: x - wa.left + w, bottom: y - wa.top + h }
    }
}

// ── UI가 매 화면 부르는 것 ──────────────────────────

/// 영상 칸을 메인 창 클라이언트 좌표(물리 픽셀)의 이 자리로 옮긴다. 바뀌었을 때만.
pub fn place_video(x: i32, y: i32, w: i32, h: i32) {
    let Some(video) = st(|s| {
        let r = (x, y, w.max(1), h.max(1));
        (s.video_rect != r && !s.video.is_invalid()).then(|| {
            s.video_rect = r;
            s.hole = None;
            s.video
        })
    })
    .flatten() else {
        return;
    };
    unsafe {
        let _ = SetWindowPos(video, None, x, y, w.max(1), h.max(1), SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// 영상 칸에 구멍을 낸다 (영상 칸 좌표, 물리 픽셀). 구멍 자리는 영상 칸(과 그 안의 mpv 창)이
/// 잘려 나가서 뒤의 egui 화면이 보이고, 마우스도 egui로 간다. None이면 구멍을 메운다.
pub fn set_video_hole(hole: Option<(i32, i32, i32, i32)>) {
    let Some((video, (w, h))) = st(|s| {
        (s.hole != Some(hole) && !s.video.is_invalid()).then(|| {
            s.hole = Some(hole);
            (s.video, (s.video_rect.2, s.video_rect.3))
        })
    })
    .flatten() else {
        return;
    };
    unsafe {
        match hole {
            None => {
                let _ = SetWindowRgn(video, None, true);
            }
            Some((x, y, hw, hh)) => {
                let rgn = CreateRectRgn(0, 0, w, h);
                let cut = CreateRectRgn(x, y, x + hw, y + hh);
                CombineRgn(Some(rgn), Some(rgn), Some(cut), RGN_DIFF);
                let _ = DeleteObject(cut.into());
                // 성공하면 영역은 운영체제 것이 된다 (지우지 않는다)
                if SetWindowRgn(video, Some(rgn), true) == 0 {
                    let _ = DeleteObject(rgn.into());
                }
            }
        }
    }
}

pub fn set_panel(open: bool, width: f32, tab: settings::Tab) {
    st(|s| s.panel = (open, width, tab));
}

/// 전체 화면에 들어가기 직전/나온 뒤. 들어갈 때의 창 배치를 기억해 두었다가 닫을 때 저장한다.
pub fn note_fullscreen(on: bool) {
    st(|s| {
        if on {
            if s.before_fullscreen.is_none() {
                let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                unsafe {
                    let _ = GetWindowPlacement(s.main, &mut wp);
                }
                s.before_fullscreen = Some(wp);
            }
        } else {
            s.before_fullscreen = None;
        }
    });
}

/// mpv가 스스로 끝났을 때(quit 명령 등) 창을 닫는다
pub fn request_close() {
    if let Some(main) = st(|s| s.main) {
        unsafe {
            let _ = PostMessageW(Some(main), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

// ── 파일 열기 ───────────────────────────────────────

/// 바로 연다: 첫 파일은 지금 것을 바꾸고, 나머지는 재생 목록 뒤에 붙인다 (드롭)
pub fn open_files(files: &[String]) {
    with_mpv(|m| {
        for (i, f) in files.iter().enumerate() {
            m.command_async(&["loadfile", f, if i == 0 { "replace" } else { "append" }]);
        }
    });
}

/// 열 파일을 모은다. OPEN_DELAY_MS 동안 더 오는 게 없으면 open_pending이 연다.
pub fn queue_files(files: Vec<String>) {
    if files.is_empty() {
        return;
    }
    let Some(receiver) = st(|s| {
        s.pending.extend(files);
        s.receiver
    }) else {
        return;
    };
    unsafe {
        let _ = SetTimer(Some(receiver), OPEN_TIMER, OPEN_DELAY_MS, None);
    }
}

/// 이름순 비교 (탐색기처럼 숫자는 크기로: "2" < "10", 대소문자 무시)
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (na, nb) = (take(&mut a), take(&mut b));
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord.is_ne() {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord.is_ne() {
                    return ord;
                }
                a.next();
                b.next();
            }
        }
    }
}

/// 모은 파일을 연다. 하나면 그 파일(+ 같은 폴더가 재생 목록으로 채워짐),
/// 여러 개면 고른 파일들로 재생 목록을 만든다. 여러 exe가 거의 동시에 떠서 도착 순서가
/// 선택 순서와 다를 수 있으므로, 탐색기 기본 정렬처럼 이름순으로 정렬한다.
fn open_pending() {
    let Some(mut files) = st(|s| std::mem::take(&mut s.pending)) else { return };
    let mut seen = std::collections::HashSet::new();
    files.retain(|f| seen.insert(f.to_lowercase()));
    files.sort_by(|a, b| natural_cmp(a, b));
    open_files(&files);
}

/// 다른 실행이 파일을 넘겨 왔을 때 창을 앞으로 (보내는 쪽이 AllowSetForegroundWindow로 허락해 준다)
fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

// ── 창 프로시저 ─────────────────────────────────────

fn mouse_pos(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

fn set_cursor_hidden(hidden: bool) {
    unsafe {
        if hidden {
            SetCursor(None);
        } else if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
            SetCursor(Some(arrow));
        }
    }
}

/// 메인(winit) 창 가로채기: 키보드 → mpv, 영상 위 휠 → mpv, 닫기 → 정리 후 종료
extern "system" fn main_subclass(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        match msg {
            // Alt+F4는 창 닫기로 그대로 둔다
            WM_KEYDOWN | WM_SYSKEYDOWN if !(msg == WM_SYSKEYDOWN && wp.0 == VK_F4.0 as usize) => {
                with_input(|i, m| i.key_down(m, wp.0 as u32, lp.0));
                // 넘기지 못한 키도 먹는다: Alt 조합이 메뉴를 띄우지 않게, egui가 Tab 등으로 포커스를 옮기지 않게
                return LRESULT(0);
            }
            WM_KEYUP | WM_SYSKEYUP => {
                with_input(|i, m| i.key_up(m, wp.0 as u32));
                // WM_SYSKEYUP을 기본 처리에 넘기면 Alt를 뗄 때 시스템 메뉴 모드로 들어간다
                return LRESULT(0);
            }
            // 글자는 input.rs가 WM_KEYDOWN에서 직접 구한다. WM_SYSCHAR는 기본 처리에 가면 '띵' 소리가 난다
            WM_CHAR | WM_SYSCHAR | WM_DEADCHAR | WM_SYSDEADCHAR => return LRESULT(0),
            WM_KILLFOCUS => {
                with_input(|i, m| i.release_all(m));
            }
            // 휠은 포커스 창(메인)으로 온다 — 커서가 영상 위에 있으면 mpv 몫
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                let video = st(|s| s.video).unwrap_or_default();
                let mut r = RECT::default();
                if !video.is_invalid() && GetWindowRect(video, &mut r).is_ok() && PtInRect(&r, pt).as_bool() {
                    let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                    with_input(|i, m| i.wheel(m, delta, msg == WM_MOUSEHWHEEL));
                    return LRESULT(0);
                }
            }
            WM_CLOSE => {
                begin_close();
                return LRESULT(0);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

/// 영상 칸: 마우스 → mpv, 커서 자동 숨김 (mpv 창이 비활성이라 mpv 쪽 숨김이 먹지 않는다)
extern "system" fn video_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                let (x, y) = mouse_pos(lp);
                let moved = st(|s| {
                    let moved = s.last_mouse != (x, y);
                    s.last_mouse = (x, y);
                    if moved && s.cursor_hidden {
                        s.cursor_hidden = false;
                        set_cursor_hidden(false);
                    }
                    moved
                })
                .unwrap_or(false);
                if moved {
                    let _ = SetTimer(Some(hwnd), CURSOR_TIMER, CURSOR_HIDE_MS, None);
                    with_input(|i, m| i.mouse_move(m, hwnd, x, y));
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                // 영상 위에서 패널(구멍)로 옮겨 간 것이면 mpv에는 알리지 않는다 — 알리면 하단바가
                // 바로 숨고, 하단바를 따라 패널도 숨어 버린다. 창 밖으로 나갔을 때만 알린다.
                let mut pt = POINT::default();
                let main = st(|s| s.main).unwrap_or_default();
                let onto_panel = GetCursorPos(&mut pt).is_ok() && WindowFromPoint(pt) == main;
                if onto_panel {
                    with_input(|i, _| i.hovering = false);
                } else {
                    with_input(|i, m| i.mouse_leave(m));
                }
                st(|s| s.last_mouse = (i32::MIN, i32::MIN));
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let (x, y) = mouse_pos(lp);
                let (button, down) = match msg {
                    WM_LBUTTONDOWN => ("MBTN_LEFT", true),
                    WM_LBUTTONUP => ("MBTN_LEFT", false),
                    WM_RBUTTONDOWN => ("MBTN_RIGHT", true),
                    WM_RBUTTONUP => ("MBTN_RIGHT", false),
                    WM_MBUTTONDOWN => ("MBTN_MID", true),
                    WM_MBUTTONUP => ("MBTN_MID", false),
                    // XBUTTON1 = 뒤로, XBUTTON2 = 앞으로
                    _ => (if (wp.0 >> 16) & 0xFFFF == 1 { "MBTN_BACK" } else { "MBTN_FORWARD" }, msg == WM_XBUTTONDOWN),
                };
                with_input(|i, m| i.button(m, hwnd, button, down, x, y));
                // WM_XBUTTON*은 처리했으면 TRUE를 돌려주는 규칙
                return LRESULT((msg == WM_XBUTTONDOWN || msg == WM_XBUTTONUP) as isize);
            }
            // "비활성 창 스크롤" 설정이면 휠이 커서 아래 창(여기)으로 바로 온다
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                with_input(|i, m| i.wheel(m, delta, msg == WM_MOUSEHWHEEL));
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == CURSOR_TIMER => {
                let _ = KillTimer(Some(hwnd), CURSOR_TIMER);
                let hovering = st(|s| {
                    s.cursor_hidden = true;
                    s.input.hovering
                })
                .unwrap_or(false);
                if hovering {
                    set_cursor_hidden(true);
                }
                return LRESULT(0);
            }
            // 기본 처리는 부모(egui 창)에 먼저 물어서 egui 커서가 덮어쓰므로 여기서 정한다
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                set_cursor_hidden(st(|s| s.cursor_hidden).unwrap_or(false));
                return LRESULT(1);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// 수신 창: 다른 실행이 넘긴 파일, 모은 파일 열기, 종료 마무리
extern "system" fn receiver_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COPYDATA => {
                // 닫는 중이면 거절한다 → 보낸 쪽이 새 대표가 된다
                let Some((false, main)) = st(|s| (s.closing, s.main)) else { return LRESULT(0) };
                let Some(files) = crate::single::receive(lp) else { return LRESULT(0) };
                queue_files(files);
                bring_to_front(main);
                return LRESULT(1);
            }
            WM_TIMER if wp.0 == OPEN_TIMER => {
                let _ = KillTimer(Some(hwnd), OPEN_TIMER);
                open_pending();
                return LRESULT(0);
            }
            WM_MPV_GONE => {
                // 설정은 이미 저장했고 mpv도 정리됐다. egui·창 정리는 운영체제에 맡긴다.
                std::process::exit(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

// ── 종료 ───────────────────────────────────────────

/// 설정을 저장하고 창을 숨긴 뒤 mpv를 다른 스레드에서 끈다. 끝나면 WM_MPV_GONE으로 프로세스를 끝낸다.
/// (mpv가 종료하면서 자식 창을 없애는 동안 우리 창에 동기 메시지를 보낼 수 있어서,
///  UI 스레드가 막혀 기다리면 서로 기다리다 멈출 수 있다.)
fn begin_close() {
    let Some((Some(mpv), main, receiver, fs, mutex, panel)) = st(|s| {
        if s.closing {
            return (None, s.main, s.receiver, None, None, s.panel);
        }
        s.closing = true;
        (s.mpv.take(), s.main, s.receiver, s.before_fullscreen, s.instance_mutex.take(), s.panel)
    }) else {
        return;
    };
    unsafe {
        // 대표 자리를 바로 내려놓는다: 프로세스가 DLL 정리로 몇 초 더 남는 동안 새로 연 파일은
        // 새 프로세스가 대표가 되어 받는다
        if let Some(m) = mutex {
            let _ = CloseHandle(m);
        }
        let wp = fs.unwrap_or_else(|| {
            let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(main, &mut wp);
            wp
        });
        let r = wp.rcNormalPosition;
        settings::save(&Settings {
            volume: mpv.get_f64("volume").unwrap_or(100.0),
            rect: Some((r.left, r.top, r.right - r.left, r.bottom - r.top)),
            maximized: wp.showCmd == SW_SHOWMAXIMIZED.0 as u32,
            panel_open: panel.0,
            panel_width: panel.1,
            tab: panel.2,
        });
        // 창은 바로 숨긴다. mpv 정리는 0.1초 안쪽이지만, 프로세스가 끝난 뒤 libmpv DLL을
        // 내리는 데 몇 초 걸려서 작업 관리자에는 잠깐 더 남아 있을 수 있다.
        let _ = ShowWindow(main, SW_HIDE);
    }
    let destroyer = mpv.into_destroyer();
    let receiver_raw = receiver.0 as usize;
    std::thread::spawn(move || {
        destroyer.run();
        unsafe {
            let _ = PostMessageW(Some(HWND(receiver_raw as *mut c_void)), WM_MPV_GONE, WPARAM(0), LPARAM(0));
        }
    });
}

pub fn message_box(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(crate::APP_NAME), MB_OK | MB_ICONERROR);
    }
}

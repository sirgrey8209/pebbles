//! pb-browser: WebView2 위에 얹은 최소 셸. 탭 + 즐겨찾기만 있다.
//!
//! 구조
//! - 창 여러 개. 제목 표시줄 없이 탭 줄이 제목 표시줄 노릇을 한다(크롬처럼).
//!   탭 줄·툴바·즐겨찾기 바는 GDI로 직접 그리고, 주소창만 네이티브 EDIT를 쓴다.
//! - 탭마다 WebView2 컨트롤러 하나. 환경(브라우저 프로세스)은 모든 창·탭이 공유한다.
//!   탭을 다른 창으로 옮길 때는 컨트롤러의 부모 창만 바꾼다(페이지는 그대로 살아 있다).
//! - WebView2 이벤트 콜백은 앱 상태를 직접 만지지 않고 메시지 전용 창(router)에 PostMessage만 한다.
//!   router가 탭 id로 지금 그 탭을 가진 창을 찾아 처리한다.
//! - 앱 상태는 RefCell 하나. 창을 만들고·옮기고·없애는 Win32 호출은 같은 스레드의 창 프로시저를
//!   동기로 부르므로(WM_SIZE 등), 그런 호출은 상태를 빌리지 않은 채로 한다.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bookmarks;
mod favicon;
mod install;
mod url;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::SystemTime;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, ContainsFullScreenElementChangedEventHandler,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DocumentTitleChangedEventHandler, FaviconChangedEventHandler, GetFaviconCompletedHandler, HistoryChangedEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, SourceChangedEventHandler,
    WindowCloseRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use bookmarks::Node;

pub const APP_NAME: &str = "pb-browser";
const CLASS: PCWSTR = w!("PbBrowserWindow");
const ROUTER_CLASS: PCWSTR = w!("PbBrowserRouter");

// ── 메시지 ──────────────────────────────────────────────
// router 창으로 오는 것
const WM_TAB_EVENT: u32 = WM_APP + 1; // wparam = 탭 id, lparam = EV_*
const WM_ENV_READY: u32 = WM_APP + 2;
const WM_CTRL_CREATED: u32 = WM_APP + 3;
const WM_NEW_WINDOW: u32 = WM_APP + 4; // wparam = 연 탭 id
const WM_TAB_CMD: u32 = WM_APP + 5; // wparam = 탭 id, lparam = CMD_* (웹 페이지에서 누른 단축키)
const WM_FAVICON: u32 = WM_APP + 6; // 사이트 아이콘을 받았다 (INBOX_FAV)
const WM_OPEN_REQ: u32 = WM_APP + 7; // 나중에 실행된 pb-browser가 넘긴 주소 (INBOX_OPEN)

/// WM_COPYDATA 종류: 주소 열기 (빈 문자열이면 새 창)
const COPY_OPEN: usize = 0x5042_4F50;

const EV_TITLE: isize = 1;
const EV_SOURCE: isize = 2;
const EV_HISTORY: isize = 3;
const EV_NAV_START: isize = 4;
const EV_NAV_DONE: isize = 5;
const EV_CLOSE: isize = 6;
const EV_FULLSCREEN: isize = 7;
const EV_FAVICON: isize = 8;

// ── 명령 (WM_COMMAND id) ───────────────────────────────
const ID_EDIT: u16 = 100;
const CMD_BACK: u16 = 101;
const CMD_FWD: u16 = 102;
const CMD_RELOAD: u16 = 103;
const CMD_STAR: u16 = 104;
const CMD_BMMENU: u16 = 105;
const CMD_NEWTAB: u16 = 106;
const CMD_CLOSE_TAB: u16 = 107;
const CMD_REOPEN: u16 = 108;
const CMD_NEXT: u16 = 109;
const CMD_PREV: u16 = 110;
const CMD_FOCUS_ADDR: u16 = 111;
const CMD_GO: u16 = 112;
const CMD_ESC: u16 = 113;
const CMD_FULLSCREEN: u16 = 114;
const CMD_NEWWIN: u16 = 115;
const CMD_TOGGLE_BAR: u16 = 116;
const CMD_DEVTOOLS: u16 = 117;
const CMD_SELECT: u16 = 200;

const TIMER_DEVTOOLS: usize = 1;
/// DevTools 창이 자식 창이 돼도 남겨 두는 제목 표시줄 높이와 테두리 두께 (96 DPI 기준 px). 화면에서 잰 값.
const DEVTOOLS_CAPTION: i32 = 30;
const DEVTOOLS_BORDER: i32 = 7; // 200..=207 = n번째, 208 = 마지막

// ── 팝업 메뉴 항목 ─────────────────────────────────────
const M_TOGGLE: u32 = 1;
const M_EDITFILE: u32 = 2;
const M_IMPORT: u32 = 3;
const M_BAR: u32 = 4;
const M_OPEN: u32 = 5;
const M_OPEN_TAB: u32 = 6;
const M_OPEN_WIN: u32 = 7;
const M_DELETE: u32 = 8;
const M_OPEN_ALL: u32 = 9;
const M_NEWTAB: u32 = 10;
const M_TAB_NEWWIN: u32 = 11;
const M_TAB_CLOSE: u32 = 12;
const M_TAB_CLOSE_OTHERS: u32 = 13;
const M_DEFAULT_BROWSER: u32 = 14;
const M_URL: u32 = 10000; // 10000.. = 메뉴에 나열한 즐겨찾기

// ── 색 ─────────────────────────────────────────────────
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const C_STRIP: COLORREF = rgb(223, 225, 229);
const C_STRIP_INACTIVE: COLORREF = rgb(235, 237, 240);
const C_TAB_HOVER: COLORREF = rgb(234, 236, 239);
const C_STRIP_BTN_HOVER: COLORREF = rgb(205, 208, 213);
const C_STRIP_BTN_PRESS: COLORREF = rgb(190, 193, 199);
const C_CLOSE_HOVER: COLORREF = rgb(196, 43, 28);
const C_CLOSE_PRESS: COLORREF = rgb(160, 36, 24);
const C_WHITE: COLORREF = rgb(255, 255, 255);
const C_ADDR: COLORREF = rgb(240, 242, 244);
const C_BTN_HOVER: COLORREF = rgb(230, 232, 235);
const C_BTN_PRESS: COLORREF = rgb(214, 217, 221);
const C_TEXT: COLORREF = rgb(32, 33, 36);
const C_TEXT_DIM: COLORREF = rgb(80, 84, 90);
const C_ICON: COLORREF = rgb(68, 71, 74);
const C_FOLDER: COLORREF = rgb(95, 99, 104);
const C_DISABLED: COLORREF = rgb(185, 187, 190);
const C_STAR: COLORREF = rgb(26, 115, 232);
const C_LINE: COLORREF = rgb(218, 220, 224);
const C_SEP: COLORREF = rgb(170, 174, 180);

// Segoe Fluent Icons / MDL2 Assets 글리프
const G_BACK: &str = "\u{E72B}";
const G_FWD: &str = "\u{E72A}";
const G_RELOAD: &str = "\u{E72C}";
const G_STOP: &str = "\u{E711}";
const G_CLOSE: &str = "\u{E8BB}";
const G_ADD: &str = "\u{E710}";
const G_STAR: &str = "\u{E734}";
const G_STAR_FILL: &str = "\u{E735}";
const G_BMLIST: &str = "\u{E728}";
const G_MIN: &str = "\u{E921}";
const G_MAX: &str = "\u{E922}";
const G_RESTORE: &str = "\u{E923}";
const G_LINK: &str = "\u{E774}";
const G_FOLDER: &str = "\u{E8B7}";
const G_MORE: &str = "\u{E76C}";

pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("pebbles")
        .join("browser")
}

fn bar_hidden_flag() -> PathBuf {
    data_dir().join("bookmark-bar-hidden")
}

// ── 상태 ───────────────────────────────────────────────
type NewWin = (ICoreWebView2NewWindowRequestedEventArgs, ICoreWebView2Deferral);

struct Tab {
    id: usize,
    ctrl: Option<ICoreWebView2Controller>,
    wv: Option<ICoreWebView2>,
    title: String,
    url: String,
    loading: bool,
    can_back: bool,
    can_fwd: bool,
    pending_url: Option<String>,
    pending_new: Option<NewWin>,
    fav: Option<String>, // 보여 줄 사이트 아이콘의 키 (favicon::key)
    devtools: Option<HWND>, // 붙여 둔 DevTools 창 (WebView2 프로세스의 창)
}

impl Tab {
    fn label(&self) -> &str {
        if !self.title.is_empty() && self.title != "about:blank" {
            &self.title
        } else if !url::display(&self.url).is_empty() {
            &self.url
        } else {
            "새 탭"
        }
    }
}

/// 탭을 닫는다: WebView를 닫고, 아직 넘기지 못한 새 창 요청은 취소로 끝낸다.
fn dispose(tab: Tab) {
    unsafe {
        if let Some(c) = &tab.ctrl {
            let _ = c.Close();
        }
        if let Some((args, def)) = &tab.pending_new {
            let _ = args.SetHandled(true);
            let _ = def.Complete();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Tab(usize),
    TabClose(usize),
    NewTab,
    Min,
    Max,
    Close,
    Back,
    Fwd,
    Reload,
    Star,
    BmMenu,
    Bar(usize),
    BarMore,
    DevSplit, // 페이지와 DevTools 패널 사이 분할선
}

impl Hit {
    fn is_caption(self) -> bool {
        matches!(self, Hit::Min | Hit::Max | Hit::Close)
    }
}

struct Fonts {
    ui: HFONT,
    addr: HFONT,
    icon: HFONT,
    icon_small: HFONT,
    icon_bar: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let px = |v: i32| -(v * dpi as i32 / 96);
        Fonts {
            ui: make_font("Segoe UI", px(12)),
            addr: make_font("Segoe UI", px(14)),
            icon: make_font(icon_face(), px(16)),
            icon_small: make_font(icon_face(), px(10)),
            icon_bar: make_font(icon_face(), px(14)),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [self.ui, self.addr, self.icon, self.icon_small, self.icon_bar] {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

fn make_font(face: &str, height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            height, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
            DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            &HSTRING::from(face),
        )
    }
}

/// Win11은 Segoe Fluent Icons, Win10은 Segoe MDL2 Assets. 코드포인트는 같다.
fn icon_face() -> &'static str {
    static FACE: OnceLock<&'static str> = OnceLock::new();
    FACE.get_or_init(|| unsafe {
        let want = "Segoe Fluent Icons";
        let font = make_font(want, -16);
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        let mut buf = [0u16; 64];
        let n = GetTextFaceW(dc, Some(&mut buf));
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        let _ = DeleteObject(font.into());
        let got = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
        if got.eq_ignore_ascii_case(want) { want } else { "Segoe MDL2 Assets" }
    })
}

#[derive(Default)]
struct Geom {
    strip_h: i32,
    chrome_h: i32,
    tab_x0: i32,
    tab_w: i32,
    tabs: Vec<RECT>,
    closes: Vec<RECT>,
    newtab: RECT,
    min: RECT,
    max: RECT,
    close: RECT,
    back: RECT,
    fwd: RECT,
    reload: RECT,
    addr: RECT,
    star: RECT,
    bm: RECT,
    edit: RECT,
    bar_row: RECT,
    bar: Vec<RECT>, // 바에 보이는 항목 (앞에서부터)
    more: Option<RECT>, // 다 못 보여 줄 때의 » 버튼
    content: RECT,
    devpanel: Option<RECT>, // DevTools를 붙일 오른쪽 자리
    devsplit: Option<RECT>, // 그 왼쪽의 분할선 (끌어서 너비 조절)
}

/// 탭 끌기. 마우스를 붙잡은(SetCapture) 창이 hwnd다.
#[derive(Clone, Copy)]
struct Drag {
    hwnd: HWND,
    tab: usize,   // 탭 id
    grab: POINT,  // 탭 왼쪽 위에서 잡은 곳까지 (클라이언트 px)
    start: POINT, // 누른 곳 (화면)
    mode: DragMode,
    off: POINT, // Window 모드: 커서 - 창 왼쪽 위 (화면)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Pending, // 눌렀지만 아직 끌기 문턱을 넘지 않음
    Strip,   // 탭 줄 안에서 순서 바꾸는 중
    Window,  // 탭 하나짜리 창을 통째로 끌고 다니는 중
}

/// 모든 창이 같이 쓰는 것
struct Shared {
    router: HWND,
    env: Option<ICoreWebView2Environment>,
    next_tab: usize,
    bookmarks: Vec<Node>,
    bm_stamp: Option<SystemTime>,
    closed: Vec<String>,
    bar_visible: bool,
    favicons: favicon::Cache,
}

impl Shared {
    fn save_bookmarks(&mut self) {
        let _ = bookmarks::save(&self.bookmarks);
        self.bm_stamp = bookmarks::modified();
    }
}

struct Win {
    hwnd: HWND,
    edit: HWND,
    tabs: Vec<Tab>,
    active: usize,
    dpi: u32,
    fonts: Fonts,
    edit_h: i32,
    hover: Hit,
    pressed: Hit,
    tracking: bool,
    nc_tracking: bool,
    fullscreen: Option<(i32, WINDOWPLACEMENT)>,
    focus_edit: bool,
    activated: bool,
    drag_left: Option<i32>, // 끌고 있는 탭(=활성 탭)을 그릴 x
    bar: bool,
    bar_w: Vec<i32>, // 즐겨찾기 바 항목 너비 (맨 바깥 항목마다)
    dev_w: i32, // DevTools 패널 너비 (px)
    dev_placed: Cell<Option<RECT>>, // DevTools 창을 마지막으로 놓은 자리 (화면)
    dev_host: HWND, // DevTools 창을 자식으로 담는 자리 창 (패널 크기)
    dev_wait: Option<DevWait>, // F12를 눌렀고 DevTools 창이 뜨기를 기다리는 중
}

/// DevTools 창은 WebView2가 따로 띄우므로, 새로 생긴 창을 찾아 그 탭에 붙인다.
struct DevWait {
    tab: usize,
    pid: u32, // WebView2 브라우저 프로세스
    before: Vec<HWND>,
    ticks: u32,
    hook: Option<HWINEVENTHOOK>, // 그 프로세스의 창 생성·표시 알림
}

impl Drop for DevWait {
    fn drop(&mut self) {
        if let Some(h) = self.hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

/// WebView2 프로세스에 창이 생기거나 보이기 시작하면 바로 불린다(우리 스레드에서).
/// 기다리던 DevTools 창이면 화면에 제대로 보이기 전에 패널 자리로 붙인다.
extern "system" fn devtools_event(_: HWINEVENTHOOK, _ev: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW.0 || id_child != 0 || !window_text(hwnd).starts_with("DevTools") {
        return;
    }
    with_state(|s| {
        for w in &mut s.wins {
            if let Some(wait) = &w.dev_wait
                && !wait.before.contains(&hwnd)
                && let Some(i) = w.idx(wait.tab)
            {
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                }
                if pid == wait.pid {
                    w.dev_wait = None;
                    w.attach_devtools(i, hwnd);
                    return;
                }
            }
        }
    });
}

struct State {
    sh: Shared,
    wins: Vec<Win>,
    drag: Option<Drag>,
    last_active: Option<HWND>, // 마지막으로 활성화된 창 (밖에서 넘어온 주소를 여기에 연다)
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static INBOX_ENV: RefCell<Option<Result<ICoreWebView2Environment>>> = const { RefCell::new(None) };
    static INBOX_CTRL: RefCell<Vec<(usize, Result<ICoreWebView2Controller>)>> = const { RefCell::new(Vec::new()) };
    static INBOX_NEWWIN: RefCell<Vec<(NewWin, bool)>> = const { RefCell::new(Vec::new()) };
    static INBOX_FAV: RefCell<Vec<(usize, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
    static INBOX_OPEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static ADDR_BRUSH: Cell<HBRUSH> = const { Cell::new(HBRUSH(std::ptr::null_mut())) };
}

/// 앱 상태를 빌린다. 이미 빌려져 있으면(재진입) None.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// hwnd 창 상태를 빌린다.
fn with_win<R>(hwnd: HWND, f: impl FnOnce(&mut Shared, &mut Win) -> R) -> Option<R> {
    with_state(|s| {
        let w = s.wins.iter_mut().find(|w| w.hwnd == hwnd)?;
        Some(f(&mut s.sh, w))
    })
    .flatten()
}

/// LITE_TRACE=1이면 시작 구간 시간을 data_dir/trace.log에 남긴다.
fn trace(what: &str) {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    let t0 = *T0.get_or_init(std::time::Instant::now);
    if std::env::var_os("LITE_TRACE").is_none() {
        return;
    }
    use std::io::Write;
    let _ = std::fs::create_dir_all(data_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("trace.log")) {
        let _ = writeln!(f, "{:>6} ms  {what}", t0.elapsed().as_millis());
    }
}

fn post(hwnd: HWND, msg: u32, w: usize, l: isize) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(w), LPARAM(l));
    }
}

fn read_wstr(f: impl FnOnce(*mut PWSTR) -> Result<()>) -> String {
    let mut p = PWSTR::null();
    if f(&mut p).is_ok() { take_pwstr(p) } else { String::new() }
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(hwnd);
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

fn client_rect(hwnd: HWND) -> RECT {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    rc
}

fn to_client(hwnd: HWND, p: POINT) -> POINT {
    let mut p = p;
    unsafe {
        let _ = ScreenToClient(hwnd, &mut p);
    }
    p
}

fn to_screen(hwnd: HWND, p: POINT) -> POINT {
    let mut p = p;
    unsafe {
        let _ = ClientToScreen(hwnd, &mut p);
    }
    p
}

/// DevTools 창을 parent의 자식 창으로 넣는다 (다른 프로세스의 창이지만 SetParent로 옮길 수 있다).
fn adopt_devtools(dt: HWND, parent: HWND) {
    unsafe {
        let st = GetWindowLongW(dt, GWL_STYLE) as u32;
        let child = (st & !(WS_POPUP.0 | WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_SYSMENU.0)) | WS_CHILD.0;
        SetWindowLongW(dt, GWL_STYLE, child as i32);
        let _ = SetParent(dt, Some(parent));
    }
}

/// 자리 창 안에서 DevTools 창을 얼마나 바깥으로 밀어야 내용만 보이는지 (위 = 제목 표시줄, 나머지 = 테두리).
fn devtools_inset(dt: HWND) -> RECT {
    let dpi = unsafe { GetDpiForWindow(dt) }.max(96) as i32;
    let b = DEVTOOLS_BORDER * dpi / 96;
    RECT { left: b, top: DEVTOOLS_CAPTION * dpi / 96, right: b, bottom: b }
}

/// 이 WebView2 브라우저 프로세스가 띄운 DevTools 창들.
fn devtools_windows(wv: &ICoreWebView2) -> Vec<HWND> {
    let mut pid = 0u32;
    unsafe {
        let _ = wv.BrowserProcessId(&mut pid);
    }
    struct Find {
        pid: u32,
        out: Vec<HWND>,
    }
    extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let f = &mut *(l.0 as *mut Find);
            let mut p = 0u32;
            GetWindowThreadProcessId(h, Some(&mut p));
            if p == f.pid && window_text(h).starts_with("DevTools") {
                f.out.push(h);
            }
        }
        TRUE
    }
    let mut f = Find { pid, out: Vec::new() };
    if pid != 0 {
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize));
        }
    }
    f.out
}

fn shift_x(r: RECT, dx: i32) -> RECT {
    RECT { left: r.left + dx, right: r.right + dx, ..r }
}

fn in_rect(r: &RECT, p: POINT) -> bool {
    unsafe { PtInRect(r, p).as_bool() }
}

fn is_zoomed(hwnd: HWND) -> bool {
    unsafe { IsZoomed(hwnd).as_bool() }
}

// ── 단축키 ─────────────────────────────────────────────
fn shortcut(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<u16> {
    let k = VIRTUAL_KEY(vk);
    let ch = |c: u8| vk == c as u16;
    match (ctrl, shift, alt) {
        (true, false, false) => {
            if ch(b'T') { Some(CMD_NEWTAB) }
            else if ch(b'N') { Some(CMD_NEWWIN) }
            else if ch(b'W') || k == VK_F4 { Some(CMD_CLOSE_TAB) }
            else if k == VK_TAB || k == VK_NEXT { Some(CMD_NEXT) }
            else if k == VK_PRIOR { Some(CMD_PREV) }
            else if ch(b'L') { Some(CMD_FOCUS_ADDR) }
            else if ch(b'D') { Some(CMD_STAR) }
            else if ch(b'R') { Some(CMD_RELOAD) }
            else if (b'1' as u16..=b'9' as u16).contains(&vk) { Some(CMD_SELECT + (vk - b'1' as u16)) }
            else { None }
        }
        (true, true, false) => {
            if ch(b'T') { Some(CMD_REOPEN) }
            else if ch(b'B') { Some(CMD_TOGGLE_BAR) }
            else if ch(b'I') { Some(CMD_DEVTOOLS) }
            else if k == VK_TAB { Some(CMD_PREV) }
            else { None }
        }
        (false, false, true) => {
            if k == VK_LEFT { Some(CMD_BACK) }
            else if k == VK_RIGHT { Some(CMD_FWD) }
            else if ch(b'D') { Some(CMD_FOCUS_ADDR) }
            else { None }
        }
        (false, false, false) => {
            if k == VK_F5 { Some(CMD_RELOAD) }
            else if k == VK_F6 { Some(CMD_FOCUS_ADDR) }
            else if k == VK_F11 { Some(CMD_FULLSCREEN) }
            else if k == VK_F12 { Some(CMD_DEVTOOLS) }
            else if k == VK_BROWSER_BACK { Some(CMD_BACK) }
            else if k == VK_BROWSER_FORWARD { Some(CMD_FWD) }
            else { None }
        }
        _ => None,
    }
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

fn async_key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 }
}

// ── WebView2 ───────────────────────────────────────────
fn start_controller(env: &ICoreWebView2Environment, parent: HWND, router: HWND, id: usize) {
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, c| {
        let r = hr.and_then(|_| c.ok_or_else(|| Error::from(E_POINTER)));
        INBOX_CTRL.with(|q| q.borrow_mut().push((id, r)));
        post(router, WM_CTRL_CREATED, 0, 0);
        Ok(())
    }));
    unsafe {
        if let Err(e) = env.CreateCoreWebView2Controller(parent, &handler) {
            INBOX_CTRL.with(|q| q.borrow_mut().push((id, Err(e))));
            post(router, WM_CTRL_CREATED, 0, 0);
        }
    }
}

// ── 창 ─────────────────────────────────────────────────
impl Win {
    fn new(hwnd: HWND, edit: HWND, dev_host: HWND, bar: bool) -> Win {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let mut w = Win {
            hwnd, edit, tabs: Vec::new(), active: 0, dpi, fonts: Fonts::new(dpi), edit_h: 20,
            hover: Hit::None, pressed: Hit::None, tracking: false, nc_tracking: false,
            fullscreen: None, focus_edit: false, activated: true, drag_left: None, bar, bar_w: Vec::new(),
            dev_w: 0, dev_wait: None, dev_placed: Cell::new(None), dev_host,
        };
        w.set_dpi(dpi);
        w.dev_w = w.s(480);
        w
    }

    fn s(&self, v: i32) -> i32 {
        v * self.dpi as i32 / 96
    }

    fn idx(&self, id: usize) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn cur(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn geom(&self) -> Geom {
        let rc = client_rect(self.hwnd);
        let (w, h) = (rc.right, rc.bottom);
        if self.fullscreen.is_some() {
            return Geom { content: rc, ..Default::default() };
        }
        let s = |v| self.s(v);
        let zoomed = is_zoomed(self.hwnd);
        // 최대화하면 위쪽 여백(창을 잡거나 크기를 바꿀 곳)을 줄인다
        let strip_h = if zoomed { s(34) } else { s(40) };

        // 창 버튼 (최소화·최대화·닫기)
        let cap_w = s(46);
        let close = RECT { left: w - cap_w, top: 0, right: w, bottom: s(32).min(strip_h) };
        let max = shift_x(close, -cap_w);
        let min = shift_x(max, -cap_w);

        // 탭: 새 탭 버튼과, 창을 잡고 끌 빈 곳을 남긴다
        let tab_x0 = s(8);
        let (top, bottom) = (strip_h - s(32), strip_h);
        let mid = (top + bottom) / 2;
        let n = self.tabs.len().max(1) as i32;
        let avail = min.left - tab_x0 - s(36) - s(40);
        let tab_w = (avail / n).clamp(s(28), s(240));
        let mut tabs = Vec::with_capacity(self.tabs.len());
        let mut closes = Vec::with_capacity(self.tabs.len());
        for i in 0..self.tabs.len() as i32 {
            let left = tab_x0 + i * tab_w;
            let r = RECT { left, top, right: left + tab_w, bottom };
            closes.push(RECT { left: r.right - s(30), top: mid - s(10), right: r.right - s(10), bottom: mid + s(10) });
            tabs.push(r);
        }
        let nx = (tab_x0 + self.tabs.len() as i32 * tab_w + s(6)).min(min.left - s(40));
        let newtab = RECT { left: nx, top: mid - s(14), right: nx + s(28), bottom: mid + s(14) };

        // 툴바
        let tool_h = s(42);
        let cy = strip_h + tool_h / 2;
        let b = s(34);
        let btn = |x: i32| RECT { left: x, top: cy - b / 2, right: x + b, bottom: cy - b / 2 + b };
        let back = btn(s(8));
        let fwd = btn(back.right + s(2));
        let reload = btn(fwd.right + s(2));
        let bm = btn(w - s(8) - b);
        let addr = RECT { left: reload.right + s(10), top: cy - s(17), right: (bm.left - s(8)).max(reload.right + s(60)), bottom: cy + s(17) };
        let star = RECT { left: addr.right - s(34), top: cy - s(15), right: addr.right - s(4), bottom: cy + s(15) };
        let et = cy - self.edit_h / 2;
        let edit = RECT { left: addr.left + s(16), top: et, right: (star.left - s(4)).max(addr.left + s(17)), bottom: et + self.edit_h };

        // 즐겨찾기 바
        let bar_top = strip_h + tool_h;
        let bar_h = if self.bar { s(34) } else { 0 };
        let bar_row = RECT { left: 0, top: bar_top, right: w, bottom: bar_top + bar_h };
        let mut bar = Vec::new();
        let mut more = None;
        if self.bar {
            let (it, ib) = (bar_top + s(3), bar_top + bar_h - s(3));
            let gap = s(2);
            let limit = w - s(8);
            let total: i32 = self.bar_w.iter().sum::<i32>() + gap * (self.bar_w.len() as i32 - 1).max(0);
            let lim = if s(8) + total <= limit { limit } else { limit - s(32) };
            let mut x = s(8);
            for &bw in &self.bar_w {
                if x + bw > lim {
                    break;
                }
                bar.push(RECT { left: x, top: it, right: x + bw, bottom: ib });
                x += bw + gap;
            }
            if bar.len() < self.bar_w.len() {
                more = Some(RECT { left: limit - s(28), top: it, right: limit, bottom: ib });
            }
        }

        let chrome_h = bar_top + bar_h + 1;
        let mut content = RECT { left: 0, top: chrome_h, right: w, bottom: h.max(chrome_h) };
        // 활성 탭에 DevTools가 붙어 있으면 오른쪽을 내준다
        let (mut devpanel, mut devsplit) = (None, None);
        if self.cur().is_some_and(|t| t.devtools.is_some()) {
            let dw = self.dev_w.clamp(s(240), (w - s(240)).max(s(240)));
            content.right = (w - dw).max(0);
            let split = RECT { left: content.right, right: content.right + s(4), ..content };
            devpanel = Some(RECT { left: split.right, right: w.max(split.right), ..content });
            devsplit = Some(split);
        }
        Geom {
            strip_h, chrome_h, tab_x0, tab_w, tabs, closes, newtab, min, max, close,
            back, fwd, reload, addr, star, bm, edit, bar_row, bar, more, content, devpanel, devsplit,
        }
    }

    fn close_visible(&self, g: &Geom, i: usize) -> bool {
        i == self.active || g.tab_w >= self.s(96)
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let g = self.geom();
        let p = POINT { x, y };
        for (r, h) in [(&g.min, Hit::Min), (&g.max, Hit::Max), (&g.close, Hit::Close)] {
            if in_rect(r, p) {
                return h;
            }
        }
        for i in 0..g.tabs.len() {
            if self.close_visible(&g, i) && in_rect(&g.closes[i], p) {
                return Hit::TabClose(i);
            }
            if in_rect(&g.tabs[i], p) {
                return Hit::Tab(i);
            }
        }
        for (r, h) in [
            (&g.newtab, Hit::NewTab), (&g.back, Hit::Back), (&g.fwd, Hit::Fwd),
            (&g.reload, Hit::Reload), (&g.star, Hit::Star), (&g.bm, Hit::BmMenu),
        ] {
            if in_rect(r, p) {
                return h;
            }
        }
        if let Some(i) = g.bar.iter().position(|r| in_rect(r, p)) {
            return Hit::Bar(i);
        }
        if g.more.is_some_and(|r| in_rect(&r, p)) {
            return Hit::BarMore;
        }
        if g.devsplit.is_some_and(|r| in_rect(&r, p)) {
            return Hit::DevSplit;
        }
        Hit::None
    }

    fn invalidate_chrome(&self) {
        let g = self.geom();
        let mut rc = client_rect(self.hwnd);
        rc.bottom = g.chrome_h;
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), Some(&rc), false);
        }
    }

    fn relayout(&mut self) {
        let g = self.geom();
        unsafe {
            if self.fullscreen.is_some() {
                let _ = ShowWindow(self.edit, SW_HIDE);
            } else {
                let e = g.edit;
                let _ = MoveWindow(self.edit, e.left, e.top, e.right - e.left, e.bottom - e.top, true);
                let _ = ShowWindow(self.edit, SW_SHOWNA);
            }
            for t in &self.tabs {
                if let Some(c) = &t.ctrl {
                    let _ = c.SetBounds(g.content);
                }
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        self.place_devtools();
    }

    /// 활성 탭의 DevTools를 오른쪽 자리에 맞추고, 다른 탭 것은 숨긴다.
    /// 다른 프로세스의 창이라 기다리지 않도록 비동기로 옮긴다.
    fn place_devtools(&self) {
        let panel = self.geom().devpanel.filter(|_| self.fullscreen.is_none());
        unsafe {
            match panel {
                Some(r) => {
                    let _ = SetWindowPos(self.dev_host, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                }
                None => {
                    let _ = ShowWindow(self.dev_host, SW_HIDE);
                }
            }
        }
        for (i, t) in self.tabs.iter().enumerate() {
            let Some(dt) = t.devtools else { continue };
            unsafe {
                match panel {
                    Some(r) if i == self.active => {
                        // DevTools 창은 제목 표시줄을 직접 그려서 뗄 수 없다. 자리 창 안에서 제목 표시줄·테두리만큼
                        // 바깥으로 크게 놓으면, 자식 창은 부모 밖으로 그려지지 않으니 내용 부분만 보인다.
                        let ins = devtools_inset(dt);
                        let (pw, ph) = (r.right - r.left, r.bottom - r.top);
                        let a = to_screen(self.dev_host, POINT { x: -ins.left, y: -ins.top });
                        let (ww, wh) = (pw + ins.left + ins.right, ph + ins.top + ins.bottom);
                        self.dev_placed.set(Some(RECT { left: a.x, top: a.y, right: a.x + ww, bottom: a.y + wh }));
                        let _ = SetWindowPos(dt, None, -ins.left, -ins.top, ww, wh,
                            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS);
                    }
                    _ => {
                        let _ = ShowWindowAsync(dt, SW_HIDE);
                    }
                }
            }
        }
    }

    /// 지금 붙어 있는 DevTools 창이 아직 살아 있는지, 사용자가 너비를 바꿨는지 본다.
    fn check_devtools(&mut self) {
        let mut changed = false;
        for t in &mut self.tabs {
            if let Some(dt) = t.devtools
                && !unsafe { IsWindow(Some(dt)).as_bool() }
            {
                t.devtools = None;
                changed = true;
            }
        }
        // 놓은 자리에서 어긋나 있으면(아직 옮기는 중이거나 무언가 옮겼으면) 자리로 되돌린다.
        if let (Some(dt), Some(p)) = (self.cur().and_then(|t| t.devtools), self.dev_placed.get())
            && !async_key_down(VK_LBUTTON)
        {
            let mut wr = RECT::default();
            unsafe {
                let _ = GetWindowRect(dt, &mut wr);
            }
            if !changed && wr != p {
                self.place_devtools(); // 페이지 배치는 그대로, DevTools 창만 다시 놓는다
            }
        }
        if changed {
            self.relayout();
        }
    }

    fn has_devtools(&self) -> bool {
        self.dev_wait.is_some() || self.tabs.iter().any(|t| t.devtools.is_some())
    }

    /// F12: 열려 있으면 닫고, 아니면 연다.
    fn toggle_devtools(&mut self) {
        let Some(t) = self.cur() else { return };
        if let Some(dt) = t.devtools {
            post(dt, WM_CLOSE, 0, 0);
            self.tabs[self.active].devtools = None;
            self.relayout();
            return;
        }
        let Some(wv) = t.wv.clone() else { return };
        let mut pid = 0u32;
        unsafe {
            let _ = wv.BrowserProcessId(&mut pid);
        }
        let hook = unsafe { SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW, None, Some(devtools_event), pid, 0, WINEVENT_OUTOFCONTEXT) };
        let hook = (!hook.is_invalid()).then_some(hook);
        self.dev_wait = Some(DevWait { tab: t.id, pid, before: devtools_windows(&wv), ticks: 0, hook });
        unsafe {
            let _ = wv.OpenDevToolsWindow();
            SetTimer(Some(self.hwnd), TIMER_DEVTOOLS, 150, None);
        }
    }

    /// DevTools 창을 i번 탭에 붙인다: 패널 자리 창의 자식으로 넣는다.
    fn attach_devtools(&mut self, i: usize, dt: HWND) {
        adopt_devtools(dt, self.dev_host);
        self.tabs[i].devtools = Some(dt);
        if i != self.active {
            self.activate(i);
        }
        self.relayout();
    }

    /// 타이머: 기다리던 DevTools 창을 찾아 붙이고(알림을 놓쳤을 때), 붙은 창들을 살핀다.
    fn devtools_tick(&mut self) {
        if let Some(mut wait) = self.dev_wait.take() {
            wait.ticks += 1;
            let i = self.idx(wait.tab);
            let found = i.and_then(|i| self.tabs[i].wv.clone()).and_then(|wv| {
                devtools_windows(&wv).into_iter().find(|h| !wait.before.contains(h))
            });
            match (i, found) {
                (Some(i), Some(dt)) => {
                    drop(wait);
                    self.attach_devtools(i, dt);
                }
                (Some(_), None) if wait.ticks < 40 => self.dev_wait = Some(wait),
                _ => {}
            }
        }
        self.check_devtools();
        if !self.has_devtools() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_DEVTOOLS);
            }
        }
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
        self.fonts = Fonts::new(dpi);
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let old = SelectObject(dc, self.fonts.addr.into());
            let mut tm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(dc, &mut tm);
            SelectObject(dc, old);
            ReleaseDC(Some(self.hwnd), dc);
            self.edit_h = tm.tmHeight + self.s(2);
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(self.fonts.addr.0 as usize)), Some(LPARAM(1)));
        }
    }

    /// 즐겨찾기 바 항목 너비를 잰다. 즐겨찾기나 DPI가 바뀌면 다시 부른다.
    fn measure_bar(&mut self, list: &[Node]) {
        let s = |v| self.s(v);
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let old = SelectObject(dc, self.fonts.ui.into());
            self.bar_w = list
                .iter()
                .map(|n| {
                    let t: Vec<u16> = n.label().encode_utf16().collect();
                    let mut sz = SIZE::default();
                    let _ = GetTextExtentPoint32W(dc, &t, &mut sz);
                    let tw = sz.cx.min(s(150));
                    if tw == 0 { s(8) + s(16) + s(8) } else { s(8) + s(16) + s(6) + tw + s(10) }
                })
                .collect();
            SelectObject(dc, old);
            ReleaseDC(Some(self.hwnd), dc);
        }
    }

    // ── 탭 ──
    fn create_tab(&mut self, sh: &mut Shared, url: Option<String>, newwin: Option<NewWin>, at: usize, activate: bool) {
        let id = sh.next_tab;
        sh.next_tab += 1;
        let tab = Tab {
            id,
            ctrl: None,
            wv: None,
            title: String::new(),
            url: url.clone().unwrap_or_default(),
            loading: url.is_some() || newwin.is_some(),
            can_back: false,
            can_fwd: false,
            pending_url: url,
            pending_new: newwin,
            fav: None,
            devtools: None,
        };
        self.put_tab(tab, at, activate);
        if let Some(env) = &sh.env {
            start_controller(env, self.hwnd, sh.router, id);
        }
    }

    /// 탭을 at 자리에 넣는다. 다른 창에서 온 탭이면 WebView를 이 창 밑으로 옮긴다.
    fn put_tab(&mut self, tab: Tab, at: usize, activate: bool) {
        let at = at.min(self.tabs.len());
        unsafe {
            if let Some(c) = &tab.ctrl {
                let _ = c.SetIsVisible(false);
                let _ = c.SetParentWindow(self.hwnd);
                let _ = c.SetBounds(self.geom().content);
            }
        }
        if let Some(dt) = tab.devtools {
            adopt_devtools(dt, self.dev_host);
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_DEVTOOLS, 150, None);
            }
        }
        self.tabs.insert(at, tab);
        if self.tabs.len() == 1 {
            self.active = 0;
        } else if at <= self.active {
            self.active += 1;
        }
        if activate {
            self.active = at;
            self.on_active_changed();
        } else {
            self.invalidate_chrome();
        }
    }

    /// 탭을 빼낸다(닫지 않음). 남은 탭 중 하나를 활성으로 만든다.
    fn take_tab(&mut self, i: usize) -> Tab {
        let tab = self.tabs.remove(i);
        if self.tabs.is_empty() {
            self.active = 0;
        } else if i < self.active {
            self.active -= 1;
            self.invalidate_chrome();
        } else if i == self.active {
            self.active = i.min(self.tabs.len() - 1);
            self.on_active_changed();
        } else {
            self.invalidate_chrome();
        }
        tab
    }

    fn setup_tab(&mut self, router: HWND, i: usize, c: ICoreWebView2Controller) -> Result<()> {
        let id = self.tabs[i].id;
        let ev = move |kind: isize| move || post(router, WM_TAB_EVENT, id, kind);
        unsafe {
            // 만드는 사이에 탭이 다른 창으로 옮겨졌을 수 있다
            c.SetParentWindow(self.hwnd)?;
            let wv = c.CoreWebView2()?;
            let mut tok = 0i64;
            let f = ev(EV_TITLE);
            wv.add_DocumentTitleChanged(&DocumentTitleChangedEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok)?;
            let f = ev(EV_SOURCE);
            wv.add_SourceChanged(&SourceChangedEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok)?;
            let f = ev(EV_HISTORY);
            wv.add_HistoryChanged(&HistoryChangedEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok)?;
            let f = ev(EV_NAV_START);
            wv.add_NavigationStarting(&NavigationStartingEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok)?;
            let f = ev(EV_NAV_DONE);
            wv.add_NavigationCompleted(&NavigationCompletedEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok)?;
            let f = ev(EV_CLOSE);
            wv.add_WindowCloseRequested(&WindowCloseRequestedEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok)?;
            let f = ev(EV_FULLSCREEN);
            wv.add_ContainsFullScreenElementChanged(&ContainsFullScreenElementChangedEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok)?;
            // 사이트 아이콘 (WebView2 런타임이 오래돼 없으면 그냥 아이콘 없이 간다)
            if let Ok(wv15) = wv.cast::<ICoreWebView2_15>() {
                let f = ev(EV_FAVICON);
                let _ = wv15.add_FaviconChanged(&FaviconChangedEventHandler::create(Box::new(move |_, _| { f(); Ok(()) })), &mut tok);
            }

            // 새 창 요청(target=_blank, window.open) → 새 탭. 지연(deferral)을 걸어 두고
            // 탭의 WebView가 만들어지면 그것을 NewWindow로 넘긴다(opener 관계 유지 → 로그인 팝업 동작).
            wv.add_NewWindowRequested(&NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let def = args.GetDeferral()?;
                    let activate = !async_key_down(VK_CONTROL);
                    INBOX_NEWWIN.with(|q| q.borrow_mut().push(((args, def), activate)));
                    post(router, WM_NEW_WINDOW, id, 0);
                }
                Ok(())
            })), &mut tok)?;

            // 웹 페이지에 포커스가 있을 때의 단축키
            c.add_AcceleratorKeyPressed(&AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                args.KeyEventKind(&mut kind)?;
                let sys = kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && !sys {
                    return Ok(());
                }
                let mut vk = 0u32;
                args.VirtualKey(&mut vk)?;
                let ctrl = async_key_down(VK_CONTROL);
                let shift = async_key_down(VK_SHIFT);
                let alt = sys || async_key_down(VK_MENU);
                if let Some(cmd) = shortcut(vk as u16, ctrl, shift, alt) {
                    args.SetHandled(true)?;
                    post(router, WM_TAB_CMD, id, cmd as isize);
                }
                Ok(())
            })), &mut tok)?;

            let _ = c.SetBounds(self.geom().content);
            let _ = c.SetIsVisible(false);
            let tab = &mut self.tabs[i];
            if let Some((args, def)) = tab.pending_new.take() {
                let r = args.SetNewWindow(&wv);
                let _ = def.Complete();
                r?;
            } else if let Some(u) = tab.pending_url.take() {
                wv.Navigate(&HSTRING::from(u))?;
            }
            tab.ctrl = Some(c.clone());
            tab.wv = Some(wv);
            if i == self.active && GetFocus() != self.edit {
                let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
        Ok(())
    }

    fn show_active(&self) {
        let content = self.geom().content;
        unsafe {
            if let Some(c) = self.cur().and_then(|t| t.ctrl.as_ref()) {
                let _ = c.SetBounds(content);
                let _ = c.SetIsVisible(true);
            }
            for (j, t) in self.tabs.iter().enumerate() {
                if j != self.active
                    && let Some(c) = &t.ctrl
                {
                    let _ = c.SetIsVisible(false);
                }
            }
        }
    }

    /// 빈 탭이면 주소창, 아니면 페이지에 포커스.
    fn focus_content(&self) {
        let Some(t) = self.cur() else { return };
        unsafe {
            if url::display(&t.url).is_empty() && t.pending_new.is_none() {
                self.focus_address();
            } else if let Some(c) = &t.ctrl {
                let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
    }

    fn on_active_changed(&mut self) {
        // DevTools가 붙은 탭과 아닌 탭은 페이지 폭이 달라서 전체 배치를 다시 한다
        if self.has_devtools() {
            self.relayout();
        }
        self.show_active();
        self.sync_edit(true);
        self.update_title();
        self.focus_content();
        self.invalidate_chrome();
    }

    fn activate(&mut self, i: usize) {
        if i < self.tabs.len() && i != self.active {
            self.active = i;
            self.on_active_changed();
        }
    }

    fn close_tab(&mut self, sh: &mut Shared, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let tab = self.take_tab(i);
        if !url::display(&tab.url).is_empty() {
            sh.closed.push(tab.url.clone());
            if sh.closed.len() > 30 {
                sh.closed.remove(0);
            }
        }
        dispose(tab);
        if self.tabs.is_empty() {
            post(self.hwnd, WM_CLOSE, 0, 0);
        }
    }

    fn on_tab_event(&mut self, sh: &mut Shared, i: usize, ev: isize) -> Option<bool> {
        let active = i == self.active;
        let wv = self.tabs[i].wv.clone()?;
        unsafe {
            match ev {
                EV_TITLE => {
                    self.tabs[i].title = read_wstr(|p| wv.DocumentTitle(p));
                    if active {
                        self.update_title();
                    }
                }
                EV_SOURCE => {
                    let t = &mut self.tabs[i];
                    t.url = read_wstr(|p| wv.Source(p));
                    // 다른 사이트로 넘어가면 저장해 둔 그 사이트 아이콘으로 (없으면 비움)
                    let k = favicon::key(&t.url);
                    if k != t.fav {
                        t.fav = k.filter(|k| sh.favicons.has(k));
                    }
                    if active {
                        self.sync_edit(false);
                    }
                }
                EV_HISTORY | EV_NAV_START | EV_NAV_DONE => {
                    let t = &mut self.tabs[i];
                    if ev == EV_NAV_START {
                        trace("navigation starting");
                        t.loading = true;
                    } else if ev == EV_NAV_DONE {
                        trace("navigation completed");
                        t.loading = false;
                    }
                    let mut b = BOOL(0);
                    let _ = wv.CanGoBack(&mut b);
                    t.can_back = b.as_bool();
                    let mut b = BOOL(0);
                    let _ = wv.CanGoForward(&mut b);
                    t.can_fwd = b.as_bool();
                }
                EV_CLOSE => {
                    self.close_tab(sh, i);
                    return None;
                }
                EV_FAVICON => {
                    let Ok(wv15) = wv.cast::<ICoreWebView2_15>() else { return None };
                    if read_wstr(|p| wv15.FaviconUri(p)).is_empty() {
                        self.tabs[i].fav = None;
                    } else {
                        let (id, router) = (self.tabs[i].id, sh.router);
                        let h = GetFaviconCompletedHandler::create(Box::new(move |hr, s| {
                            if let (Ok(()), Some(s)) = (hr, s)
                                && let Ok(png) = favicon::read_stream(&s)
                            {
                                INBOX_FAV.with(|q| q.borrow_mut().push((id, png)));
                                post(router, WM_FAVICON, 0, 0);
                            }
                            Ok(())
                        }));
                        let _ = wv15.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &h);
                    }
                }
                EV_FULLSCREEN => {
                    let mut b = BOOL(0);
                    let _ = wv.ContainsFullScreenElement(&mut b);
                    return active.then_some(b.as_bool());
                }
                _ => {}
            }
        }
        self.invalidate_chrome();
        None
    }

    // ── 주소창 ──
    fn sync_edit(&self, force: bool) {
        unsafe {
            // 사용자가 주소창을 고치는 중이면 덮어쓰지 않는다(수정 플래그는 SetWindowText 때 지워진다)
            if !force && GetFocus() == self.edit && SendMessageW(self.edit, EM_GETMODIFY, None, None).0 != 0 {
                return;
            }
            let text = self.cur().map_or("", |t| url::display(&t.url));
            let _ = SetWindowTextW(self.edit, &HSTRING::from(text));
        }
    }

    fn focus_address(&self) {
        unsafe {
            let _ = SetFocus(Some(self.edit));
            SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    fn update_title(&self) {
        let title = match self.cur() {
            Some(t) if !url::display(&t.url).is_empty() => format!("{} - {APP_NAME}", t.label()),
            _ => APP_NAME.to_string(),
        };
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        }
    }

    fn navigate_active(&mut self, u: String) {
        let Some(t) = self.tabs.get_mut(self.active) else { return };
        t.url = u.clone();
        t.loading = true;
        match &t.wv {
            Some(wv) => unsafe {
                let _ = wv.Navigate(&HSTRING::from(u));
            },
            None => t.pending_url = Some(u),
        }
        unsafe {
            if let Some(c) = &t.ctrl {
                let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
        }
        self.sync_edit(true);
        self.invalidate_chrome();
    }

    /// new_tab이면 현재 탭 오른쪽에 뒤로(활성화하지 않고) 연다.
    fn open_url(&mut self, sh: &mut Shared, u: String, new_tab: bool) {
        if new_tab {
            let at = self.active + 1;
            self.create_tab(sh, Some(u), None, at, false);
        } else {
            self.navigate_active(u);
        }
    }

    // ── 명령 ──
    fn command(&mut self, sh: &mut Shared, id: u16) {
        let wv = self.cur().and_then(|t| t.wv.clone());
        unsafe {
            match id {
                CMD_BACK => { if let Some(w) = wv { let _ = w.GoBack(); } }
                CMD_FWD => { if let Some(w) = wv { let _ = w.GoForward(); } }
                CMD_RELOAD => {
                    if let Some(w) = wv {
                        if self.cur().is_some_and(|t| t.loading) { let _ = w.Stop(); } else { let _ = w.Reload(); }
                    }
                }
                CMD_NEWTAB => {
                    let n = self.tabs.len();
                    self.create_tab(sh, None, None, n, true);
                }
                CMD_CLOSE_TAB => self.close_tab(sh, self.active),
                CMD_REOPEN => {
                    if let Some(u) = sh.closed.pop() {
                        let at = self.active + 1;
                        self.create_tab(sh, Some(u), None, at, true);
                    }
                }
                CMD_NEXT if !self.tabs.is_empty() => self.activate((self.active + 1) % self.tabs.len()),
                CMD_PREV if !self.tabs.is_empty() => self.activate((self.active + self.tabs.len() - 1) % self.tabs.len()),
                CMD_FOCUS_ADDR => self.focus_address(),
                CMD_DEVTOOLS => self.toggle_devtools(),
                CMD_GO => {
                    if let Some(u) = url::resolve(&window_text(self.edit)) {
                        SendMessageW(self.edit, EM_SETMODIFY, Some(WPARAM(0)), None);
                        self.navigate_active(u);
                    }
                }
                CMD_ESC => {
                    self.sync_edit(true);
                    SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                }
                _ if (CMD_SELECT..=CMD_SELECT + 8).contains(&id) => {
                    let n = (id - CMD_SELECT) as usize;
                    let i = if n == 8 { self.tabs.len().saturating_sub(1) } else { n };
                    self.activate(i);
                }
                _ => {}
            }
        }
    }

    // ── 그리기 ──
    fn paint(&self, sh: &Shared, hdc: HDC) {
        let g = self.geom();
        let rc = client_rect(self.hwnd);
        unsafe {
            fill(hdc, &g.content, C_WHITE); // WebView가 아직 없을 때 보이는 영역
            if let Some(r) = g.devsplit {
                fill(hdc, &r, if matches!(self.hover, Hit::DevSplit) || self.pressed == Hit::DevSplit { C_SEP } else { C_LINE });
            }
            if g.chrome_h == 0 || rc.right <= 0 {
                return;
            }
            let w = rc.right;
            let mdc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, g.chrome_h);
            let old_bmp = SelectObject(mdc, bmp.into());
            SetBkMode(mdc, TRANSPARENT);

            // 탭 줄. 끌고 있는 탭은 맨 위에 커서를 따라 그린다.
            fill(mdc, &RECT { left: 0, top: 0, right: w, bottom: g.strip_h }, if self.activated { C_STRIP } else { C_STRIP_INACTIVE });
            for i in 0..self.tabs.len() {
                if !(self.drag_left.is_some() && i == self.active) {
                    self.paint_tab(mdc, sh, &g, i, 0);
                }
            }
            if let (Some(x), Some(r)) = (self.drag_left, g.tabs.get(self.active)) {
                self.paint_tab(mdc, sh, &g, self.active, x - r.left);
            }
            self.button(mdc, &g.newtab, G_ADD, Hit::NewTab, true, C_STRIP_BTN_HOVER, C_ICON);
            self.caption_button(mdc, &g.min, G_MIN, Hit::Min);
            self.caption_button(mdc, &g.max, if is_zoomed(self.hwnd) { G_RESTORE } else { G_MAX }, Hit::Max);
            self.caption_button(mdc, &g.close, G_CLOSE, Hit::Close);

            // 툴바 (+ 즐겨찾기 바)
            fill(mdc, &RECT { left: 0, top: g.strip_h, right: w, bottom: g.chrome_h - 1 }, C_WHITE);
            fill(mdc, &RECT { left: 0, top: g.chrome_h - 1, right: w, bottom: g.chrome_h }, C_LINE);
            let t = self.cur();
            self.button(mdc, &g.back, G_BACK, Hit::Back, t.is_some_and(|t| t.can_back), C_BTN_HOVER, C_ICON);
            self.button(mdc, &g.fwd, G_FWD, Hit::Fwd, t.is_some_and(|t| t.can_fwd), C_BTN_HOVER, C_ICON);
            let loading = t.is_some_and(|t| t.loading);
            self.button(mdc, &g.reload, if loading { G_STOP } else { G_RELOAD }, Hit::Reload, t.is_some_and(|t| t.wv.is_some()), C_BTN_HOVER, C_ICON);
            round(mdc, &g.addr, C_ADDR, g.addr.bottom - g.addr.top);
            let marked = t.is_some_and(|t| bookmarks::contains(&sh.bookmarks, url::display(&t.url)));
            let has_url = t.is_some_and(|t| !url::display(&t.url).is_empty());
            self.button(mdc, &g.star, if marked { G_STAR_FILL } else { G_STAR }, Hit::Star, has_url, C_BTN_PRESS, if marked { C_STAR } else { C_ICON });
            self.button(mdc, &g.bm, G_BMLIST, Hit::BmMenu, true, C_BTN_HOVER, C_ICON);
            self.paint_bar(mdc, sh, &g);

            let _ = BitBlt(hdc, 0, 0, w, g.chrome_h, Some(mdc), 0, 0, SRCCOPY);
            SelectObject(mdc, old_bmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mdc);
        }
    }

    fn paint_tab(&self, dc: HDC, sh: &Shared, g: &Geom, i: usize, dx: i32) {
        let s = |v| self.s(v);
        let t = &self.tabs[i];
        let r = shift_x(g.tabs[i], dx);
        let active = i == self.active;
        let dragging = self.drag_left.is_some();
        let hovered = !dragging && matches!(self.hover, Hit::Tab(j) | Hit::TabClose(j) if j == i);
        if active {
            round(dc, &RECT { bottom: r.bottom + s(10), ..r }, C_WHITE, s(8));
        } else if hovered {
            round(dc, &RECT { left: r.left + s(2), top: r.top + s(2), right: r.right - s(2), bottom: r.bottom - s(4) }, C_TAB_HOVER, s(6));
        } else {
            let next_active = i + 1 == self.active;
            let next_hover = !dragging && matches!(self.hover, Hit::Tab(j) | Hit::TabClose(j) if j == i + 1);
            if i + 1 < self.tabs.len() && !next_active && !next_hover {
                fill(dc, &RECT { left: r.right - 1, top: r.top + s(9), right: r.right, bottom: r.bottom - s(9) }, C_SEP);
            }
        }
        let close = self.close_visible(g, i);
        let cr = shift_x(g.closes[i], dx);
        // 아이콘 자리: 불러오는 중이면 ◌, 사이트 아이콘, 아이콘 없는 페이지는 지구본, 빈 탭은 비움
        let icon = RECT { left: r.left + s(12), right: r.left + s(12) + s(16), ..r };
        let fav = t.fav.as_deref().and_then(|k| sh.favicons.get(k, s(16)));
        if t.loading {
            let mut ir = icon;
            text(dc, "◌", &mut ir, self.fonts.ui, C_TEXT_DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        } else if let Some(h) = fav {
            draw_icon(dc, h, &icon, s(16));
        } else if !url::display(&t.url).is_empty() {
            let mut ir = icon;
            text(dc, G_LINK, &mut ir, self.fonts.icon_bar, C_ICON, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
        let mut tr = RECT { left: icon.right + s(8), top: r.top, right: if close { cr.left - s(2) } else { r.right - s(8) }, bottom: r.bottom };
        text(dc, t.label(), &mut tr, self.fonts.ui, if active { C_TEXT } else { C_TEXT_DIM },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        if close {
            if !dragging && self.hover == Hit::TabClose(i) {
                round(dc, &cr, if active { C_BTN_HOVER } else { C_STRIP_BTN_HOVER }, cr.right - cr.left);
            }
            let mut cr2 = cr;
            text(dc, G_CLOSE, &mut cr2, self.fonts.icon_small, C_ICON, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }

    fn paint_bar(&self, dc: HDC, sh: &Shared, g: &Geom) {
        if !self.bar {
            return;
        }
        let s = |v| self.s(v);
        if sh.bookmarks.is_empty() {
            let mut r = RECT { left: g.bar_row.left + s(16), ..g.bar_row };
            text(dc, "즐겨찾기를 추가하려면 주소창의 별(Ctrl+D)을 누르세요. 크롬 즐겨찾기는 오른쪽 메뉴에서 가져올 수 있어요.", &mut r,
                self.fonts.ui, C_TEXT_DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            return;
        }
        for (i, r) in g.bar.iter().enumerate() {
            let Some(n) = sh.bookmarks.get(i) else { break };
            self.flat_button_bg(dc, r, Hit::Bar(i));
            let folder = matches!(n, Node::Folder { .. });
            let mut ir = RECT { left: r.left + s(8), right: r.left + s(8) + s(16), ..*r };
            let fav = match n {
                Node::Link { url, .. } => favicon::key(url).and_then(|k| sh.favicons.get(&k, s(16))),
                Node::Folder { .. } => None,
            };
            match fav {
                Some(h) => draw_icon(dc, h, &ir, s(16)),
                None => text(dc, if folder { G_FOLDER } else { G_LINK }, &mut ir, self.fonts.icon_bar, if folder { C_FOLDER } else { C_ICON },
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE),
            }
            let mut tr = RECT { left: ir.right + s(6), right: r.right - s(8), ..*r };
            text(dc, n.label(), &mut tr, self.fonts.ui, C_TEXT, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        }
        if let Some(r) = g.more {
            self.flat_button_bg(dc, &r, Hit::BarMore);
            let mut rr = r;
            text(dc, G_MORE, &mut rr, self.fonts.icon_small, C_ICON, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
    }

    fn flat_button_bg(&self, dc: HDC, r: &RECT, h: Hit) {
        if self.hover == h || self.pressed == h {
            let bg = if self.pressed == h { C_BTN_PRESS } else { C_BTN_HOVER };
            round(dc, r, bg, self.s(8));
        }
    }

    fn caption_button(&self, dc: HDC, r: &RECT, glyph: &str, h: Hit) {
        let close = h == Hit::Close;
        let hover = self.hover == h;
        let pressed = hover && self.pressed == h;
        if hover {
            let bg = match (close, pressed) {
                (true, true) => C_CLOSE_PRESS,
                (true, false) => C_CLOSE_HOVER,
                (false, true) => C_STRIP_BTN_PRESS,
                (false, false) => C_STRIP_BTN_HOVER,
            };
            fill(dc, r, bg);
        }
        let fg = if close && hover { C_WHITE } else if self.activated { C_TEXT } else { C_TEXT_DIM };
        let mut rr = *r;
        text(dc, glyph, &mut rr, self.fonts.icon_small, fg, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    #[allow(clippy::too_many_arguments)]
    fn button(&self, dc: HDC, r: &RECT, glyph: &str, h: Hit, enabled: bool, hover_bg: COLORREF, fg: COLORREF) {
        if enabled && self.hover == h {
            let bg = if self.pressed == h { C_BTN_PRESS } else { hover_bg };
            round(dc, r, bg, (r.right - r.left).min(r.bottom - r.top));
        }
        let mut rr = *r;
        text(dc, glyph, &mut rr, self.fonts.icon, if enabled { fg } else { C_DISABLED }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
}

fn fill(dc: HDC, r: &RECT, c: COLORREF) {
    unsafe {
        let b = CreateSolidBrush(c);
        FillRect(dc, r, b);
        let _ = DeleteObject(b.into());
    }
}

fn round(dc: HDC, r: &RECT, c: COLORREF, radius: i32) {
    unsafe {
        let b = CreateSolidBrush(c);
        let ob = SelectObject(dc, b.into());
        let op = SelectObject(dc, GetStockObject(NULL_PEN));
        // NULL_PEN이면 오른쪽·아래 1px이 빠지므로 1 늘린다
        let _ = RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, radius, radius);
        SelectObject(dc, op);
        SelectObject(dc, ob);
        let _ = DeleteObject(b.into());
    }
}

/// 아이콘을 r 안 가운데에 px 크기로 그린다.
fn draw_icon(dc: HDC, h: HICON, r: &RECT, px: i32) {
    let x = r.left + (r.right - r.left - px) / 2;
    let y = r.top + (r.bottom - r.top - px) / 2;
    unsafe {
        let _ = DrawIconEx(dc, x, y, h, px, px, 0, None, DI_NORMAL);
    }
}

fn text(dc: HDC, s: &str, r: &mut RECT, font: HFONT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let of = SelectObject(dc, font.into());
        SetTextColor(dc, c);
        DrawTextW(dc, &mut w, r, fmt);
        SelectObject(dc, of);
    }
}

// ── 앱 전체 ────────────────────────────────────────────
impl State {
    fn find_tab(&self, id: usize) -> Option<(usize, usize)> {
        self.wins.iter().enumerate().find_map(|(wi, w)| w.idx(id).map(|ti| (wi, ti)))
    }

    fn on_env_ready(&mut self, env: ICoreWebView2Environment) {
        trace("env ready");
        for w in &self.wins {
            for t in w.tabs.iter().filter(|t| t.ctrl.is_none()) {
                start_controller(&env, w.hwnd, self.sh.router, t.id);
            }
        }
        self.sh.env = Some(env);
    }

    fn on_ctrl_created(&mut self) {
        let items: Vec<_> = INBOX_CTRL.with(|q| q.borrow_mut().drain(..).collect());
        trace("controller created");
        let router = self.sh.router;
        for (id, r) in items {
            match (self.find_tab(id), r) {
                (Some((wi, ti)), Ok(c)) => {
                    let w = &mut self.wins[wi];
                    if let Err(e) = w.setup_tab(router, ti, c) {
                        w.tabs[ti].title = format!("오류: {e}");
                    }
                }
                (Some((wi, ti)), Err(e)) => {
                    let t = &mut self.wins[wi].tabs[ti];
                    t.title = format!("오류: {e}");
                    t.loading = false;
                }
                (None, Ok(c)) => unsafe {
                    let _ = c.Close();
                },
                (None, Err(_)) => {}
            }
        }
        for w in &self.wins {
            w.show_active();
            w.invalidate_chrome();
        }
    }

    fn on_new_window(&mut self, opener: usize) {
        let items: Vec<_> = INBOX_NEWWIN.with(|q| q.borrow_mut().drain(..).collect());
        let target = match self.find_tab(opener) {
            Some((wi, ti)) => Some((wi, ti + 1)),
            None => self.wins.first().map(|w| (0, w.tabs.len())),
        };
        let Some((wi, mut at)) = target else {
            for ((args, def), _) in items {
                unsafe {
                    let _ = args.SetHandled(true);
                    let _ = def.Complete();
                }
            }
            return;
        };
        let State { sh, wins, .. } = self;
        for (nw, activate) in items {
            wins[wi].create_tab(sh, None, Some(nw), at, activate);
            at += 1;
        }
    }

    fn on_favicons(&mut self) {
        let items: Vec<_> = INBOX_FAV.with(|q| q.borrow_mut().drain(..).collect());
        for (id, png) in items {
            let Some((wi, ti)) = self.find_tab(id) else { continue };
            let t = &mut self.wins[wi].tabs[ti];
            let Some(k) = favicon::key(&t.url) else { continue };
            self.sh.favicons.set(&k, png);
            t.fav = Some(k);
        }
        // 즐겨찾기 바에도 같은 사이트가 있을 수 있으니 모든 창을 다시 그린다
        for w in &self.wins {
            w.invalidate_chrome();
        }
    }

    fn bookmarks_changed(&mut self) {
        for w in &mut self.wins {
            w.measure_bar(&self.sh.bookmarks);
            w.invalidate_chrome();
        }
    }

    /// 파일을 밖에서(메모장 등) 고쳤으면 다시 읽는다.
    fn reload_bookmarks(&mut self) {
        let stamp = bookmarks::modified();
        if stamp != self.sh.bm_stamp {
            self.sh.bm_stamp = stamp;
            self.sh.bookmarks = bookmarks::load();
            self.bookmarks_changed();
        }
    }

    /// 현재 페이지를 즐겨찾기 바 끝에 더하거나, 이미 있으면(폴더 안 포함) 뺀다.
    fn toggle_bookmark(&mut self, hwnd: HWND) {
        let Some(t) = self.wins.iter().find(|w| w.hwnd == hwnd).and_then(|w| w.cur()) else { return };
        let u = url::display(&t.url).to_string();
        if u.is_empty() {
            return;
        }
        let title = t.label().to_string();
        let mut list = bookmarks::load();
        if bookmarks::contains(&list, &u) {
            bookmarks::remove_url(&mut list, &u);
        } else {
            list.push(Node::Link { title, url: u });
        }
        self.sh.bookmarks = list;
        self.sh.save_bookmarks();
        self.bookmarks_changed();
    }

    fn toggle_bar(&mut self) {
        let on = !self.sh.bar_visible;
        self.sh.bar_visible = on;
        let flag = bar_hidden_flag();
        if on {
            let _ = std::fs::remove_file(flag);
        } else {
            let _ = std::fs::create_dir_all(data_dir());
            let _ = std::fs::write(flag, b"");
        }
        for w in &mut self.wins {
            w.bar = on;
            w.relayout();
        }
    }
}

// ── 창 만들기 ──────────────────────────────────────────
/// 창을 만들어 상태에 등록한다(아직 보이지 않음). 상태를 빌리지 않은 채로 불러야 한다.
fn new_window(x: i32, y: i32, cx: i32, cy: i32) -> Option<HWND> {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), CLASS, &HSTRING::from(APP_NAME),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x, y, cx, cy, None, None, Some(hinst), None,
        )
        .ok()?;
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EDIT"), PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0, 0, 0, 0, Some(hwnd), Some(HMENU(ID_EDIT as usize as *mut _)), Some(hinst), None,
        );
        let Ok(edit) = edit else {
            let _ = DestroyWindow(hwnd);
            return None;
        };
        // DevTools 패널 자리: DevTools 창을 이 안의 자식으로 넣고 제목 표시줄은 위로 밀어 가린다
        let dev_host = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("STATIC"), PCWSTR::null(),
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0, 0, 0, 0, Some(hwnd), None, Some(hinst), None,
        );
        let Ok(dev_host) = dev_host else {
            let _ = DestroyWindow(hwnd);
            return None;
        };
        let _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(w!("검색어 또는 주소 입력").as_ptr() as isize)));
        // 제목 표시줄을 걷어낸 틀(WM_NCCALCSIZE)을 바로 적용
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        let ok = with_state(|s| {
            let mut w = Win::new(hwnd, edit, dev_host, s.sh.bar_visible);
            w.measure_bar(&s.sh.bookmarks);
            s.wins.push(w);
        });
        if ok.is_none() {
            let _ = DestroyWindow(hwnd);
            return None;
        }
        Some(hwnd)
    }
}

/// 최대화 여부와 상관없이 '보통 크기'일 때의 창 사각형 (화면 좌표).
fn normal_rect(hwnd: HWND) -> RECT {
    unsafe {
        let mut r = RECT::default();
        if is_zoomed(hwnd) {
            let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(hwnd, &mut wp);
            r = wp.rcNormalPosition;
        } else {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        r
    }
}

/// from 창 옆에 비스듬히 겹쳐 놓을 새 창 사각형.
fn cascade_rect(from: HWND) -> RECT {
    let r = normal_rect(from);
    let d = 32 * unsafe { GetDpiForWindow(from) }.max(96) as i32 / 96;
    RECT { left: r.left + d, top: r.top + d, right: r.right + d, bottom: r.bottom + d }
}

fn show_new(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    with_win(hwnd, |_, w| {
        w.relayout();
        w.focus_content();
    });
}

/// 새 창을 열고 탭 하나(url, 없으면 빈 탭)를 띄운다.
fn open_window(from: HWND, url: Option<String>) {
    let r = cascade_rect(from);
    let Some(nh) = new_window(r.left, r.top, r.right - r.left, r.bottom - r.top) else { return };
    with_win(nh, |sh, w| w.create_tab(sh, url, None, 0, true));
    show_new(nh);
}

/// 탭을 떼어 새 창으로 옮긴다 (탭 우클릭 메뉴).
fn move_tab_to_new_window(src: HWND, id: usize) {
    let Some((tab, r)) = with_win(src, |_, w| {
        let i = w.idx(id).filter(|_| w.tabs.len() > 1)?;
        Some((w.take_tab(i), cascade_rect(src)))
    })
    .flatten() else {
        return;
    };
    match new_window(r.left, r.top, r.right - r.left, r.bottom - r.top) {
        Some(nh) => {
            with_win(nh, |_, w| w.put_tab(tab, 0, true));
            show_new(nh);
        }
        None => {
            with_win(src, |_, w| w.put_tab(tab, 0, true));
        }
    }
}

// ── 탭 끌기 ────────────────────────────────────────────
fn drag_threshold(hwnd: HWND) -> i32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    (unsafe { GetSystemMetrics(SM_CXDRAG) }).max(5 * dpi / 96)
}

fn drag_move(pt: POINT) {
    let Some(d) = with_state(|s| s.drag).flatten() else { return };
    match d.mode {
        DragMode::Pending => {
            let th = drag_threshold(d.hwnd);
            if (pt.x - d.start.x).abs() < th && (pt.y - d.start.y).abs() < th {
                return;
            }
            // 탭이 하나뿐이면 창째로 끈다
            if with_win(d.hwnd, |_, w| w.tabs.len() <= 1).unwrap_or(true) {
                begin_window_drag(pt);
            } else {
                with_state(|s| {
                    if let Some(d) = &mut s.drag {
                        d.mode = DragMode::Strip;
                    }
                });
                strip_move(pt);
            }
        }
        DragMode::Strip => strip_move(pt),
        DragMode::Window => window_move(pt),
    }
}

/// 탭 줄 안에서 순서 바꾸기. 줄에서 멀리 벗어나면 탭을 떼어 새 창으로 만든다.
fn strip_move(pt: POINT) {
    let detach = with_state(|s| {
        let d = s.drag?;
        let w = s.wins.iter_mut().find(|w| w.hwnd == d.hwnd)?;
        let i = w.idx(d.tab)?;
        let p = to_client(w.hwnd, pt);
        let g = w.geom();
        let rc = client_rect(w.hwnd);
        let m = w.s(30);
        if w.tabs.len() > 1 && (p.y < -m || p.y > g.strip_h + m || p.x < -m || p.x > rc.right + m) {
            return Some(true);
        }
        let n = w.tabs.len() as i32;
        let left = (p.x - d.grab.x).clamp(g.tab_x0, g.tab_x0 + (n - 1) * g.tab_w);
        let target = ((left - g.tab_x0 + g.tab_w / 2) / g.tab_w).clamp(0, n - 1) as usize;
        if target != i {
            let active_id = w.cur().map(|t| t.id);
            let t = w.tabs.remove(i);
            w.tabs.insert(target, t);
            if let Some(a) = active_id.and_then(|a| w.idx(a)) {
                w.active = a;
            }
        }
        w.drag_left = Some(left);
        w.invalidate_chrome();
        Some(false)
    })
    .flatten();
    if detach == Some(true) {
        detach_drag(pt);
    }
}

/// 끌던 탭을 원래 창에서 떼어 새 창에 넣고, 그 창을 끌기 시작한다.
fn detach_drag(pt: POINT) {
    let Some((src, tab, size)) = with_state(|s| {
        let d = s.drag?;
        let w = s.wins.iter_mut().find(|w| w.hwnd == d.hwnd)?;
        let i = w.idx(d.tab)?;
        w.drag_left = None;
        let r = normal_rect(w.hwnd);
        Some((w.hwnd, w.take_tab(i), (r.right - r.left, r.bottom - r.top)))
    })
    .flatten() else {
        return;
    };
    let Some(nh) = new_window(pt.x, pt.y, size.0, size.1) else {
        with_win(src, |_, w| w.put_tab(tab, 0, true));
        return;
    };
    with_state(|s| {
        if let Some(w) = s.wins.iter_mut().find(|w| w.hwnd == nh) {
            w.put_tab(tab, 0, true);
            w.relayout();
        }
        if let Some(d) = &mut s.drag {
            d.hwnd = nh;
        }
    });
    begin_window_drag(pt);
}

/// drag.hwnd 창을 커서에 붙여 끌기 시작한다. 잡은 탭이 커서 밑에 오도록 놓는다.
fn begin_window_drag(pt: POINT) {
    let Some(d) = with_state(|s| s.drag).flatten() else { return };
    let hwnd = d.hwnd;
    if is_zoomed(hwnd) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    let off = with_state(|s| {
        let w = s.wins.iter().find(|w| w.hwnd == hwnd)?;
        let g = w.geom();
        let r = *g.tabs.get(w.idx(d.tab)?)?;
        let grab = POINT {
            x: r.left + d.grab.x.clamp(0, (r.right - r.left - 1).max(0)),
            y: r.top + d.grab.y.clamp(0, (r.bottom - r.top - 1).max(0)),
        };
        let at = to_screen(hwnd, grab);
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut wr);
        }
        let off = POINT { x: at.x - wr.left, y: at.y - wr.top };
        if let Some(d) = &mut s.drag {
            d.mode = DragMode::Window;
            d.off = off;
        }
        Some(off)
    })
    .flatten();
    let Some(off) = off else {
        end_drag();
        return;
    };
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), pt.x - off.x, pt.y - off.y, 0, 0, SWP_NOSIZE | SWP_SHOWWINDOW);
        SetCapture(hwnd);
    }
    with_win(hwnd, |_, w| {
        w.relayout();
        w.invalidate_chrome();
    });
}

/// 창째로 끄는 중. 다른 창의 탭 줄 위에 닿으면 그 창에 합친다.
fn window_move(pt: POINT) {
    let Some(d) = with_state(|s| s.drag).flatten() else { return };
    if let Some(target) = merge_target(d.hwnd, pt) {
        merge_into(target, pt);
        return;
    }
    unsafe {
        let _ = SetWindowPos(d.hwnd, None, pt.x - d.off.x, pt.y - d.off.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut v = 0u32;
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut v as *mut u32 as *mut _, size_of::<u32>() as u32).is_ok() && v != 0
    }
}

/// pt 바로 밑에 보이는 창(끌고 있는 창 제외)이 우리 창이고 pt가 그 탭 줄 위면 그 창.
fn merge_target(dragged: HWND, pt: POINT) -> Option<HWND> {
    let ours: Vec<(HWND, i32)> = with_state(|s| {
        s.wins.iter().filter(|w| w.hwnd != dragged).map(|w| (w.hwnd, w.geom().strip_h)).collect()
    })?;
    if ours.is_empty() {
        return None;
    }
    unsafe {
        let mut h = GetTopWindow(None).ok();
        while let Some(cur) = h {
            h = GetWindow(cur, GW_HWNDNEXT).ok();
            if cur == dragged || !IsWindowVisible(cur).as_bool() || IsIconic(cur).as_bool() || is_cloaked(cur) {
                continue;
            }
            if GetWindowLongW(cur, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0 {
                continue;
            }
            let mut r = RECT::default();
            if GetWindowRect(cur, &mut r).is_err() || !in_rect(&r, pt) {
                continue;
            }
            // pt를 덮은 맨 위 창
            let &(_, strip_h) = ours.iter().find(|(w, _)| *w == cur)?;
            let p = to_client(cur, pt);
            let rc = client_rect(cur);
            return (p.y >= 0 && p.y < strip_h && p.x >= 0 && p.x < rc.right).then_some(cur);
        }
    }
    None
}

/// 끌던 탭을 target 창의 탭 줄에 넣는다. 원래 창이 비면 닫는다.
fn merge_into(target: HWND, pt: POINT) {
    let Some((src, empty)) = with_state(|s| {
        let d = s.drag?;
        let src = d.hwnd;
        let si = s.wins.iter().position(|w| w.hwnd == src)?;
        let ti = s.wins.iter().position(|w| w.hwnd == target)?;
        let i = s.wins[si].idx(d.tab)?;
        let tab = s.wins[si].take_tab(i);
        let empty = s.wins[si].tabs.is_empty();
        let tw = &mut s.wins[ti];
        let g = tw.geom();
        let p = to_client(target, pt);
        let at = ((p.x - d.grab.x - g.tab_x0 + g.tab_w / 2) / g.tab_w.max(1)).clamp(0, tw.tabs.len() as i32) as usize;
        tw.put_tab(tab, at, true);
        tw.relayout();
        if empty {
            s.wins.remove(si);
        }
        if let Some(d) = &mut s.drag {
            d.hwnd = target;
            d.mode = DragMode::Strip;
        }
        Some((src, empty))
    })
    .flatten() else {
        return;
    };
    unsafe {
        let _ = SetForegroundWindow(target);
        SetCapture(target);
        if empty {
            let _ = DestroyWindow(src);
        }
    }
    strip_move(pt);
}

fn end_drag() {
    let d = with_state(|s| {
        let d = s.drag.take()?;
        if let Some(w) = s.wins.iter_mut().find(|w| w.hwnd == d.hwnd) {
            w.drag_left = None;
            w.invalidate_chrome();
        }
        Some(d)
    })
    .flatten();
    unsafe {
        let _ = ReleaseCapture();
    }
    if let Some(d) = d {
        if d.mode == DragMode::Window {
            unsafe {
                let _ = SetForegroundWindow(d.hwnd);
            }
        }
        if d.mode != DragMode::Pending {
            with_win(d.hwnd, |_, w| w.focus_content());
        }
    }
}

// ── 메뉴 (모달 루프가 돌므로 상태를 빌리지 않은 채로 띄운다) ──
fn menu_label(s: &str) -> HSTRING {
    let mut t: String = s.chars().take(60).collect();
    if s.chars().count() > 60 {
        t.push('…');
    }
    HSTRING::from(t.replace('&', "&&"))
}

/// 메뉴 항목 아이콘들. 메뉴가 떠 있는 동안 살아 있어야 하므로 메뉴를 닫은 뒤 함께 버린다.
struct MenuIcons {
    px: i32,
    bitmaps: Vec<HBITMAP>,
    folder: Option<HBITMAP>,
    globe: Option<HBITMAP>,
}

impl MenuIcons {
    fn new(hwnd: HWND) -> Self {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let px = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
        let mut m = MenuIcons { px, bitmaps: Vec::new(), folder: None, globe: None };
        // 즐겨찾기 바와 같은 글리프 (지구본 = 아직 가 본 적 없는 사이트)
        m.folder = m.add_glyph(G_FOLDER, C_FOLDER);
        m.globe = m.add_glyph(G_LINK, C_ICON);
        m
    }

    /// 빈 32비트 DIB를 만든다 (위에서 아래로, BGRA).
    fn dib(&self) -> Option<(HBITMAP, *mut u32)> {
        let px = self.px;
        unsafe {
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: px,
                    biHeight: -px,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            Some((bmp, bits as *mut u32))
        }
    }

    /// 아이콘을 메뉴가 그대로 쓸 수 있는 32비트(알파 포함) 비트맵으로 바꾼다.
    fn add_icon(&mut self, icon: HICON) -> Option<HBITMAP> {
        let (bmp, _) = self.dib()?;
        unsafe {
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            let _ = DrawIconEx(dc, 0, 0, icon, self.px, self.px, 0, None, DI_NORMAL);
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
        }
        self.bitmaps.push(bmp);
        Some(bmp)
    }

    /// 아이콘 글꼴의 글리프를 비트맵으로. GDI 글자는 알파를 쓰지 않으므로
    /// 흰 바탕에 검게 찍은 뒤 밝기를 알파로 바꾸고 색을 입힌다(미리 곱한 알파).
    fn add_glyph(&mut self, glyph: &str, color: COLORREF) -> Option<HBITMAP> {
        let px = self.px;
        let (bmp, bits) = self.dib()?;
        unsafe {
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            let r = RECT { left: 0, top: 0, right: px, bottom: px };
            fill(dc, &r, C_WHITE);
            let font = make_font(icon_face(), -(px * 7 / 8));
            SetBkMode(dc, TRANSPARENT);
            let mut rr = r;
            text(dc, glyph, &mut rr, font, rgb(0, 0, 0), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            let _ = GdiFlush();
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            let (cr, cg, cb) = (color.0 & 0xFF, (color.0 >> 8) & 0xFF, (color.0 >> 16) & 0xFF);
            for p in std::slice::from_raw_parts_mut(bits, (px * px) as usize) {
                let a = 255 - (*p & 0xFF); // 파랑 채널 = 밝기 (흑백)
                *p = (a << 24) | ((cr * a / 255) << 16) | ((cg * a / 255) << 8) | (cb * a / 255);
            }
        }
        self.bitmaps.push(bmp);
        Some(bmp)
    }

    /// 링크 아이콘: 저장해 둔 사이트 아이콘, 없으면 지구본.
    fn link(&mut self, url: &str) -> Option<HBITMAP> {
        let px = self.px;
        let fav = favicon::key(url).and_then(|k| with_state(|s| s.sh.favicons.get(&k, px)).flatten());
        match fav {
            Some(h) => self.add_icon(h),
            None => self.globe,
        }
    }
}

impl Drop for MenuIcons {
    fn drop(&mut self) {
        for b in self.bitmaps.drain(..) {
            unsafe {
                let _ = DeleteObject(b.into());
            }
        }
    }
}

/// 방금 단 메뉴 항목(맨 끝)에 아이콘을 붙인다.
fn set_last_icon(menu: HMENU, bmp: Option<HBITMAP>) {
    let Some(bmp) = bmp else { return };
    unsafe {
        let n = GetMenuItemCount(Some(menu));
        if n <= 0 {
            return;
        }
        let mii = MENUITEMINFOW { cbSize: size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_BITMAP, hbmpItem: bmp, ..Default::default() };
        let _ = SetMenuItemInfoW(menu, (n - 1) as u32, true, &mii);
    }
}

/// 즐겨찾기 트리를 메뉴에 단다. 링크는 M_URL + urls 번호.
fn add_nodes(menu: HMENU, nodes: &[Node], urls: &mut Vec<String>, icons: &mut MenuIcons) {
    unsafe {
        for n in nodes {
            match n {
                Node::Link { title, url } => {
                    let id = M_URL as usize + urls.len();
                    urls.push(url.clone());
                    let _ = AppendMenuW(menu, MF_STRING, id, &menu_label(title));
                    set_last_icon(menu, icons.link(url));
                }
                Node::Folder { name, children } => {
                    let Ok(sub) = CreatePopupMenu() else { continue };
                    if children.is_empty() {
                        let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, w!("(비어 있음)"));
                    } else {
                        add_nodes(sub, children, urls, icons);
                    }
                    let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &menu_label(name));
                    set_last_icon(menu, icons.folder);
                }
            }
        }
    }
}

fn track(menu: HMENU, hwnd: HWND, pt: POINT, flags: TRACK_POPUP_MENU_FLAGS) -> u32 {
    unsafe {
        let r = TrackPopupMenu(menu, TPM_RETURNCMD | flags, pt.x, pt.y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu); // 하위 메뉴도 함께 해제된다
        r.0 as u32
    }
}

#[derive(Clone, Copy)]
enum OpenIn {
    Here,
    Tab,
    Window,
}

/// 클릭할 때 누르고 있던 키: Ctrl = 새 탭(뒤로), Shift = 새 창.
fn open_in_from_keys() -> OpenIn {
    if key_down(VK_SHIFT) {
        OpenIn::Window
    } else if key_down(VK_CONTROL) {
        OpenIn::Tab
    } else {
        OpenIn::Here
    }
}

fn open_link(hwnd: HWND, url: String, how: OpenIn) {
    match how {
        OpenIn::Here => {
            with_win(hwnd, |sh, w| w.open_url(sh, url, false));
        }
        OpenIn::Tab => {
            with_win(hwnd, |sh, w| w.open_url(sh, url, true));
        }
        OpenIn::Window => open_window(hwnd, Some(url)),
    }
}

fn open_all(hwnd: HWND, urls: Vec<String>) {
    with_win(hwnd, |sh, w| {
        for (at, u) in (w.active + 1..).zip(urls) {
            w.create_tab(sh, Some(u), None, at, false);
        }
    });
}

/// 메뉴 공통 항목 처리. 처리했으면 true.
fn common_menu_cmd(hwnd: HWND, cmd: u32, urls: &[String]) -> bool {
    match cmd {
        M_TOGGLE => {
            with_state(|s| s.toggle_bookmark(hwnd));
        }
        M_BAR => {
            with_state(|s| s.toggle_bar());
        }
        M_IMPORT => import_chrome(hwnd),
        M_DEFAULT_BROWSER => set_default_browser(hwnd),
        M_EDITFILE => {
            let path = bookmarks::file();
            if !path.exists() {
                with_state(|s| s.sh.save_bookmarks());
            }
            unsafe {
                ShellExecuteW(Some(hwnd), w!("open"), w!("notepad.exe"), &HSTRING::from(path.as_os_str()), PCWSTR::null(), SW_SHOWNORMAL);
            }
        }
        c if c >= M_URL && ((c - M_URL) as usize) < urls.len() => {
            open_link(hwnd, urls[(c - M_URL) as usize].clone(), open_in_from_keys());
        }
        _ => return false,
    }
    true
}

/// 기본 브라우저 설정: 설치본만 Windows에 브라우저로 등록돼 있으므로, 설치 전이면 먼저 설치한다.
fn set_default_browser(hwnd: HWND) {
    if !install::is_installed_exe() && !install::exe().exists() {
        let text = "기본 브라우저로 고르려면 pb-browser를 설치해야 해요(Windows에 브라우저로 등록돼요).\n\n지금 설치할까요?";
        let r = unsafe { MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(APP_NAME), MB_YESNO | MB_ICONQUESTION) };
        if r != IDYES {
            return;
        }
        if let Err(e) = install::install() {
            unsafe {
                MessageBoxW(Some(hwnd), &HSTRING::from(format!("설치하지 못했어요.\n{e}")), &HSTRING::from(APP_NAME), MB_ICONWARNING);
            }
            return;
        }
    }
    install::open_default_settings();
}

fn import_chrome(hwnd: HWND) {
    let r = with_state(|s| {
        let mut list = bookmarks::load();
        let r = bookmarks::import_chrome(&mut list);
        if let Ok(n) = r
            && n > 0
        {
            s.sh.bookmarks = list;
            s.sh.save_bookmarks();
            s.bookmarks_changed();
        }
        r
    });
    let text = match r {
        Some(Ok(0)) => "가져올 새 즐겨찾기가 없어요. 이미 모두 들어 있어요.".to_string(),
        Some(Ok(n)) => format!("크롬 즐겨찾기 {n}개를 가져왔어요."),
        Some(Err(e)) => format!("크롬 즐겨찾기를 가져오지 못했어요.\n\n{e}"),
        None => return,
    };
    unsafe {
        MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(APP_NAME), MB_ICONINFORMATION);
    }
}

/// 툴바 오른쪽 즐겨찾기 버튼 메뉴
fn bookmark_menu(hwnd: HWND) {
    let Some((list, cur, marked, bar, pt)) = with_state(|s| {
        s.reload_bookmarks();
        let w = s.wins.iter().find(|w| w.hwnd == hwnd)?;
        let g = w.geom();
        let pt = to_screen(hwnd, POINT { x: g.bm.right, y: g.bm.bottom });
        let cur = w.cur().map(|t| url::display(&t.url).to_string()).unwrap_or_default();
        let marked = bookmarks::contains(&s.sh.bookmarks, &cur);
        Some((s.sh.bookmarks.clone(), cur, marked, s.sh.bar_visible, pt))
    })
    .flatten() else {
        return;
    };
    let mut urls = Vec::new();
    let mut icons = MenuIcons::new(hwnd);
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if list.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("(즐겨찾기 없음)"));
        }
        add_nodes(menu, &list, &mut urls, &mut icons);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let toggle = if marked { w!("현재 페이지 즐겨찾기 해제\tCtrl+D") } else { w!("현재 페이지 즐겨찾기 추가\tCtrl+D") };
        let _ = AppendMenuW(menu, if cur.is_empty() { MF_STRING | MF_GRAYED } else { MF_STRING }, M_TOGGLE as usize, toggle);
        let _ = AppendMenuW(menu, if bar { MF_STRING | MF_CHECKED } else { MF_STRING }, M_BAR as usize, w!("즐겨찾기 바 표시\tCtrl+Shift+B"));
        let _ = AppendMenuW(menu, MF_STRING, M_IMPORT as usize, w!("크롬 즐겨찾기 가져오기"));
        let _ = AppendMenuW(menu, MF_STRING, M_EDITFILE as usize, w!("즐겨찾기 파일 편집…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, M_DEFAULT_BROWSER as usize, w!("기본 브라우저로 설정…"));
        track(menu, hwnd, pt, TPM_RIGHTALIGN | TPM_TOPALIGN)
    };
    common_menu_cmd(hwnd, cmd, &urls);
}

/// 폴더(또는 » 넘친 항목) 펼침 메뉴
fn nodes_popup(hwnd: HWND, nodes: &[Node], pt: POINT, flags: TRACK_POPUP_MENU_FLAGS) {
    let mut urls = Vec::new();
    let mut icons = MenuIcons::new(hwnd);
    let all = bookmarks::links(nodes);
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if nodes.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("(비어 있음)"));
        }
        add_nodes(menu, nodes, &mut urls, &mut icons);
        if all.len() > 1 {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, M_OPEN_ALL as usize, &HSTRING::from(format!("모두 새 탭에서 열기 ({}개)", all.len())));
        }
        track(menu, hwnd, pt, flags)
    };
    if cmd == M_OPEN_ALL {
        open_all(hwnd, all);
    } else {
        common_menu_cmd(hwnd, cmd, &urls);
    }
}

/// 즐겨찾기 바 항목 클릭: 링크는 열고, 폴더는 펼친다.
fn bar_click(hwnd: HWND, i: usize, how: OpenIn) {
    let Some((node, r)) = with_win(hwnd, |sh, w| Some((sh.bookmarks.get(i)?.clone(), *w.geom().bar.get(i)?))).flatten() else { return };
    match node {
        Node::Link { url, .. } => open_link(hwnd, url, how),
        Node::Folder { children, .. } => {
            let pt = to_screen(hwnd, POINT { x: r.left, y: r.bottom });
            nodes_popup(hwnd, &children, pt, TPM_LEFTALIGN | TPM_TOPALIGN);
        }
    }
}

/// » : 바에 다 못 들어간 항목들
fn bar_more(hwnd: HWND) {
    let Some((rest, r)) = with_win(hwnd, |sh, w| {
        let g = w.geom();
        Some((sh.bookmarks.get(g.bar.len()..)?.to_vec(), g.more?))
    })
    .flatten() else {
        return;
    };
    let pt = to_screen(hwnd, POINT { x: r.right, y: r.bottom });
    nodes_popup(hwnd, &rest, pt, TPM_RIGHTALIGN | TPM_TOPALIGN);
}

/// 즐겨찾기 바 우클릭 (항목 위 또는 빈 곳)
fn bar_context(hwnd: HWND, idx: Option<usize>, pt: POINT) {
    let node = idx.and_then(|i| with_state(|s| s.sh.bookmarks.get(i).cloned()).flatten());
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        match &node {
            Some(Node::Link { .. }) => {
                let _ = AppendMenuW(menu, MF_STRING, M_OPEN as usize, w!("열기"));
                let _ = AppendMenuW(menu, MF_STRING, M_OPEN_TAB as usize, w!("새 탭에서 열기"));
                let _ = AppendMenuW(menu, MF_STRING, M_OPEN_WIN as usize, w!("새 창에서 열기"));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                let _ = AppendMenuW(menu, MF_STRING, M_DELETE as usize, w!("삭제"));
            }
            Some(Node::Folder { children, .. }) => {
                let n = bookmarks::links(children).len();
                let f = if n == 0 { MF_STRING | MF_GRAYED } else { MF_STRING };
                let _ = AppendMenuW(menu, f, M_OPEN_ALL as usize, &HSTRING::from(format!("모두 새 탭에서 열기 ({n}개)")));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                let _ = AppendMenuW(menu, MF_STRING, M_DELETE as usize, w!("폴더 삭제"));
            }
            None => {
                let _ = AppendMenuW(menu, MF_STRING, M_TOGGLE as usize, w!("현재 페이지 즐겨찾기 추가/해제\tCtrl+D"));
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, M_BAR as usize, w!("즐겨찾기 바 숨기기\tCtrl+Shift+B"));
        let _ = AppendMenuW(menu, MF_STRING, M_IMPORT as usize, w!("크롬 즐겨찾기 가져오기"));
        let _ = AppendMenuW(menu, MF_STRING, M_EDITFILE as usize, w!("즐겨찾기 파일 편집…"));
        track(menu, hwnd, pt, TPM_LEFTALIGN | TPM_TOPALIGN)
    };
    let link = match &node {
        Some(Node::Link { url, .. }) => Some(url.clone()),
        _ => None,
    };
    match (cmd, link) {
        (M_OPEN, Some(u)) => open_link(hwnd, u, OpenIn::Here),
        (M_OPEN_TAB, Some(u)) => open_link(hwnd, u, OpenIn::Tab),
        (M_OPEN_WIN, Some(u)) => open_link(hwnd, u, OpenIn::Window),
        (M_OPEN_ALL, _) => {
            if let Some(Node::Folder { children, .. }) = &node {
                open_all(hwnd, bookmarks::links(children));
            }
        }
        (M_DELETE, _) => {
            let (Some(i), Some(node)) = (idx, node) else { return };
            with_state(|s| {
                // 메뉴가 떠 있는 사이 파일이 바뀌었을 수 있으니 같은 항목일 때만 지운다
                let mut list = bookmarks::load();
                if list.get(i) == Some(&node) {
                    list.remove(i);
                    s.sh.bookmarks = list;
                    s.sh.save_bookmarks();
                    s.bookmarks_changed();
                }
            });
        }
        (c, _) => {
            common_menu_cmd(hwnd, c, &[]);
        }
    }
}

/// 탭 우클릭
fn tab_context(hwnd: HWND, i: usize, pt: POINT) {
    let Some((id, n)) = with_win(hwnd, |_, w| Some((w.tabs.get(i)?.id, w.tabs.len()))).flatten() else { return };
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let multi = if n > 1 { MF_STRING } else { MF_STRING | MF_GRAYED };
        let _ = AppendMenuW(menu, MF_STRING, M_NEWTAB as usize, w!("오른쪽에 새 탭\tCtrl+T"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, multi, M_TAB_NEWWIN as usize, w!("탭을 새 창으로 이동"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, M_TAB_CLOSE as usize, w!("닫기\tCtrl+W"));
        let _ = AppendMenuW(menu, multi, M_TAB_CLOSE_OTHERS as usize, w!("다른 탭 닫기"));
        track(menu, hwnd, pt, TPM_LEFTALIGN | TPM_TOPALIGN)
    };
    match cmd {
        M_NEWTAB => {
            with_win(hwnd, |sh, w| {
                let at = w.idx(id).map_or(w.tabs.len(), |i| i + 1);
                w.create_tab(sh, None, None, at, true);
            });
        }
        M_TAB_NEWWIN => move_tab_to_new_window(hwnd, id),
        M_TAB_CLOSE => {
            with_win(hwnd, |sh, w| {
                if let Some(i) = w.idx(id) {
                    w.close_tab(sh, i);
                }
            });
        }
        M_TAB_CLOSE_OTHERS => {
            with_win(hwnd, |sh, w| {
                while let Some(i) = w.tabs.iter().position(|t| t.id != id) {
                    w.close_tab(sh, i);
                }
            });
        }
        _ => {}
    }
}

// ── 전체 화면 (SetWindowPos가 WM_SIZE를 동기 호출하므로 상태 밖에서 한다) ──
fn set_fullscreen(hwnd: HWND, on: bool) {
    let saved = with_win(hwnd, |_, a| {
        if a.fullscreen.is_some() == on {
            return None;
        }
        if on {
            unsafe {
                let style = GetWindowLongW(hwnd, GWL_STYLE);
                let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(hwnd, &mut wp);
                a.fullscreen = Some((style, wp));
            }
            Some(None)
        } else {
            Some(a.fullscreen.take())
        }
    })
    .flatten();
    let Some(restore) = saved else { return };
    unsafe {
        match restore {
            None => {
                let style = GetWindowLongW(hwnd, GWL_STYLE);
                SetWindowLongW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW.0 as i32));
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(mon, &mut mi);
                let r = mi.rcMonitor;
                let _ = SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
            }
            Some((style, wp)) => {
                SetWindowLongW(hwnd, GWL_STYLE, style);
                let _ = SetWindowPlacement(hwnd, &wp);
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
            }
        }
    }
    with_win(hwnd, |_, a| a.relayout());
}

// ── 창 틀 (제목 표시줄 없음) ───────────────────────────
fn has_frame(hwnd: HWND) -> bool {
    unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0 }
}

/// 제목 표시줄만 걷어낸다: 왼쪽·오른쪽·아래 테두리(크기 조절)는 시스템 것 그대로.
/// 최대화하면 창이 화면 밖으로 테두리 두께만큼 나가므로 위쪽도 그만큼 안으로 들인다.
fn nc_calcsize(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        // wparam이 TRUE면 NCCALCSIZE_PARAMS, 아니면 RECT. 둘 다 첫 RECT가 새 창 사각형이다.
        let r = &mut *(lp.0 as *mut RECT);
        let top = r.top;
        let res = DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
        if has_frame(hwnd) {
            r.top = top;
            if is_zoomed(hwnd) {
                let dpi = GetDpiForWindow(hwnd).max(96);
                r.top += GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            }
        }
        res
    }
}

fn nc_hittest(hwnd: HWND, lp: LPARAM) -> u32 {
    unsafe {
        let r = DefWindowProcW(hwnd, WM_NCHITTEST, WPARAM(0), lp).0 as u32;
        if r != HTCLIENT || !has_frame(hwnd) {
            return r;
        }
        let (x, y) = lparam_xy(lp);
        let p = to_client(hwnd, POINT { x, y });
        if !is_zoomed(hwnd) && p.y < GetSystemMetricsForDpi(SM_CYFRAME, GetDpiForWindow(hwnd).max(96)) {
            return HTTOP;
        }
        with_win(hwnd, |_, w| match w.hit(p.x, p.y) {
            Hit::Min => HTMINBUTTON,
            Hit::Max => HTMAXBUTTON, // Win11 스냅 레이아웃
            Hit::Close => HTCLOSE,
            Hit::None if p.y < w.geom().strip_h => HTCAPTION,
            _ => HTCLIENT,
        })
        .unwrap_or(HTCLIENT)
    }
}

fn caption_code(code: usize) -> bool {
    matches!(code as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE)
}

// ── 창 프로시저 ────────────────────────────────────────
fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// 클릭이 끝났을 때 상태 밖에서 할 일
enum After {
    BarItem(usize, OpenIn),
    BarMore,
    BmMenu,
    Star,
}

fn click(hwnd: HWND, sh: &mut Shared, w: &mut Win, h: Hit) -> Option<After> {
    match h {
        Hit::NewTab => w.command(sh, CMD_NEWTAB),
        Hit::Back => w.command(sh, CMD_BACK),
        Hit::Fwd => w.command(sh, CMD_FWD),
        Hit::Reload => w.command(sh, CMD_RELOAD),
        Hit::TabClose(i) => w.close_tab(sh, i),
        Hit::Min => post(hwnd, WM_SYSCOMMAND, SC_MINIMIZE as usize, 0),
        Hit::Max => post(hwnd, WM_SYSCOMMAND, if is_zoomed(hwnd) { SC_RESTORE } else { SC_MAXIMIZE } as usize, 0),
        Hit::Close => post(hwnd, WM_CLOSE, 0, 0),
        Hit::Star => return Some(After::Star),
        Hit::BmMenu => return Some(After::BmMenu),
        Hit::Bar(i) => return Some(After::BarItem(i, open_in_from_keys())),
        Hit::BarMore => return Some(After::BarMore),
        Hit::Tab(_) | Hit::None | Hit::DevSplit => {}
    }
    None
}

fn set_hover(w: &mut Win, h: Hit) {
    if h != w.hover {
        w.hover = h;
        w.invalidate_chrome();
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCALCSIZE => return nc_calcsize(hwnd, wp, lp),
            WM_NCHITTEST => return LRESULT(nc_hittest(hwnd, lp) as isize),
            WM_NCMOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                let p = to_client(hwnd, POINT { x, y });
                with_win(hwnd, |_, w| {
                    if !w.nc_tracking {
                        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut tme);
                        w.nc_tracking = true;
                    }
                    let h = w.hit(p.x, p.y);
                    set_hover(w, if h.is_caption() { h } else { Hit::None });
                });
            }
            WM_NCMOUSELEAVE => {
                with_win(hwnd, |_, w| {
                    w.nc_tracking = false;
                    if w.hover.is_caption() && w.pressed == Hit::None {
                        set_hover(w, Hit::None);
                    }
                });
            }
            // 창 버튼은 직접 처리한다(DefWindowProc에 넘기면 옛날식 버튼을 그린다)
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if caption_code(wp.0) => {
                let (x, y) = lparam_xy(lp);
                let p = to_client(hwnd, POINT { x, y });
                with_win(hwnd, |_, w| {
                    let h = w.hit(p.x, p.y);
                    if h.is_caption() {
                        w.pressed = h;
                        w.hover = h;
                        SetCapture(hwnd);
                        w.invalidate_chrome();
                    }
                });
                return LRESULT(0);
            }
            WM_NCLBUTTONUP if caption_code(wp.0) => return LRESULT(0),
            // Alt만 눌렀다 떼면 제목 표시줄이 없어서 시스템 메뉴가 펼쳐진다. 막는다(Alt+Space는 그대로).
            WM_SYSCOMMAND if (wp.0 as u32 & 0xFFF0) == SC_KEYMENU && lp.0 == 0 => return LRESULT(0),
            WM_COMMAND => {
                let id = (wp.0 & 0xFFFF) as u16;
                match id {
                    ID_EDIT => return DefWindowProcW(hwnd, msg, wp, lp),
                    CMD_BMMENU => bookmark_menu(hwnd),
                    CMD_NEWWIN => open_window(hwnd, None),
                    CMD_STAR => {
                        with_state(|s| s.toggle_bookmark(hwnd));
                    }
                    CMD_TOGGLE_BAR => {
                        with_state(|s| s.toggle_bar());
                    }
                    CMD_FULLSCREEN => {
                        let on = with_win(hwnd, |_, a| a.fullscreen.is_none()).unwrap_or(false);
                        set_fullscreen(hwnd, on);
                    }
                    _ => {
                        with_win(hwnd, |sh, w| w.command(sh, id));
                    }
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                with_state(|s| {
                    if let Some(w) = s.wins.iter().find(|w| w.hwnd == hwnd) {
                        w.paint(&s.sh, hdc);
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLOREDIT => {
                let dc = HDC(wp.0 as *mut _);
                SetBkColor(dc, C_ADDR);
                SetTextColor(dc, C_TEXT);
                return LRESULT(ADDR_BRUSH.get().0 as isize);
            }
            WM_SIZE => {
                with_win(hwnd, |_, a| a.relayout());
                return LRESULT(0);
            }
            WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let p = to_client(hwnd, pt);
                let split = with_win(hwnd, |_, w| w.pressed == Hit::DevSplit || w.hit(p.x, p.y) == Hit::DevSplit).unwrap_or(false);
                if split {
                    if let Ok(c) = LoadCursorW(None, IDC_SIZEWE) {
                        SetCursor(Some(c));
                    }
                    return LRESULT(1);
                }
            }
            WM_TIMER if wp.0 == TIMER_DEVTOOLS => {
                with_win(hwnd, |_, a| a.devtools_tick());
                return LRESULT(0);
            }
            WM_MOVE | WM_MOVING => {
                with_win(hwnd, |_, a| {
                    a.place_devtools();
                    if let Some(c) = a.cur().and_then(|t| t.ctrl.as_ref()) {
                        let _ = c.NotifyParentWindowPositionChanged();
                    }
                });
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 >> 16) as u32 & 0xFFFF;
                with_state(|s| {
                    if let Some(w) = s.wins.iter_mut().find(|w| w.hwnd == hwnd) {
                        w.set_dpi(dpi);
                        w.measure_bar(&s.sh.bookmarks);
                    }
                });
                // 창째로 끄는 중이면 위치는 끌기가 정한다
                let dragging = with_state(|s| s.drag.is_some_and(|d| d.hwnd == hwnd && d.mode == DragMode::Window)).unwrap_or(false);
                let r = &*(lp.0 as *const RECT);
                let flags = if dragging { SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE } else { SWP_NOZORDER | SWP_NOACTIVATE };
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
                with_win(hwnd, |_, a| a.relayout());
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize = POINT { x: 480 * dpi / 96, y: 320 * dpi / 96 };
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lp);
                let dragging = with_state(|s| s.drag.is_some_and(|d| d.hwnd == hwnd)).unwrap_or(false);
                if dragging {
                    drag_move(to_screen(hwnd, POINT { x, y }));
                    return LRESULT(0);
                }
                with_win(hwnd, |_, w| {
                    if w.pressed == Hit::DevSplit {
                        // 분할선 끌기: 커서가 패널 왼쪽 끝이 되게
                        let right = client_rect(hwnd).right;
                        w.dev_w = right - x - w.s(2);
                        w.relayout();
                        return;
                    }
                    if !w.tracking {
                        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut tme);
                        w.tracking = true;
                    }
                    let h = w.hit(x, y);
                    set_hover(w, h);
                });
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                with_win(hwnd, |_, w| {
                    w.tracking = false;
                    if !w.hover.is_caption() && w.pressed == Hit::None {
                        set_hover(w, Hit::None);
                    }
                });
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp);
                let start = to_screen(hwnd, POINT { x, y });
                with_state(|s| {
                    let w = s.wins.iter_mut().find(|w| w.hwnd == hwnd)?;
                    match w.hit(x, y) {
                        Hit::Tab(i) => {
                            w.activate(i);
                            let r = w.geom().tabs[i];
                            s.drag = Some(Drag {
                                hwnd, tab: w.tabs[i].id, grab: POINT { x: x - r.left, y: y - r.top },
                                start, mode: DragMode::Pending, off: POINT::default(),
                            });
                            SetCapture(hwnd);
                        }
                        Hit::None => {}
                        h => {
                            w.pressed = h;
                            SetCapture(hwnd);
                            w.invalidate_chrome();
                        }
                    }
                    Some(())
                });
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                if with_state(|s| s.drag.is_some()).unwrap_or(false) {
                    end_drag();
                    return LRESULT(0);
                }
                // 눌림 상태를 먼저 꺼낸다: ReleaseCapture가 보내는 WM_CAPTURECHANGED가 지우기 전에
                let p = with_win(hwnd, |_, w| std::mem::replace(&mut w.pressed, Hit::None)).unwrap_or(Hit::None);
                let _ = ReleaseCapture();
                let after = with_win(hwnd, |sh, w| {
                    let h = w.hit(x, y);
                    w.hover = h;
                    w.invalidate_chrome();
                    if p != Hit::None && h == p { click(hwnd, sh, w, p) } else { None }
                })
                .flatten();
                match after {
                    Some(After::BarItem(i, how)) => bar_click(hwnd, i, how),
                    Some(After::BarMore) => bar_more(hwnd),
                    Some(After::BmMenu) => bookmark_menu(hwnd),
                    Some(After::Star) => {
                        with_state(|s| s.toggle_bookmark(hwnd));
                    }
                    None => {}
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                let new = HWND(lp.0 as *mut _);
                with_state(|s| {
                    let ours = s.wins.iter().any(|w| w.hwnd == new);
                    if let Some(d) = s.drag
                        && d.hwnd == hwnd
                        && !ours
                    {
                        // Alt+Tab 등으로 마우스를 놓쳤다
                        s.drag = None;
                        if let Some(w) = s.wins.iter_mut().find(|w| w.hwnd == hwnd) {
                            w.drag_left = None;
                            w.invalidate_chrome();
                        }
                    }
                    if let Some(w) = s.wins.iter_mut().find(|w| w.hwnd == hwnd)
                        && w.pressed != Hit::None
                    {
                        w.pressed = Hit::None;
                        w.invalidate_chrome();
                    }
                });
                return LRESULT(0);
            }
            WM_MBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                let h = with_win(hwnd, |sh, w| {
                    let h = w.hit(x, y);
                    if let Hit::Tab(i) | Hit::TabClose(i) = h {
                        w.close_tab(sh, i);
                    }
                    h
                });
                if let Some(Hit::Bar(i)) = h {
                    bar_click(hwnd, i, OpenIn::Tab);
                }
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                let pt = to_screen(hwnd, POINT { x, y });
                let Some((h, in_bar)) = with_win(hwnd, |_, w| (w.hit(x, y), in_rect(&w.geom().bar_row, POINT { x, y }))) else {
                    return LRESULT(0);
                };
                match h {
                    Hit::Tab(i) | Hit::TabClose(i) => tab_context(hwnd, i, pt),
                    Hit::Bar(i) => bar_context(hwnd, Some(i), pt),
                    _ if in_bar => bar_context(hwnd, None, pt),
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_ACTIVATE => {
                let active = (wp.0 & 0xFFFF) as u32 != WA_INACTIVE;
                with_state(|s| {
                    if active {
                        s.reload_bookmarks();
                        s.last_active = Some(hwnd);
                    }
                    if let Some(w) = s.wins.iter_mut().find(|w| w.hwnd == hwnd) {
                        if !active {
                            w.focus_edit = GetFocus() == w.edit;
                        }
                        w.activated = active;
                        w.invalidate_chrome();
                    }
                });
            }
            WM_SETFOCUS => {
                with_win(hwnd, |_, a| {
                    if a.focus_edit || a.cur().is_none_or(|t| t.ctrl.is_none()) {
                        let _ = SetFocus(Some(a.edit));
                    } else if let Some(c) = a.cur().and_then(|t| t.ctrl.as_ref()) {
                        let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                    }
                });
                return LRESULT(0);
            }
            WM_DESTROY => {
                // 등록된 창일 때만: 탭을 모두 닫고, 마지막 창이었으면 끝낸다
                let r = with_state(|s| {
                    let i = s.wins.iter().position(|w| w.hwnd == hwnd)?;
                    let w = s.wins.remove(i);
                    if s.drag.is_some_and(|d| d.hwnd == hwnd) {
                        s.drag = None;
                    }
                    Some((w.tabs, s.wins.is_empty()))
                })
                .flatten();
                if let Some((tabs, last)) = r {
                    for t in tabs {
                        dispose(t);
                    }
                    if last {
                        PostQuitMessage(0);
                    }
                }
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// WebView2 콜백이 보내는 메시지를 받아, 탭을 가진 창에 맞게 처리한다.
extern "system" fn router_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_TAB_EVENT => {
                let fs = with_state(|s| {
                    let (wi, ti) = s.find_tab(wp.0)?;
                    let State { sh, wins, .. } = s;
                    let w = &mut wins[wi];
                    let h = w.hwnd;
                    w.on_tab_event(sh, ti, lp.0).map(|on| (h, on))
                })
                .flatten();
                if let Some((h, on)) = fs {
                    set_fullscreen(h, on);
                }
            }
            WM_ENV_READY => match INBOX_ENV.with(|e| e.borrow_mut().take()) {
                Some(Ok(env)) => {
                    with_state(|s| s.on_env_ready(env));
                }
                Some(Err(e)) => {
                    let text = format!("WebView2 런타임을 시작하지 못했어요.\n\n{e}");
                    MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(APP_NAME), MB_ICONERROR);
                    PostQuitMessage(1);
                }
                None => {}
            },
            WM_CTRL_CREATED => {
                with_state(|s| s.on_ctrl_created());
            }
            WM_NEW_WINDOW => {
                with_state(|s| s.on_new_window(wp.0));
            }
            WM_FAVICON => {
                with_state(|s| s.on_favicons());
            }
            WM_COPYDATA => {
                // 보낸 쪽은 응답을 기다리고 있으니 받아 두기만 하고 바로 돌려보낸다
                let cds = &*(lp.0 as *const COPYDATASTRUCT);
                if cds.dwData != COPY_OPEN {
                    return LRESULT(0);
                }
                let n = cds.cbData as usize / 2;
                let text = if n == 0 || cds.lpData.is_null() {
                    String::new()
                } else {
                    String::from_utf16_lossy(std::slice::from_raw_parts(cds.lpData as *const u16, n))
                };
                INBOX_OPEN.with(|q| q.borrow_mut().push(text));
                post(hwnd, WM_OPEN_REQ, 0, 0);
                return LRESULT(1);
            }
            WM_OPEN_REQ => open_requests(),
            WM_TAB_CMD => {
                if let Some(Some(owner)) = with_state(|s| s.find_tab(wp.0).map(|(wi, _)| s.wins[wi].hwnd)) {
                    post(owner, WM_COMMAND, lp.0 as usize, 0);
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

/// 주소창: Enter = 이동, Esc = 되돌리기, 포커스 받으면 전체 선택.
extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_KEYDOWN if wp.0 == VK_RETURN.0 as usize || wp.0 == VK_ESCAPE.0 as usize => {
                if let Ok(parent) = GetParent(hwnd) {
                    let cmd = if wp.0 == VK_RETURN.0 as usize { CMD_GO } else { CMD_ESC };
                    post(parent, WM_COMMAND, cmd as usize, 0);
                }
                return LRESULT(0);
            }
            WM_CHAR if wp.0 == '\r' as usize || wp.0 == 0x1b => return LRESULT(0), // 경고음 방지
            WM_SETFOCUS => {
                let r = DefSubclassProc(hwnd, msg, wp, lp);
                post(hwnd, EM_SETSEL, 0, -1);
                return r;
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

/// 나중에 실행된 pb-browser가 넘긴 주소: 마지막으로 쓰던 창에 새 탭으로 연다. 빈 문자열이면 새 창.
fn open_requests() {
    let items: Vec<String> = INBOX_OPEN.with(|q| q.borrow_mut().drain(..).collect());
    for u in items {
        let target = with_state(|s| {
            s.last_active.filter(|h| s.wins.iter().any(|w| w.hwnd == *h)).or_else(|| s.wins.first().map(|w| w.hwnd))
        })
        .flatten();
        let Some(target) = target else { continue };
        if u.is_empty() {
            open_window(target, None);
            continue;
        }
        with_win(target, |sh, w| {
            let n = w.tabs.len();
            w.create_tab(sh, Some(u), None, n, true);
        });
        unsafe {
            if IsIconic(target).as_bool() {
                let _ = ShowWindow(target, SW_RESTORE);
            }
            let _ = SetForegroundWindow(target);
        }
    }
}

/// 이미 떠 있는 pb-browser가 있으면 주소를 넘기고 true (이 프로세스는 끝낸다).
/// 떠 있는 pb-browser를 차례로 시도한다 (응답이 없거나 이 기능이 없는 옛 버전이면 다음 것).
fn forward_to_running(url: Option<&str>) -> bool {
    let data: Vec<u16> = url.unwrap_or("").encode_utf16().collect();
    let cds = COPYDATASTRUCT { dwData: COPY_OPEN, cbData: (data.len() * 2) as u32, lpData: data.as_ptr() as *mut _ };
    let mut prev: Option<HWND> = None;
    unsafe {
        while let Ok(router) = FindWindowExW(Some(HWND_MESSAGE), prev, ROUTER_CLASS, PCWSTR::null()) {
            prev = Some(router);
            let mut pid = 0u32;
            GetWindowThreadProcessId(router, Some(&mut pid));
            if pid == 0 || pid == std::process::id() {
                continue;
            }
            // 받는 쪽이 자기 창을 앞으로 가져올 수 있게 허락한다
            let _ = AllowSetForegroundWindow(pid);
            let mut result = 0usize;
            let sent = SendMessageTimeoutW(router, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 3000, Some(&mut result));
            if sent.0 != 0 && result == 1 {
                return true;
            }
        }
    }
    false
}

fn start_env(router: HWND) -> Result<()> {
    let dir = HSTRING::from(data_dir().join("WebView2").as_os_str());
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
        let r = hr.and_then(|_| env.ok_or_else(|| Error::from(E_POINTER)));
        INBOX_ENV.with(|e| *e.borrow_mut() = Some(r));
        post(router, WM_ENV_READY, 0, 0);
        Ok(())
    }));
    unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &dir, None::<&ICoreWebView2EnvironmentOptions>, &handler) }
}

fn main() -> Result<()> {
    trace("main");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;

        // 명령줄: [주소|파일] [--new-instance] [--install] [--installed] [--uninstall [--yes]]
        let args: Vec<String> = std::env::args().skip(1).collect();
        let flag = |f: &str| args.iter().any(|a| a == f);
        if flag("--uninstall") {
            install::uninstall(flag("--yes"));
            return Ok(());
        }
        if flag("--install") {
            // 묻지 않고 설치만 한다 (스크립트·테스트용). 실패하면 종료 코드 1.
            return install::install().map_err(|e| {
                eprintln!("{e}");
                Error::from(E_FAIL)
            });
        }
        let pages: Vec<String> = args.iter().filter(|a| !a.starts_with("--")).cloned().collect();
        let start = pages.first().and_then(|a| url::resolve(a));
        // 이미 떠 있으면 거기로 넘기고 끝 (링크를 누를 때마다 새 프로세스가 뜨지 않게)
        if !flag("--new-instance") && forward_to_running(start.as_deref()) {
            return Ok(());
        }
        if !flag("--installed") && install::offer(&pages) {
            return Ok(());
        }
        let icc = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_STANDARD_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        ADDR_BRUSH.set(CreateSolidBrush(C_ADDR));

        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        // 앱 아이콘 = exe 리소스 1번 (build.rs가 넣는다). 없으면 기본 아이콘
        let app_icon = |cx, cy| {
            LoadImageW(Some(hinst), PCWSTR(1 as *const u16), IMAGE_ICON, GetSystemMetrics(cx), GetSystemMetrics(cy), LR_DEFAULTCOLOR)
                .map(|h| HICON(h.0))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))
                .unwrap_or_default()
        };
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: app_icon(SM_CXICON, SM_CYICON),
            hIconSm: app_icon(SM_CXSMICON, SM_CYSMICON),
            lpszClassName: CLASS,
            ..Default::default()
        });
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(router_proc),
            hInstance: hinst,
            lpszClassName: ROUTER_CLASS,
            ..Default::default()
        });
        let router = CreateWindowExW(
            WINDOW_EX_STYLE(0), ROUTER_CLASS, PCWSTR::null(), WINDOW_STYLE(0),
            0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst), None,
        )?;

        // 처음 실행이면 크롬 즐겨찾기를 가져온다
        if !bookmarks::file().exists() {
            let mut list = Vec::new();
            if bookmarks::import_chrome(&mut list).is_ok_and(|n| n > 0) {
                let _ = bookmarks::save(&list);
            }
        }
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                sh: Shared {
                    router, env: None, next_tab: 1,
                    bookmarks: bookmarks::load(), bm_stamp: bookmarks::modified(),
                    closed: Vec::new(), bar_visible: !bar_hidden_flag().exists(),
                    favicons: favicon::Cache::default(),
                },
                wins: Vec::new(),
                drag: None,
                last_active: None,
            })
        });

        // 창을 먼저 띄우고, WebView2 환경은 비동기로 만든다(체감 시작 속도).
        let sys_dpi = GetDpiForSystem() as i32;
        let hwnd = new_window(CW_USEDEFAULT, CW_USEDEFAULT, 1280 * sys_dpi / 96, 860 * sys_dpi / 96).ok_or_else(|| Error::from(E_FAIL))?;
        with_win(hwnd, |sh, w| w.create_tab(sh, start, None, 0, true));
        let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);
        with_win(hwnd, |_, w| {
            w.relayout();
            w.focus_content();
        });
        trace("window shown");
        if let Err(e) = start_env(router) {
            let text = format!("WebView2 런타임을 찾지 못했어요.\n\n{e}");
            MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(APP_NAME), MB_ICONERROR);
            return Err(e);
        }
        if flag("--installed") {
            install::after_install();
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            // 우리 창(주소창 포함)에 포커스가 있을 때의 단축키
            if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
                let root = GetAncestor(msg.hwnd, GA_ROOT);
                let ours = with_state(|s| s.wins.iter().any(|w| w.hwnd == root)).unwrap_or(false);
                let alt = msg.message == WM_SYSKEYDOWN || key_down(VK_MENU);
                if ours && let Some(cmd) = shortcut(msg.wParam.0 as u16, key_down(VK_CONTROL), key_down(VK_SHIFT), alt) {
                    post(root, WM_COMMAND, cmd as usize, 0);
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        STATE.with(|s| s.borrow_mut().take());
    }
    Ok(())
}

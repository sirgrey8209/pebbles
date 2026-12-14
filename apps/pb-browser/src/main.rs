//! pb-browser: WebView2 위에 얹은 최소 셸. 탭 + 즐겨찾기만 있다.
//!
//! 구조
//! - 창 하나. 탭바·툴바는 GDI로 직접 그리고, 주소창만 네이티브 EDIT를 쓴다.
//! - 탭마다 WebView2 컨트롤러 하나. 환경(브라우저 프로세스)은 모든 탭이 공유한다.
//! - WebView2 이벤트 콜백은 앱 상태를 직접 만지지 않고 PostMessage만 한다.
//!   상태 변경은 전부 창 프로시저에서 일어나므로 RefCell 재진입 문제가 생기지 않는다.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bookmarks;
mod url;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::OnceLock;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, ContainsFullScreenElementChangedEventHandler,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DocumentTitleChangedEventHandler, HistoryChangedEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, SourceChangedEventHandler,
    WindowCloseRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use bookmarks::Bookmark;

const APP_NAME: &str = "pb-browser";

// ── 메시지 ──────────────────────────────────────────────
const WM_TAB_EVENT: u32 = WM_APP + 1; // wparam = 탭 id, lparam = EV_*
const WM_ENV_READY: u32 = WM_APP + 2;
const WM_CTRL_CREATED: u32 = WM_APP + 3;
const WM_NEW_WINDOW: u32 = WM_APP + 4; // wparam = 연 탭 id

const EV_TITLE: isize = 1;
const EV_SOURCE: isize = 2;
const EV_HISTORY: isize = 3;
const EV_NAV_START: isize = 4;
const EV_NAV_DONE: isize = 5;
const EV_CLOSE: isize = 6;
const EV_FULLSCREEN: isize = 7;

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
const CMD_SELECT: u16 = 200; // 200..=207 = n번째, 208 = 마지막

const MENU_OPEN: u32 = 1000;
const MENU_DEL: u32 = 2000;
const MENU_TOGGLE: u32 = 3000;
const MENU_EDITFILE: u32 = 3001;

// ── 색 ─────────────────────────────────────────────────
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const C_STRIP: COLORREF = rgb(223, 225, 229);
const C_TAB_HOVER: COLORREF = rgb(234, 236, 239);
const C_STRIP_BTN_HOVER: COLORREF = rgb(205, 208, 213);
const C_WHITE: COLORREF = rgb(255, 255, 255);
const C_ADDR: COLORREF = rgb(240, 242, 244);
const C_BTN_HOVER: COLORREF = rgb(230, 232, 235);
const C_BTN_PRESS: COLORREF = rgb(214, 217, 221);
const C_TEXT: COLORREF = rgb(32, 33, 36);
const C_TEXT_DIM: COLORREF = rgb(80, 84, 90);
const C_ICON: COLORREF = rgb(68, 71, 74);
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

pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("pebbles")
        .join("browser")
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    None,
    Tab(usize),
    TabClose(usize),
    NewTab,
    Back,
    Fwd,
    Reload,
    Star,
    BmMenu,
}

struct Fonts {
    ui: HFONT,
    addr: HFONT,
    icon: HFONT,
    icon_small: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let px = |v: i32| -(v * dpi as i32 / 96);
        Fonts {
            ui: make_font("Segoe UI", px(12)),
            addr: make_font("Segoe UI", px(14)),
            icon: make_font(icon_face(), px(16)),
            icon_small: make_font(icon_face(), px(10)),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [self.ui, self.addr, self.icon, self.icon_small] {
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

struct Geom {
    strip_h: i32,
    chrome_h: i32,
    tab_w: i32,
    tabs: Vec<RECT>,
    closes: Vec<RECT>,
    newtab: RECT,
    back: RECT,
    fwd: RECT,
    reload: RECT,
    addr: RECT,
    star: RECT,
    bm: RECT,
    edit: RECT,
    content: RECT,
}

struct App {
    hwnd: HWND,
    edit: HWND,
    env: Option<ICoreWebView2Environment>,
    tabs: Vec<Tab>,
    active: usize,
    next_id: usize,
    dpi: u32,
    fonts: Fonts,
    edit_h: i32,
    bookmarks: Vec<Bookmark>,
    closed: Vec<String>,
    hover: Hit,
    pressed: Hit,
    tracking: bool,
    fullscreen: Option<(i32, WINDOWPLACEMENT)>,
    focus_edit: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static INBOX_ENV: RefCell<Option<Result<ICoreWebView2Environment>>> = const { RefCell::new(None) };
    static INBOX_CTRL: RefCell<Vec<(usize, Result<ICoreWebView2Controller>)>> = const { RefCell::new(Vec::new()) };
    static INBOX_NEWWIN: RefCell<Vec<(NewWin, bool)>> = const { RefCell::new(Vec::new()) };
    static ADDR_BRUSH: Cell<HBRUSH> = const { Cell::new(HBRUSH(std::ptr::null_mut())) };
}

/// 앱 상태를 빌린다. 이미 빌려져 있으면(재진입) None.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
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

// ── 단축키 ─────────────────────────────────────────────
fn shortcut(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<u16> {
    let k = VIRTUAL_KEY(vk);
    let ch = |c: u8| vk == c as u16;
    match (ctrl, shift, alt) {
        (true, false, false) => {
            if ch(b'T') { Some(CMD_NEWTAB) }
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

// ── App ────────────────────────────────────────────────
impl App {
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
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let (w, h) = (rc.right, rc.bottom);
        let z = RECT::default();
        if self.fullscreen.is_some() {
            return Geom {
                strip_h: 0, chrome_h: 0, tab_w: 0, tabs: vec![], closes: vec![],
                newtab: z, back: z, fwd: z, reload: z, addr: z, star: z, bm: z, edit: z,
                content: rc,
            };
        }
        let s = |v| self.s(v);
        let strip_h = s(38);
        let tool_h = s(42);
        let chrome_h = strip_h + tool_h + 1;

        let n = self.tabs.len().max(1) as i32;
        let avail = w - s(8) - s(44);
        let tab_w = (avail / n).clamp(s(56), s(240));
        let (top, bottom) = (s(6), strip_h);
        let mid = (top + bottom) / 2;
        let mut tabs = Vec::with_capacity(self.tabs.len());
        let mut closes = Vec::with_capacity(self.tabs.len());
        for i in 0..self.tabs.len() as i32 {
            let left = s(8) + i * tab_w;
            let r = RECT { left, top, right: left + tab_w, bottom };
            closes.push(RECT { left: r.right - s(30), top: mid - s(10), right: r.right - s(10), bottom: mid + s(10) });
            tabs.push(r);
        }
        let nx = (s(8) + self.tabs.len() as i32 * tab_w + s(6)).min(w - s(36));
        let newtab = RECT { left: nx, top: mid - s(14), right: nx + s(28), bottom: mid + s(14) };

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
        let content = RECT { left: 0, top: chrome_h, right: w, bottom: h.max(chrome_h) };
        Geom { strip_h, chrome_h, tab_w, tabs, closes, newtab, back, fwd, reload, addr, star, bm, edit, content }
    }

    fn close_visible(&self, g: &Geom, i: usize) -> bool {
        i == self.active || g.tab_w >= self.s(96)
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let g = self.geom();
        let p = POINT { x, y };
        let inr = |r: &RECT| unsafe { PtInRect(r, p).as_bool() };
        for i in 0..g.tabs.len() {
            if self.close_visible(&g, i) && inr(&g.closes[i]) {
                return Hit::TabClose(i);
            }
            if inr(&g.tabs[i]) {
                return Hit::Tab(i);
            }
        }
        for (r, h) in [
            (&g.newtab, Hit::NewTab), (&g.back, Hit::Back), (&g.fwd, Hit::Fwd),
            (&g.reload, Hit::Reload), (&g.star, Hit::Star), (&g.bm, Hit::BmMenu),
        ] {
            if inr(r) {
                return h;
            }
        }
        Hit::None
    }

    fn invalidate_chrome(&self) {
        let g = self.geom();
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
            rc.bottom = g.chrome_h;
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

    // ── 탭 ──
    fn create_tab(&mut self, url: Option<String>, newwin: Option<NewWin>, at: usize, activate: bool) {
        let id = self.next_id;
        self.next_id += 1;
        let at = at.min(self.tabs.len());
        self.tabs.insert(at, Tab {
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
        });
        if self.tabs.len() == 1 {
            self.active = 0;
        } else if at <= self.active {
            self.active += 1;
        }
        self.start_controller(id);
        if activate {
            self.active = at;
            self.on_active_changed();
        } else {
            self.invalidate_chrome();
        }
    }

    fn start_controller(&self, id: usize) {
        let Some(env) = &self.env else { return };
        let hwnd = self.hwnd;
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, c| {
            let r = hr.and_then(|_| c.ok_or_else(|| Error::from(E_POINTER)));
            INBOX_CTRL.with(|q| q.borrow_mut().push((id, r)));
            post(hwnd, WM_CTRL_CREATED, 0, 0);
            Ok(())
        }));
        unsafe {
            if let Err(e) = env.CreateCoreWebView2Controller(hwnd, &handler) {
                INBOX_CTRL.with(|q| q.borrow_mut().push((id, Err(e))));
                post(hwnd, WM_CTRL_CREATED, 0, 0);
            }
        }
    }

    fn on_env_ready(&mut self, env: ICoreWebView2Environment) {
        trace("env ready");
        self.env = Some(env);
        let ids: Vec<usize> = self.tabs.iter().filter(|t| t.ctrl.is_none()).map(|t| t.id).collect();
        for id in ids {
            self.start_controller(id);
        }
    }

    fn on_ctrl_created(&mut self) {
        let items: Vec<_> = INBOX_CTRL.with(|q| q.borrow_mut().drain(..).collect());
        trace("controller created");
        for (id, r) in items {
            match (self.idx(id), r) {
                (Some(i), Ok(c)) => {
                    if let Err(e) = self.setup_tab(i, c) {
                        self.tabs[i].title = format!("오류: {e}");
                    }
                }
                (Some(i), Err(e)) => {
                    self.tabs[i].title = format!("오류: {e}");
                    self.tabs[i].loading = false;
                }
                (None, Ok(c)) => unsafe {
                    let _ = c.Close();
                },
                (None, Err(_)) => {}
            }
        }
        self.show_active();
        self.invalidate_chrome();
    }

    fn setup_tab(&mut self, i: usize, c: ICoreWebView2Controller) -> Result<()> {
        let hwnd = self.hwnd;
        let id = self.tabs[i].id;
        let ev = move |kind: isize| move || post(hwnd, WM_TAB_EVENT, id, kind);
        unsafe {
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

            // 새 창 요청(target=_blank, window.open) → 새 탭. 지연(deferral)을 걸어 두고
            // 탭의 WebView가 만들어지면 그것을 NewWindow로 넘긴다(opener 관계 유지 → 로그인 팝업 동작).
            wv.add_NewWindowRequested(&NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let def = args.GetDeferral()?;
                    let activate = !async_key_down(VK_CONTROL);
                    INBOX_NEWWIN.with(|q| q.borrow_mut().push(((args, def), activate)));
                    post(hwnd, WM_NEW_WINDOW, id, 0);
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
                    post(hwnd, WM_COMMAND, cmd as usize, 0);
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
                if j != self.active {
                    if let Some(c) = &t.ctrl {
                        let _ = c.SetIsVisible(false);
                    }
                }
            }
        }
    }

    fn on_active_changed(&mut self) {
        self.show_active();
        self.sync_edit(true);
        self.update_title();
        if let Some(t) = self.cur() {
            unsafe {
                if url::display(&t.url).is_empty() && t.pending_new.is_none() {
                    self.focus_address();
                } else if let Some(c) = &t.ctrl {
                    let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                }
            }
        }
        self.invalidate_chrome();
    }

    fn activate(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            self.on_active_changed();
        }
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(i);
        if !url::display(&tab.url).is_empty() {
            self.closed.push(tab.url.clone());
            if self.closed.len() > 30 {
                self.closed.remove(0);
            }
        }
        unsafe {
            if let Some(c) = &tab.ctrl {
                let _ = c.Close();
            }
            if let Some((args, def)) = &tab.pending_new {
                let _ = args.SetHandled(true);
                let _ = def.Complete();
            }
        }
        if self.tabs.is_empty() {
            post(self.hwnd, WM_CLOSE, 0, 0);
            return;
        }
        if i < self.active {
            self.active -= 1;
            self.invalidate_chrome();
        } else if i == self.active {
            self.active = i.min(self.tabs.len() - 1);
            self.on_active_changed();
        } else {
            self.invalidate_chrome();
        }
    }

    fn on_tab_event(&mut self, id: usize, ev: isize) -> Option<bool> {
        let i = self.idx(id)?;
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
                    self.tabs[i].url = read_wstr(|p| wv.Source(p));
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
                    self.close_tab(i);
                    return None;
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

    fn on_new_window(&mut self, opener: usize) {
        let items: Vec<_> = INBOX_NEWWIN.with(|q| q.borrow_mut().drain(..).collect());
        let mut at = self.idx(opener).map_or(self.tabs.len(), |i| i + 1);
        for (nw, activate) in items {
            self.create_tab(None, Some(nw), at, activate);
            at += 1;
        }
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
        self.invalidate_chrome();
    }

    // ── 즐겨찾기 ──
    fn is_bookmarked(&self, u: &str) -> bool {
        !u.is_empty() && self.bookmarks.iter().any(|b| b.url == u)
    }

    fn toggle_bookmark(&mut self) {
        let Some(t) = self.cur() else { return };
        let u = url::display(&t.url).to_string();
        if u.is_empty() {
            return;
        }
        let title = t.label().to_string();
        self.bookmarks = bookmarks::load();
        if let Some(p) = self.bookmarks.iter().position(|b| b.url == u) {
            self.bookmarks.remove(p);
        } else {
            self.bookmarks.push(Bookmark { title, url: u });
        }
        let _ = bookmarks::save(&self.bookmarks);
        self.invalidate_chrome();
    }

    fn open_url(&mut self, u: String, new_tab: bool) {
        if new_tab {
            let at = self.active + 1;
            self.create_tab(Some(u), None, at, false);
        } else {
            self.navigate_active(u);
        }
    }

    // ── 명령 ──
    fn command(&mut self, id: u16) {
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
                CMD_STAR => self.toggle_bookmark(),
                CMD_NEWTAB => {
                    let n = self.tabs.len();
                    self.create_tab(None, None, n, true);
                }
                CMD_CLOSE_TAB => self.close_tab(self.active),
                CMD_REOPEN => {
                    if let Some(u) = self.closed.pop() {
                        let at = self.active + 1;
                        self.create_tab(Some(u), None, at, true);
                    }
                }
                CMD_NEXT if !self.tabs.is_empty() => self.activate((self.active + 1) % self.tabs.len()),
                CMD_PREV if !self.tabs.is_empty() => self.activate((self.active + self.tabs.len() - 1) % self.tabs.len()),
                CMD_FOCUS_ADDR => self.focus_address(),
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

    fn click(&mut self, h: Hit) {
        match h {
            Hit::NewTab => self.command(CMD_NEWTAB),
            Hit::Back => self.command(CMD_BACK),
            Hit::Fwd => self.command(CMD_FWD),
            Hit::Reload => self.command(CMD_RELOAD),
            Hit::Star => self.command(CMD_STAR),
            Hit::TabClose(i) => self.close_tab(i),
            Hit::BmMenu => post(self.hwnd, WM_COMMAND, CMD_BMMENU as usize, 0),
            Hit::Tab(_) | Hit::None => {}
        }
    }

    // ── 그리기 ──
    fn paint(&self, hdc: HDC) {
        let g = self.geom();
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
            fill(hdc, &g.content, C_WHITE); // WebView가 아직 없을 때 보이는 영역
            if g.chrome_h == 0 || rc.right <= 0 {
                return;
            }
            let w = rc.right;
            let mdc = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, g.chrome_h);
            let old_bmp = SelectObject(mdc, bmp.into());
            SetBkMode(mdc, TRANSPARENT);
            let s = |v| self.s(v);

            // 탭 줄
            fill(mdc, &RECT { left: 0, top: 0, right: w, bottom: g.strip_h }, C_STRIP);
            for (i, t) in self.tabs.iter().enumerate() {
                let r = g.tabs[i];
                let active = i == self.active;
                let hovered = matches!(self.hover, Hit::Tab(j) | Hit::TabClose(j) if j == i);
                if active {
                    round(mdc, &RECT { bottom: r.bottom + s(10), ..r }, C_WHITE, s(8));
                } else if hovered {
                    round(mdc, &RECT { left: r.left + s(2), top: r.top + s(2), right: r.right - s(2), bottom: r.bottom - s(4) }, C_TAB_HOVER, s(6));
                } else {
                    let next_active = i + 1 == self.active;
                    let next_hover = matches!(self.hover, Hit::Tab(j) | Hit::TabClose(j) if j == i + 1);
                    if i + 1 < self.tabs.len() && !next_active && !next_hover {
                        fill(mdc, &RECT { left: r.right - 1, top: r.top + s(9), right: r.right, bottom: r.bottom - s(9) }, C_SEP);
                    }
                }
                let close = self.close_visible(&g, i);
                let mut tr = RECT { left: r.left + s(12), top: r.top, right: if close { g.closes[i].left - s(2) } else { r.right - s(8) }, bottom: r.bottom };
                let label = if t.loading { format!("◌ {}", t.label()) } else { t.label().to_string() };
                text(mdc, &label, &mut tr, self.fonts.ui, if active { C_TEXT } else { C_TEXT_DIM },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                if close {
                    let cr = g.closes[i];
                    if self.hover == Hit::TabClose(i) {
                        round(mdc, &cr, if active { C_BTN_HOVER } else { C_STRIP_BTN_HOVER }, cr.right - cr.left);
                    }
                    let mut cr2 = cr;
                    text(mdc, G_CLOSE, &mut cr2, self.fonts.icon_small, C_ICON, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
            }
            self.button(mdc, &g.newtab, G_ADD, Hit::NewTab, true, C_STRIP_BTN_HOVER, C_ICON);

            // 툴바
            fill(mdc, &RECT { left: 0, top: g.strip_h, right: w, bottom: g.chrome_h - 1 }, C_WHITE);
            fill(mdc, &RECT { left: 0, top: g.chrome_h - 1, right: w, bottom: g.chrome_h }, C_LINE);
            let t = self.cur();
            self.button(mdc, &g.back, G_BACK, Hit::Back, t.is_some_and(|t| t.can_back), C_BTN_HOVER, C_ICON);
            self.button(mdc, &g.fwd, G_FWD, Hit::Fwd, t.is_some_and(|t| t.can_fwd), C_BTN_HOVER, C_ICON);
            let loading = t.is_some_and(|t| t.loading);
            self.button(mdc, &g.reload, if loading { G_STOP } else { G_RELOAD }, Hit::Reload, t.is_some_and(|t| t.wv.is_some()), C_BTN_HOVER, C_ICON);
            round(mdc, &g.addr, C_ADDR, g.addr.bottom - g.addr.top);
            let marked = t.is_some_and(|t| self.is_bookmarked(url::display(&t.url)));
            let has_url = t.is_some_and(|t| !url::display(&t.url).is_empty());
            self.button(mdc, &g.star, if marked { G_STAR_FILL } else { G_STAR }, Hit::Star, has_url, C_BTN_PRESS, if marked { C_STAR } else { C_ICON });
            self.button(mdc, &g.bm, G_BMLIST, Hit::BmMenu, true, C_BTN_HOVER, C_ICON);

            let _ = BitBlt(hdc, 0, 0, w, g.chrome_h, Some(mdc), 0, 0, SRCCOPY);
            SelectObject(mdc, old_bmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mdc);
        }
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

fn text(dc: HDC, s: &str, r: &mut RECT, font: HFONT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    let mut w: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let of = SelectObject(dc, font.into());
        SetTextColor(dc, c);
        DrawTextW(dc, &mut w, r, fmt);
        SelectObject(dc, of);
    }
}

// ── 즐겨찾기 메뉴 (모달 루프가 돌므로 앱 상태를 빌리지 않은 채로 띄운다) ──
fn bookmark_menu(hwnd: HWND) {
    let Some((list, cur, marked, pt)) = with_app(|a| {
        a.bookmarks = bookmarks::load();
        let g = a.geom();
        let mut pt = POINT { x: g.bm.right, y: g.bm.bottom };
        unsafe {
            let _ = ClientToScreen(hwnd, &mut pt);
        }
        let cur = a.cur().map(|t| url::display(&t.url).to_string()).unwrap_or_default();
        let marked = a.is_bookmarked(&cur);
        (a.bookmarks.clone(), cur, marked, pt)
    }) else {
        return;
    };
    let label = |s: &str| {
        let mut t: String = s.chars().take(60).collect();
        if s.chars().count() > 60 {
            t.push('…');
        }
        HSTRING::from(t.replace('&', "&&"))
    };
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let Ok(del) = CreatePopupMenu() else { return };
        if list.is_empty() {
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w!("(즐겨찾기 없음)"));
        }
        for (i, b) in list.iter().enumerate() {
            let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN as usize + i, &label(&b.title));
            let _ = AppendMenuW(del, MF_STRING, MENU_DEL as usize + i, &label(&b.title));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let toggle = if marked { w!("현재 페이지 즐겨찾기 해제\tCtrl+D") } else { w!("현재 페이지 즐겨찾기 추가\tCtrl+D") };
        let _ = AppendMenuW(menu, if cur.is_empty() { MF_STRING | MF_GRAYED } else { MF_STRING }, MENU_TOGGLE as usize, toggle);
        let _ = AppendMenuW(menu, if list.is_empty() { MF_POPUP | MF_GRAYED } else { MF_POPUP }, del.0 as usize, w!("삭제"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_EDITFILE as usize, w!("즐겨찾기 파일 편집…"));
        let r = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN, pt.x, pt.y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu); // 하위 메뉴도 함께 해제된다
        r.0 as u32
    };
    let new_tab = key_down(VK_CONTROL);
    match cmd {
        0 => {}
        MENU_TOGGLE => {
            with_app(|a| a.toggle_bookmark());
        }
        MENU_EDITFILE => {
            let path = bookmarks::file();
            if !path.exists() {
                let _ = bookmarks::save(&list);
            }
            unsafe {
                ShellExecuteW(Some(hwnd), w!("open"), w!("notepad.exe"), &HSTRING::from(path.as_os_str()), PCWSTR::null(), SW_SHOWNORMAL);
            }
        }
        c if (MENU_DEL..MENU_DEL + list.len() as u32).contains(&c) => {
            let target = list[(c - MENU_DEL) as usize].url.clone();
            with_app(|a| {
                a.bookmarks = bookmarks::load();
                a.bookmarks.retain(|b| b.url != target);
                let _ = bookmarks::save(&a.bookmarks);
                a.invalidate_chrome();
            });
        }
        c if (MENU_OPEN..MENU_OPEN + list.len() as u32).contains(&c) => {
            let u = list[(c - MENU_OPEN) as usize].url.clone();
            with_app(|a| a.open_url(u, new_tab));
        }
        _ => {}
    }
}

// ── 전체 화면 (SetWindowPos가 WM_SIZE를 동기 호출하므로 앱 상태 밖에서 한다) ──
fn set_fullscreen(hwnd: HWND, on: bool) {
    let saved = with_app(|a| {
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
    with_app(|a| a.relayout());
}

// ── 창 프로시저 ────────────────────────────────────────
fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wp.0 & 0xFFFF) as u16;
                match id {
                    ID_EDIT => return DefWindowProcW(hwnd, msg, wp, lp),
                    CMD_BMMENU => bookmark_menu(hwnd),
                    CMD_FULLSCREEN => {
                        let on = with_app(|a| a.fullscreen.is_none()).unwrap_or(false);
                        set_fullscreen(hwnd, on);
                    }
                    _ => {
                        with_app(|a| a.command(id));
                    }
                }
                return LRESULT(0);
            }
            WM_TAB_EVENT => {
                if let Some(Some(fs)) = with_app(|a| a.on_tab_event(wp.0, lp.0)) {
                    set_fullscreen(hwnd, fs);
                }
                return LRESULT(0);
            }
            WM_ENV_READY => {
                match INBOX_ENV.with(|e| e.borrow_mut().take()) {
                    Some(Ok(env)) => {
                        with_app(|a| a.on_env_ready(env));
                    }
                    Some(Err(e)) => {
                        let text = format!("WebView2 런타임을 시작하지 못했어요.\n\n{e}");
                        MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(APP_NAME), MB_ICONERROR);
                        let _ = DestroyWindow(hwnd);
                    }
                    None => {}
                }
                return LRESULT(0);
            }
            WM_CTRL_CREATED => {
                with_app(|a| a.on_ctrl_created());
                return LRESULT(0);
            }
            WM_NEW_WINDOW => {
                with_app(|a| a.on_new_window(wp.0));
                return LRESULT(0);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                with_app(|a| a.paint(hdc));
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
                with_app(|a| a.relayout());
                return LRESULT(0);
            }
            WM_MOVE | WM_MOVING => {
                with_app(|a| {
                    if let Some(c) = a.cur().and_then(|t| t.ctrl.as_ref()) {
                        let _ = c.NotifyParentWindowPositionChanged();
                    }
                });
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 >> 16) as u32 & 0xFFFF;
                with_app(|a| a.set_dpi(dpi));
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                with_app(|a| a.relayout());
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
                with_app(|a| {
                    if !a.tracking {
                        let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut tme);
                        a.tracking = true;
                    }
                    let h = a.hit(x, y);
                    if h != a.hover {
                        a.hover = h;
                        a.invalidate_chrome();
                    }
                });
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                with_app(|a| {
                    a.tracking = false;
                    if a.hover != Hit::None {
                        a.hover = Hit::None;
                        a.invalidate_chrome();
                    }
                });
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lp);
                with_app(|a| match a.hit(x, y) {
                    Hit::Tab(i) => a.activate(i),
                    Hit::None => {}
                    h => {
                        a.pressed = h;
                        SetCapture(hwnd);
                        a.invalidate_chrome();
                    }
                });
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                let _ = ReleaseCapture();
                with_app(|a| {
                    let p = std::mem::replace(&mut a.pressed, Hit::None);
                    if p != Hit::None && a.hit(x, y) == p {
                        a.click(p);
                    }
                    a.invalidate_chrome();
                });
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                let (x, y) = lparam_xy(lp);
                with_app(|a| {
                    if y < a.geom().strip_h && a.hit(x, y) == Hit::None {
                        a.command(CMD_NEWTAB);
                    }
                });
                return LRESULT(0);
            }
            WM_MBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                with_app(|a| {
                    if let Hit::Tab(i) | Hit::TabClose(i) = a.hit(x, y) {
                        a.close_tab(i);
                    }
                });
                return LRESULT(0);
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    with_app(|a| a.focus_edit = GetFocus() == a.edit);
                }
            }
            WM_SETFOCUS => {
                with_app(|a| {
                    if a.focus_edit || a.cur().is_none_or(|t| t.ctrl.is_none()) {
                        let _ = SetFocus(Some(a.edit));
                    } else if let Some(c) = a.cur().and_then(|t| t.ctrl.as_ref()) {
                        let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                    }
                });
                return LRESULT(0);
            }
            WM_DESTROY => {
                let ctrls: Vec<ICoreWebView2Controller> = with_app(|a| {
                    a.tabs.drain(..).filter_map(|t| t.ctrl).collect()
                })
                .unwrap_or_default();
                for c in ctrls {
                    let _ = c.Close();
                }
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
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

fn start_env(hwnd: HWND) -> Result<()> {
    let dir = HSTRING::from(data_dir().join("WebView2").as_os_str());
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
        let r = hr.and_then(|_| env.ok_or_else(|| Error::from(E_POINTER)));
        INBOX_ENV.with(|e| *e.borrow_mut() = Some(r));
        post(hwnd, WM_ENV_READY, 0, 0);
        Ok(())
    }));
    unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &dir, None::<&ICoreWebView2EnvironmentOptions>, &handler) }
}

fn main() -> Result<()> {
    trace("main");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let icc = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_STANDARD_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        ADDR_BRUSH.set(CreateSolidBrush(C_ADDR));

        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("PbBrowserWindow");
        // 앱 아이콘 = exe 리소스 1번 (build.rs가 넣는다). 없으면 기본 아이콘
        let app_icon = |cx, cy| {
            LoadImageW(Some(hinst), PCWSTR(1 as *const u16), IMAGE_ICON, GetSystemMetrics(cx), GetSystemMetrics(cy), LR_DEFAULTCOLOR)
                .map(|h| HICON(h.0))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))
                .unwrap_or_default()
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: app_icon(SM_CXICON, SM_CYICON),
            hIconSm: app_icon(SM_CXSMICON, SM_CYSMICON),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let sys_dpi = GetDpiForSystem() as i32;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), class, &HSTRING::from(APP_NAME),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT, CW_USEDEFAULT, 1280 * sys_dpi / 96, 860 * sys_dpi / 96,
            None, None, Some(hinst), None,
        )?;
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EDIT"), PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0, 0, 0, 0, Some(hwnd), Some(HMENU(ID_EDIT as usize as *mut _)), Some(hinst), None,
        )?;
        let _ = SetWindowSubclass(edit, Some(edit_proc), 1, 0);
        SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(w!("검색어 또는 주소 입력").as_ptr() as isize)));

        let dpi = GetDpiForWindow(hwnd).max(96);
        let mut app = App {
            hwnd, edit, env: None, tabs: Vec::new(), active: 0, next_id: 1, dpi,
            fonts: Fonts::new(dpi), edit_h: 20, bookmarks: bookmarks::load(), closed: Vec::new(),
            hover: Hit::None, pressed: Hit::None, tracking: false, fullscreen: None, focus_edit: false,
        };
        app.set_dpi(dpi);
        APP.with(|a| *a.borrow_mut() = Some(app));

        // 창을 먼저 띄우고, WebView2 환경은 비동기로 만든다(체감 시작 속도).
        let start = std::env::args().nth(1).and_then(|a| url::resolve(&a));
        with_app(|a| {
            a.create_tab(start, None, 0, true);
            a.relayout();
        });
        let _ = ShowWindow(hwnd, SW_SHOWDEFAULT);
        trace("window shown");
        if let Err(e) = start_env(hwnd) {
            let text = format!("WebView2 런타임을 찾지 못했어요.\n\n{e}");
            MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(APP_NAME), MB_ICONERROR);
            return Err(e);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            // 우리 창(주소창 포함)에 포커스가 있을 때의 단축키
            if (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN)
                && (msg.hwnd == hwnd || IsChild(hwnd, msg.hwnd).as_bool())
            {
                let alt = msg.message == WM_SYSKEYDOWN || key_down(VK_MENU);
                if let Some(cmd) = shortcut(msg.wParam.0 as u16, key_down(VK_CONTROL), key_down(VK_SHIFT), alt) {
                    post(hwnd, WM_COMMAND, cmd as usize, 0);
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        APP.with(|a| a.borrow_mut().take());
    }
    Ok(())
}

//! 창 두 개: 진행 창(압축 풀기·압축하기, 암호 입력 겸용)과 옵션 창(실행만 했을 때)
//!
//! Win32 기본 컨트롤만 쓴다(정적 글자·진행 막대·버튼·입력란·콤보). 그래서 창 코드가 exe를 거의 키우지 않는다.
//! 진행 창은 작업이 0.4초 안에 끝나면 아예 나타나지 않는다(작은 압축 파일은 깜빡임 없이 끝).

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

use crate::extract::{self, Mode};
use crate::job::{Ctx, Error, Progress, Prompt};
use crate::util::{self, settings};

// 정적 글자 스타일 (windows 크레이트에서는 SystemServices 기능에 들어 있어 직접 둔다)
const SS_LEFT: u32 = 0;
const SS_NOPREFIX: u32 = 0x80;
const SS_ENDELLIPSIS: u32 = 0x4000;

const WM_DONE: u32 = WM_APP + 1;
const WM_ASK_PW: u32 = WM_APP + 2;
const TIMER_TICK: usize = 1;
const SHOW_AFTER_MS: u128 = 400;

const ID_LABEL: i32 = 100;
const ID_BAR: i32 = 101;
const ID_DETAIL: i32 = 102;
const ID_EDIT: i32 = 103;

// 옵션 창
const ID_STATUS: i32 = 200;
const ID_REGISTER: i32 = 201;
const ID_UNREGISTER: i32 = 202;
const ID_LEVEL: i32 = 203;
const ID_OPEN_AFTER: i32 = 204;
const ID_MCP: i32 = 205;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Extract,
    Compress,
}

// ---------- 공용 ----------

fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn message_font(dpi: u32) -> HFONT {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut _),
            0,
            dpi,
        );
        CreateFontIndirectW(&ncm.lfMessageFont)
    }
}

struct Layout {
    parent: HWND,
    dpi: u32,
    font: HFONT,
}

impl Layout {
    fn add(&self, class: PCWSTR, text: &str, style: u32, id: i32, x: i32, y: i32, w: i32, h: i32) -> HWND {
        let d = self.dpi;
        unsafe {
            let ex = if class == w!("EDIT") { WS_EX_CLIENTEDGE } else { WINDOW_EX_STYLE(0) };
            let hwnd = CreateWindowExW(
                ex,
                class,
                &HSTRING::from(text),
                WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
                scale(x, d),
                scale(y, d),
                scale(w, d),
                scale(h, d),
                Some(self.parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
            .unwrap_or_default();
            SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1)));
            hwnd
        }
    }
}

fn item(parent: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(parent), id).unwrap_or_default() }
}

fn set_text(h: HWND, s: &str) {
    unsafe {
        let _ = SetWindowTextW(h, &HSTRING::from(s));
    }
}

fn get_text(h: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(h);
        let mut buf = vec![0u16; n as usize + 1];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

fn show(h: HWND, on: bool) {
    unsafe {
        let _ = ShowWindow(h, if on { SW_SHOW } else { SW_HIDE });
    }
}

/// 커서가 있는 모니터 가운데에 놓을 창 위치·크기 (클라이언트 크기 기준)
fn place(client_w: i32, client_h: i32, style: WINDOW_STYLE) -> (i32, i32, i32, i32, u32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut dpi_x = 96;
        let mut dpi_y = 96;
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let mut r = RECT { left: 0, top: 0, right: scale(client_w, dpi_x), bottom: scale(client_h, dpi_x) };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi_x);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let wa = mi.rcWork;
        let x = wa.left + (wa.right - wa.left - w) / 2;
        let y = wa.top + (wa.bottom - wa.top - h) / 2;
        (x, y, w, h, dpi_x)
    }
}

fn register_class(name: PCWSTR, proc: WNDPROC) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: hinst.into(),
            lpszClassName: name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(hinst.into()), PCWSTR(1 as _)).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

fn init_controls() {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);
    }
}

/// 정적 글자 배경을 창 배경(흰색)과 맞춘다
fn ctl_color(wparam: WPARAM) -> LRESULT {
    unsafe {
        let hdc = HDC(wparam.0 as *mut _);
        SetBkColor(hdc, COLORREF(GetSysColor(COLOR_WINDOW)));
        LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
    }
}

/// 메시지 루프 한 바퀴 (Tab·Enter·Esc가 대화 상자처럼 동작하게)
fn pump(hwnd: HWND) -> bool {
    unsafe {
        let mut msg = MSG::default();
        if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
            return false;
        }
        if !IsDialogMessageW(hwnd, &msg).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        true
    }
}

// ---------- 진행 창 ----------

struct ProgressUi {
    prog: Arc<Progress>,
    start: Instant,
    shown: bool,
    pw_mode: bool,
    cancelling: bool,
}

thread_local! {
    static PUI: RefCell<Option<ProgressUi>> = const { RefCell::new(None) };
    /// 암호 입력 결과: Some(Some(암호)) 확인, Some(None) 취소
    static PW_ANSWER: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
}

struct PwRequest {
    archive: String,
    wrong: bool,
}

/// 작업 스레드 → 진행 창에 암호 묻기 (창 스레드가 답할 때까지 기다린다)
struct GuiPrompt {
    hwnd: isize,
}

impl Prompt for GuiPrompt {
    fn ask(&self, archive: &str, wrong: bool) -> crate::job::Result<String> {
        let req = PwRequest { archive: archive.to_string(), wrong };
        let mut answer: Option<String> = None;
        unsafe {
            SendMessageW(
                HWND(self.hwnd as *mut _),
                WM_ASK_PW,
                Some(WPARAM(&req as *const PwRequest as usize)),
                Some(LPARAM(&mut answer as *mut Option<String> as isize)),
            );
        }
        answer.ok_or(Error::Cancelled)
    }
}

struct Summary {
    outputs: Vec<PathBuf>,
    errors: Vec<String>,
    warnings: Vec<String>,
    cancelled: bool,
}

pub fn run_job(kind: Kind, paths: Vec<PathBuf>) {
    init_controls();
    register_class(w!("PbZipProgress"), Some(progress_proc));
    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    let (x, y, w, h, dpi) = place(440, 124, style);
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("PbZipProgress"),
            w!("pb-zip"),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            None,
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        util::error_box("창을 만들지 못했어요");
        return;
    };
    let font = message_font(dpi);
    let l = Layout { parent: hwnd, dpi, font };
    let first = if kind == Kind::Extract { "압축 푸는 중…" } else { "압축하는 중…" };
    l.add(w!("STATIC"), first, SS_LEFT | SS_ENDELLIPSIS | SS_NOPREFIX, ID_LABEL, 16, 14, 408, 20);
    l.add(w!("msctls_progress32"), "", 0, ID_BAR, 16, 42, 408, 16);
    l.add(w!("EDIT"), "", (ES_PASSWORD as u32) | (ES_AUTOHSCROLL as u32) | WS_TABSTOP.0, ID_EDIT, 16, 40, 408, 24);
    l.add(w!("STATIC"), "", SS_LEFT | SS_NOPREFIX, ID_DETAIL, 16, 74, 200, 20);
    l.add(w!("BUTTON"), "확인", (BS_DEFPUSHBUTTON as u32) | WS_TABSTOP.0, IDOK.0, 224, 82, 96, 28);
    l.add(w!("BUTTON"), "취소", (BS_PUSHBUTTON as u32) | WS_TABSTOP.0, IDCANCEL.0, 328, 82, 96, 28);
    show(item(hwnd, ID_EDIT), false);
    show(item(hwnd, IDOK.0), false);
    unsafe {
        SendMessageW(item(hwnd, ID_BAR), PBM_SETRANGE32, Some(WPARAM(0)), Some(LPARAM(1000)));
        SetTimer(Some(hwnd), TIMER_TICK, 100, None);
    }

    let prog = Arc::new(Progress::default());
    PUI.with(|u| {
        *u.borrow_mut() = Some(ProgressUi { prog: prog.clone(), start: Instant::now(), shown: false, pw_mode: false, cancelling: false })
    });

    let summary: Arc<Mutex<Option<Summary>>> = Arc::new(Mutex::new(None));
    let worker = {
        let (prog, summary, hwnd_v) = (prog.clone(), summary.clone(), hwnd.0 as isize);
        std::thread::spawn(move || {
            let prompt = GuiPrompt { hwnd: hwnd_v };
            let ctx = Ctx::new(&prog, &prompt);
            let s = match kind {
                Kind::Extract => extract_batch(&paths, &ctx),
                Kind::Compress => compress_batch(&paths, &ctx),
            };
            *summary.lock().unwrap() = Some(s);
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_v as *mut _)), WM_DONE, WPARAM(0), LPARAM(0));
            }
        })
    };

    while pump(hwnd) {}
    let _ = worker.join();
    unsafe {
        let _ = DeleteObject(font.into());
    }
    if let Some(s) = summary.lock().unwrap().take() {
        report(kind, s);
    }
}

fn extract_batch(paths: &[PathBuf], ctx: &Ctx) -> Summary {
    let mut s = Summary { outputs: vec![], errors: vec![], warnings: vec![], cancelled: false };
    let n = paths.len();
    for (i, p) in paths.iter().enumerate() {
        let name = extract::display_name(p);
        let count = if n > 1 { format!(" ({}/{n})", i + 1) } else { String::new() };
        ctx.prog.set_label(format!("압축 푸는 중{count} · {name}"));
        ctx.prog.reset(0);
        match extract::extract(p, None, Mode::Smart, ctx) {
            Ok(o) => {
                s.warnings.extend(o.warnings.into_iter().map(|w| format!("{name} › {w}")));
                s.outputs.push(o.path);
            }
            Err(Error::Cancelled) => {
                s.cancelled = true;
                break;
            }
            Err(e) => s.errors.push(format!("{name}: {e}")),
        }
    }
    s
}

fn compress_batch(paths: &[PathBuf], ctx: &Ctx) -> Summary {
    let mut s = Summary { outputs: vec![], errors: vec![], warnings: vec![], cancelled: false };
    let out = crate::compress::default_output(paths);
    let label = match &out {
        Ok(p) => format!("압축하는 중 · {}", extract::display_name(p)),
        Err(_) => "압축하는 중…".into(),
    };
    ctx.prog.set_label(label);
    match out.and_then(|o| crate::compress::compress(paths, Some(o), settings::level(), ctx)) {
        Ok(o) => {
            s.warnings = o.warnings;
            s.outputs.push(o.path);
        }
        Err(Error::Cancelled) => s.cancelled = true,
        Err(e) => s.errors.push(e.to_string()),
    }
    s
}

fn report(kind: Kind, s: Summary) {
    if !s.errors.is_empty() || !s.warnings.is_empty() {
        let mut text = String::new();
        if !s.errors.is_empty() {
            text += if kind == Kind::Extract { "풀지 못한 압축 파일이 있어요.\n\n" } else { "압축하지 못했어요.\n\n" };
            for e in s.errors.iter().take(10) {
                text += &format!("· {e}\n");
            }
        }
        if !s.warnings.is_empty() {
            if !text.is_empty() {
                text += "\n";
            }
            text += &format!("일부 파일에 문제가 있었어요 ({}개).\n\n", s.warnings.len());
            for w in s.warnings.iter().take(10) {
                text += &format!("· {w}\n");
            }
            if s.warnings.len() > 10 {
                text += &format!("… 외 {}개\n", s.warnings.len() - 10);
            }
        }
        util::error_box(text.trim_end());
    }
    if kind == Kind::Extract && !s.cancelled && settings::open_after() {
        if let Some(p) = s.outputs.last() {
            open_in_explorer(p);
        }
    }
}

/// 폴더면 열고, 파일이면 그 파일을 선택한 채로 상위 폴더를 연다
fn open_in_explorer(p: &std::path::Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    let (file, params) = if p.is_dir() {
        (p.display().to_string(), String::new())
    } else {
        ("explorer.exe".to_string(), format!("/select,\"{}\"", p.display()))
    };
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(file), &HSTRING::from(params), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn with_ui<R>(f: impl FnOnce(&mut ProgressUi) -> R) -> Option<R> {
    PUI.with(|u| u.borrow_mut().as_mut().map(f))
}

fn reveal(hwnd: HWND) {
    let first = with_ui(|ui| !std::mem::replace(&mut ui.shown, true)).unwrap_or(false);
    if first {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

fn tick(hwnd: HWND) {
    let Some((prog, start, shown, pw_mode, cancelling)) =
        with_ui(|ui| (ui.prog.clone(), ui.start, ui.shown, ui.pw_mode, ui.cancelling))
    else {
        return;
    };
    if pw_mode {
        return;
    }
    if !shown && start.elapsed().as_millis() >= SHOW_AFTER_MS {
        reveal(hwnd);
    }
    let done = prog.done.load(Ordering::Relaxed);
    let total = prog.total.load(Ordering::Relaxed);
    let permille = if total > 0 { (done.min(total) * 1000 / total) as usize } else { 0 };
    unsafe {
        SendMessageW(item(hwnd, ID_BAR), PBM_SETPOS, Some(WPARAM(permille)), None);
    }
    if !cancelling {
        set_text(item(hwnd, ID_LABEL), &prog.label.lock().unwrap());
    }
    let detail = if total > 0 {
        format!("{} / {} · {}%", util::human_bytes(done.min(total)), util::human_bytes(total), permille / 10)
    } else {
        String::new()
    };
    set_text(item(hwnd, ID_DETAIL), &detail);
    set_text(hwnd, &format!("{}% · pb-zip", permille / 10));
}

fn cancel_job(hwnd: HWND) {
    with_ui(|ui| {
        ui.prog.cancel.store(true, Ordering::Relaxed);
        ui.cancelling = true;
    });
    set_text(item(hwnd, ID_LABEL), "취소하는 중…");
    unsafe {
        let _ = EnableWindow(item(hwnd, IDCANCEL.0), false);
    }
}

fn set_pw_mode(hwnd: HWND, on: bool, req: Option<&PwRequest>) {
    with_ui(|ui| ui.pw_mode = on);
    show(item(hwnd, ID_BAR), !on);
    show(item(hwnd, ID_DETAIL), !on);
    show(item(hwnd, ID_EDIT), on);
    show(item(hwnd, IDOK.0), on);
    if let Some(req) = req {
        let text = if req.wrong {
            format!("암호가 틀렸어요. 다시 입력해 주세요 · {}", req.archive)
        } else {
            format!("암호를 입력해 주세요 · {}", req.archive)
        };
        set_text(item(hwnd, ID_LABEL), &text);
        set_text(hwnd, "암호 · pb-zip");
        let edit = item(hwnd, ID_EDIT);
        set_text(edit, "");
        unsafe {
            let _ = SetFocus(Some(edit));
        }
    }
}

unsafe extern "system" fn progress_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == TIMER_TICK => {
            tick(hwnd);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => ctl_color(wparam),
        WM_ASK_PW => {
            let req = unsafe { &*(wparam.0 as *const PwRequest) };
            let answer = unsafe { &mut *(lparam.0 as *mut Option<String>) };
            reveal(hwnd);
            set_pw_mode(hwnd, true, Some(req));
            PW_ANSWER.with(|a| *a.borrow_mut() = None);
            // 사용자가 답할 때까지 여기서 메시지를 돌린다 (작업 스레드는 SendMessage에서 기다리는 중)
            loop {
                if let Some(a) = PW_ANSWER.with(|a| a.borrow_mut().take()) {
                    *answer = a;
                    break;
                }
                if !pump(hwnd) {
                    unsafe { PostQuitMessage(0) };
                    break;
                }
            }
            set_pw_mode(hwnd, false, None);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let pw_mode = with_ui(|ui| ui.pw_mode).unwrap_or(false);
            if id == IDOK.0 && pw_mode {
                let pw = get_text(item(hwnd, ID_EDIT));
                PW_ANSWER.with(|a| *a.borrow_mut() = Some(Some(pw)));
            } else if id == IDCANCEL.0 {
                if pw_mode {
                    PW_ANSWER.with(|a| *a.borrow_mut() = Some(None));
                } else {
                    cancel_job(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if with_ui(|ui| ui.pw_mode).unwrap_or(false) {
                PW_ANSWER.with(|a| *a.borrow_mut() = Some(None));
            } else {
                cancel_job(hwnd);
            }
            LRESULT(0)
        }
        WM_DONE => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_TICK);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PUI.with(|u| *u.borrow_mut() = None);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ---------- 옵션 창 ----------

pub fn run_options() {
    init_controls();
    register_class(w!("PbZipOptions"), Some(options_proc));
    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    let (x, y, w, h, dpi) = place(420, 268, style);
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("PbZipOptions"),
            &HSTRING::from(format!("pb-zip {}", util::VERSION)),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            None,
            None,
        )
    }) else {
        return;
    };
    let font = message_font(dpi);
    let l = Layout { parent: hwnd, dpi, font };
    let st = SS_LEFT | SS_NOPREFIX;
    l.add(w!("STATIC"), "탐색기에서 파일을 오른쪽 클릭해 압축을 풀거나 ZIP으로 압축해요.", st, -1, 16, 14, 388, 20);
    l.add(w!("STATIC"), "우클릭 메뉴", st, -1, 16, 48, 388, 20);
    l.add(w!("STATIC"), "", st | SS_ENDELLIPSIS, ID_STATUS, 16, 70, 388, 20);
    l.add(w!("BUTTON"), "등록", (BS_PUSHBUTTON as u32) | WS_TABSTOP.0, ID_REGISTER, 16, 96, 96, 28);
    l.add(w!("BUTTON"), "해제", (BS_PUSHBUTTON as u32) | WS_TABSTOP.0, ID_UNREGISTER, 120, 96, 96, 28);
    l.add(w!("STATIC"), "압축 수준", st, -1, 16, 148, 100, 20);
    let combo = l.add(w!("COMBOBOX"), "", (CBS_DROPDOWNLIST as u32) | WS_TABSTOP.0 | WS_VSCROLL.0, ID_LEVEL, 120, 144, 160, 200);
    l.add(w!("BUTTON"), "압축을 푼 뒤 폴더 열기", (BS_AUTOCHECKBOX as u32) | WS_TABSTOP.0, ID_OPEN_AFTER, 16, 180, 388, 24);
    l.add(w!("BUTTON"), "MCP 등록 명령 복사", (BS_PUSHBUTTON as u32) | WS_TABSTOP.0, ID_MCP, 16, 224, 160, 28);
    l.add(w!("BUTTON"), "닫기", (BS_PUSHBUTTON as u32) | WS_TABSTOP.0, IDCANCEL.0, 308, 224, 96, 28);
    unsafe {
        for s in ["빠르게", "보통", "최대"] {
            SendMessageW(combo, CB_ADDSTRING, Some(WPARAM(0)), Some(LPARAM(HSTRING::from(s).as_ptr() as isize)));
        }
        let sel = match settings::level() {
            1..=3 => 0,
            7..=9 => 2,
            _ => 1,
        };
        SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(sel)), None);
        let check = if settings::open_after() { BST_CHECKED } else { BST_UNCHECKED };
        SendMessageW(item(hwnd, ID_OPEN_AFTER), BM_SETCHECK, Some(WPARAM(check.0 as usize)), None);
    }
    refresh_status(hwnd);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
    while pump(hwnd) {}
    unsafe {
        let _ = DeleteObject(font.into());
    }
}

fn refresh_status(hwnd: HWND) {
    let text = match crate::shell::registered_exe() {
        Some(p) => format!("등록됨 · {p}"),
        None => "등록 안 됨".to_string(),
    };
    set_text(item(hwnd, ID_STATUS), &text);
    unsafe {
        let on = crate::shell::registered_exe().is_some();
        let _ = EnableWindow(item(hwnd, ID_UNREGISTER), on);
    }
}

fn info(hwnd: HWND, text: &str) {
    unsafe {
        MessageBoxW(Some(hwnd), &HSTRING::from(text), w!("pb-zip"), MB_OK | MB_ICONINFORMATION);
    }
}

unsafe extern "system" fn options_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC => ctl_color(wparam),
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            match id {
                ID_REGISTER => match crate::shell::register() {
                    Ok(r) => {
                        refresh_status(hwnd);
                        let where_ = match &r.modern {
                            Ok(()) => "Windows 11 첫 메뉴에도 바로 보여요.".to_string(),
                            Err(e) => format!(
                                "Windows 11 첫 메뉴에는 올리지 못해서 \"더 많은 옵션 표시\"(Shift+F10) 안에만 있어요.\n({e})"
                            ),
                        };
                        info(
                            hwnd,
                            &format!(
                                "우클릭 메뉴에 등록했어요.\n\n· 압축 파일: 압축 풀기\n· 파일·폴더: ZIP으로 압축하기\n\n\
                                 {where_}\n\n설치 위치: {}",
                                r.exe.display()
                            ),
                        );
                    }
                    Err(e) => util::error_box(&format!("등록하지 못했어요.\n{e}")),
                },
                ID_UNREGISTER => {
                    match crate::shell::unregister() {
                        Ok(()) => info(hwnd, "우클릭 메뉴에서 뺐어요."),
                        Err(e) => util::error_box(&format!("해제하지 못했어요.\n{e}")),
                    }
                    refresh_status(hwnd);
                }
                ID_LEVEL if code == CBN_SELCHANGE => {
                    let sel = unsafe { SendMessageW(item(hwnd, ID_LEVEL), CB_GETCURSEL, None, None).0 };
                    // zlib 수준 1은 따로 노는 "빠른 모드"라 결과가 많이 커진다 → 빠르게 = 2
                    let level = match sel {
                        0 => 2,
                        2 => 9,
                        _ => 6,
                    };
                    settings::set("level", &level.to_string());
                }
                ID_OPEN_AFTER if code == BN_CLICKED => {
                    let on = unsafe { SendMessageW(item(hwnd, ID_OPEN_AFTER), BM_GETCHECK, None, None).0 } == BST_CHECKED.0 as isize;
                    settings::set("open_after", if on { "1" } else { "0" });
                }
                ID_MCP => {
                    let cmd = crate::mcp::setup_command();
                    if crate::shell::copy_text(&cmd) {
                        info(hwnd, &format!("Claude Code에서 쓸 MCP 등록 명령을 복사했어요. 터미널에 붙여 넣어 실행하세요.\n\n{cmd}"));
                    }
                }
                x if x == IDCANCEL.0 => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

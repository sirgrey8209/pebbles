//! 단축키 바꾸기 팝업 — 트레이 메뉴 › 단축키 바꾸기
//!
//! 마우스가 있는 화면 가운데에 작은 창을 띄우고, 새 조합을 누르면 바로 등록한다.
//! - 다른 앱이 이미 쓰는 조합(픽픽의 PrintScreen, Windows의 Win+Shift+S 등)은 그 앱이 먼저 가져가서
//!   보통의 키 메시지로는 받을 수 없다. 그래서 팝업이 앞에 있는 동안만 저수준 키보드 훅으로 키를 먼저 받아
//!   삼킨다(다른 앱 단축키가 실행되지 않음). 받은 조합은 직접 등록해 보고 실패하면 "이미 쓰는 중"으로 알린다.
//! - 눌린 키를 삼켰으면 뗄 때도 삼킨다 (Win 키를 떼는 것만 전달되면 시작 메뉴가 열리는 등). 그래서 창은
//!   눌린 키가 모두 떨어진 뒤에 닫는다.
//! - Esc 또는 다른 곳을 누르면 취소.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::hotkey::{self, Hotkey};

/// 트레이 창에 보냄: 단축키가 바뀌었다 (트레이 안내 문구 갱신)
pub const WM_HOTKEY_CHANGED: u32 = WM_APP + 4;
/// 훅 → 창: 조합 입력 (wParam = 보조 키 비트, lParam = 주 키. 둘 다 0이면 취소)
const WM_KEY: u32 = WM_APP + 20;
/// 훅 → 창: 눌린 키가 다 떨어졌으니 닫아도 되는지 확인
const WM_TRY_CLOSE: u32 = WM_APP + 21;
const TIMER_DONE: usize = 1;
const DONE_MS: u32 = 900;

const W_DIP: i32 = 400;
const H_DIP: i32 = 170;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const BG: COLORREF = rgb(0x1E, 0x1E, 0x26);
const ACCENT: COLORREF = rgb(0x5B, 0x4B, 0xDB);
const BORDER: COLORREF = rgb(0x45, 0x45, 0x58);
const TEXT: COLORREF = rgb(0xFF, 0xFF, 0xFF);
const TEXT_DIM: COLORREF = rgb(0x7A, 0x7A, 0x90);
const TITLE: COLORREF = rgb(0xB8, 0xB8, 0xC8);
const HINT: COLORREF = rgb(0x8A, 0x8A, 0xA0);
const ERROR: COLORREF = rgb(0xFF, 0x7A, 0x7A);
const OK: COLORREF = rgb(0x5E, 0xE0, 0xA0);

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Hint,
    Error,
    Ok,
}

struct Ui {
    hwnd: HWND,
    host: HWND,
    hook: HHOOK,
    /// 지금 눌려 있는 보조 키 (CTRL | ALT | SHIFT | WIN)
    mods: u32,
    /// 삼킨 눌림 — 뗄 때도 삼키고, 다 떨어져야 닫는다
    down: Vec<u16>,
    /// 마지막으로 입력한 조합
    shown: Option<Hotkey>,
    status: String,
    tone: Tone,
    closing: bool,
    timer_done: bool,
    font_title: HFONT,
    font_big: HFONT,
    font_small: HFONT,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static CLASS: Cell<bool> = const { Cell::new(false) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn font(px: i32, weight: FONT_WEIGHT, face: PCWSTR) -> HFONT {
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            face,
        )
    }
}

/// 트레이 메뉴 › 단축키 바꾸기. 이미 떠 있으면 앞으로.
pub fn show(host: HWND) {
    if let Some(h) = UI.with(|u| u.borrow().as_ref().map(|ui| ui.hwnd)) {
        unsafe {
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        if !CLASS.with(|c| c.replace(true)) {
            let class = WNDCLASSW {
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(proc_),
                hInstance: hinst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("PbCaptureHotkeyInput"),
                ..Default::default()
            };
            RegisterClassW(&class);
        }
        // 마우스가 있는 모니터의 작업 영역 가운데, 그 모니터 배율로
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let s = dx as f32 / 96.0;
        let sc = |v: i32| (v as f32 * s).round() as i32;
        let (w, h) = (sc(W_DIP), sc(H_DIP));
        let wa = mi.rcWork;
        let x = wa.left + (wa.right - wa.left - w) / 2;
        let y = wa.top + (wa.bottom - wa.top - h) / 2;
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("PbCaptureHotkeyInput"),
            w!("pb-capture 단축키"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        ) else {
            return;
        };
        // Windows 11: 둥근 모서리 + 테두리 색
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const _, 4);
        let border = BORDER.0;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, 4);

        let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(hinst), 0) {
            Ok(h) => h,
            Err(e) => {
                crate::metrics::log(&format!("hotkey-ui: 키보드 훅 실패 {e}"));
                let _ = DestroyWindow(hwnd);
                crate::util::message_box("단축키 입력 창을 열지 못했어요.");
                return;
            }
        };
        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                hwnd,
                host,
                hook,
                mods: 0,
                down: Vec::new(),
                shown: None,
                status: "지금 단축키".into(),
                tone: Tone::Hint,
                closing: false,
                timer_done: false,
                font_title: font(sc(15), FW_NORMAL, w!("Malgun Gothic")),
                font_big: font(sc(30), FW_SEMIBOLD, w!("Segoe UI")),
                font_small: font(sc(13), FW_NORMAL, w!("Malgun Gothic")),
            })
        });
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        crate::metrics::log("hotkey-ui: 열림");
    }
}

unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 {
            let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
            let up = k.flags.0 & LLKHF_UP.0 != 0;
            let swallow = UI.with(|u| {
                let Ok(mut b) = u.try_borrow_mut() else { return false };
                b.as_mut().is_some_and(|ui| on_key(ui, k.vkCode as u16, up))
            });
            if swallow {
                return LRESULT(1);
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

/// 훅에서 부름 (빨리 끝내야 한다: 등록 시도 같은 일은 창 메시지로 넘긴다). true = 삼킴
fn on_key(ui: &mut Ui, vk: u16, up: bool) -> bool {
    unsafe {
        if up {
            let Some(i) = ui.down.iter().position(|&d| d == vk) else { return false };
            ui.down.swap_remove(i);
            ui.mods = ui.down.iter().fold(0, |m, &v| m | hotkey::modifier_bit(v));
            if ui.closing {
                if ui.down.is_empty() {
                    let _ = PostMessageW(Some(ui.hwnd), WM_TRY_CLOSE, WPARAM(0), LPARAM(0));
                }
            } else {
                let _ = InvalidateRect(Some(ui.hwnd), None, false);
            }
            return true;
        }
        // 팝업이 앞에 있을 때만 가로챈다
        if GetForegroundWindow() != ui.hwnd {
            return false;
        }
        if !ui.down.contains(&vk) {
            ui.down.push(vk);
        }
        if ui.closing {
            return true;
        }
        if hotkey::is_modifier(vk) {
            ui.mods |= hotkey::modifier_bit(vk);
            let _ = InvalidateRect(Some(ui.hwnd), None, false);
        } else if vk == VK_ESCAPE_ {
            let _ = PostMessageW(Some(ui.hwnd), WM_KEY, WPARAM(0), LPARAM(0));
        } else {
            let _ = PostMessageW(Some(ui.hwnd), WM_KEY, WPARAM(ui.mods as usize), LPARAM(vk as isize));
        }
        true
    }
}

const VK_ESCAPE_: u16 = 0x1B;

/// 조합이 들어왔다: 확인하고 등록해 본다
fn on_combo(hwnd: HWND, hk: Option<Hotkey>) {
    let Some(host) = UI.with(|u| u.borrow().as_ref().map(|ui| ui.host)) else { return };
    let (status, tone) = match hk {
        None => {
            // Esc: 취소
            finish(hwnd, None);
            return;
        }
        Some(hk) => match hk.check() {
            Err(why) => (why.to_string(), Tone::Error),
            Ok(()) => match hotkey::change(host, hk) {
                hotkey::Change::Same => ("지금 단축키와 같아요".to_string(), Tone::Ok),
                hotkey::Change::Changed => {
                    unsafe {
                        let _ = PostMessageW(Some(host), WM_HOTKEY_CHANGED, WPARAM(0), LPARAM(0));
                    }
                    ("단축키를 바꿨어요".to_string(), Tone::Ok)
                }
                hotkey::Change::Taken => ("다른 앱이 이미 쓰고 있어요 · 다른 조합을 눌러 주세요".to_string(), Tone::Error),
            },
        },
    };
    let done = tone == Tone::Ok;
    UI.with(|u| {
        if let Some(ui) = u.borrow_mut().as_mut() {
            ui.shown = hk;
            ui.status = status;
            ui.tone = tone;
        }
    });
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    if done {
        finish(hwnd, Some(DONE_MS));
    }
}

/// 닫기 시작: `delay`만큼 결과를 보여 준 뒤(없으면 바로), 눌린 키가 다 떨어지면 닫는다
fn finish(hwnd: HWND, delay: Option<u32>) {
    UI.with(|u| {
        if let Some(ui) = u.borrow_mut().as_mut() {
            ui.closing = true;
            ui.timer_done = delay.is_none();
        }
    });
    match delay {
        Some(ms) => unsafe {
            SetTimer(Some(hwnd), TIMER_DONE, ms, None);
        },
        None => try_close(hwnd),
    }
}

fn try_close(hwnd: HWND) {
    let ready = UI.with(|u| u.borrow().as_ref().is_some_and(|ui| ui.closing && ui.timer_done && ui.down.is_empty()));
    if ready {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_KEY => {
                let hk = (lp.0 != 0).then_some(Hotkey { mods: wp.0 as u32, vk: lp.0 as u16 });
                on_combo(hwnd, hk);
                LRESULT(0)
            }
            WM_TRY_CLOSE => {
                try_close(hwnd);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_DONE => {
                let _ = KillTimer(Some(hwnd), TIMER_DONE);
                UI.with(|u| {
                    if let Some(ui) = u.borrow_mut().as_mut() {
                        ui.timer_done = true;
                    }
                });
                try_close(hwnd);
                LRESULT(0)
            }
            // 다른 곳을 누르면 취소 (이미 닫는 중이면 그대로)
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                let closing = UI.with(|u| u.borrow().as_ref().is_none_or(|ui| ui.closing));
                if !closing {
                    // 포커스를 잃었으니 떼는 키를 기다리지 않는다
                    UI.with(|u| {
                        if let Some(ui) = u.borrow_mut().as_mut() {
                            ui.down.clear();
                        }
                    });
                    finish(hwnd, None);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                UI.with(|u| {
                    if let Some(ui) = u.borrow().as_ref() {
                        paint(ui, hdc);
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Some(ui) = UI.with(|u| u.borrow_mut().take()) {
                    let _ = UnhookWindowsHookEx(ui.hook);
                    for f in [ui.font_title, ui.font_big, ui.font_small] {
                        let _ = DeleteObject(f.into());
                    }
                    crate::metrics::log("hotkey-ui: 닫힘");
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// `--hotkey-ui-test`: 보이지 않는 트레이 대신 창으로 팝업을 띄우고 닫힐 때까지 돈다 (키 입력은 바깥에서 흉내 냄).
/// 끝나면 등록을 풀고 저장값을 되돌린다.
pub fn run_test() {
    let log = |m: String| crate::metrics::log(&format!("hotkey-ui-test: {m}"));
    let saved = crate::settings::get("hotkey");
    unsafe {
        let Ok(host) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        ) else {
            return log("창 만들기 실패".into());
        };
        let start = match hotkey::register_at_startup(host) {
            hotkey::Startup::Ok => "Ok".to_string(),
            hotkey::Startup::Fallback { wanted } => format!("Fallback({wanted})"),
            hotkey::Startup::None => "None".into(),
        };
        log(format!("시작 {start}: {}", hotkey::label()));
        show(host);
        let mut msg = MSG::default();
        while UI.with(|u| u.borrow().is_some()) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        log(format!("끝: {}", hotkey::label()));
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(Some(host), hotkey::ID);
        let _ = DestroyWindow(host);
    }
    match saved {
        Some(v) => crate::settings::set("hotkey", &v),
        None => crate::settings::remove("hotkey"),
    }
}

fn paint(ui: &Ui, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(ui.hwnd, &mut rc);
        let (w, h) = (rc.right, rc.bottom);
        let s = h as f32 / H_DIP as f32;
        let sc = |v: i32| (v as f32 * s).round() as i32;
        // 깜빡이지 않게 메모리에 그린 뒤 한 번에 옮긴다
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem, bmp.into());

        let fill = |r: RECT, c: COLORREF| {
            let b = CreateSolidBrush(c);
            FillRect(mem, &r, b);
            let _ = DeleteObject(b.into());
        };
        fill(rc, BG);
        fill(RECT { left: 0, top: 0, right: w, bottom: sc(3) }, ACCENT);
        SetBkMode(mem, TRANSPARENT);

        let text = |s: &str, font: HFONT, color: COLORREF, top: i32, bottom: i32| {
            let old = SelectObject(mem, font.into());
            SetTextColor(mem, color);
            let mut r = RECT { left: sc(16), top, right: w - sc(16), bottom };
            let mut t = wide(s);
            DrawTextW(mem, &mut t, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            SelectObject(mem, old);
        };
        text("새 단축키를 누르세요", ui.font_title, TITLE, sc(18), sc(46));

        // 가운데 큰 글씨: 누르는 중인 보조 키 → 마지막 입력 → 지금 단축키(흐리게)
        let spaced = |l: String| l.replace('+', " + ");
        let (big, color) = if ui.mods != 0 && !ui.closing {
            (hotkey::mod_names(ui.mods).join(" + ") + " + …", TEXT)
        } else if let Some(hk) = ui.shown {
            (spaced(hk.label()), if ui.tone == Tone::Ok { OK } else { TEXT })
        } else {
            (spaced(hotkey::label()), TEXT_DIM)
        };
        text(&big, ui.font_big, color, sc(54), sc(108));

        let (status, color) = match ui.tone {
            Tone::Hint if ui.mods != 0 => ("Esc 누르면 취소".to_string(), HINT),
            Tone::Hint => (format!("{} · Esc 취소", ui.status), HINT),
            Tone::Error => (ui.status.clone(), ERROR),
            Tone::Ok => (ui.status.clone(), OK),
        };
        text(&status, ui.font_small, color, sc(116), sc(146));

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}

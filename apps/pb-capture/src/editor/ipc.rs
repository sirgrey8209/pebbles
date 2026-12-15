//! 편집기를 하나만 띄우기 위한 연결
//!
//! 편집기 프로세스는 메시지 전용 창(클래스 `PbCaptureEditor`)을 하나 만든다. 이 창은 클립보드 소유자도 겸한다.
//! 트레이·녹화 프로세스는 편집기를 띄우기 전에 이 창을 찾아서, 있으면 WM_COPYDATA로 새 캡처를 넘긴다.
//! 명령 (탭 구분): `image <raw> <t_ms>` / `video <mp4> <W>x<H> <t_ms>` → 다음 화면에서 처리 (숨겨져 있으면 바로 다시 보임)
//! 바로 처리하는 명령: `hide` (캡처 전에 숨기기, 보이던 창을 숨겼으면 1 / 원래 안 보였으면 2), `show`
//! 편집기의 [캡처] 버튼은 반대로 트레이 창(`PbCaptureHost`)에 `WM_CAPTURE_REQUEST`를 보낸다.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("PbCaptureEditor");
/// WM_COPYDATA 구분용
const MAGIC: usize = 0x434D_4544; // "CMED"

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CTX: OnceLock<egui::Context> = OnceLock::new();
/// 편집기 본 창
static MAIN: AtomicIsize = AtomicIsize::new(0);

/// 트레이에게 캡처를 시작해 달라는 메시지 (편집기의 [캡처] 버튼)
pub const WM_CAPTURE_REQUEST: u32 = WM_APP + 2;

/// 편집기 본 창이 생기면 기억 (숨기기·보이기용)
pub fn set_main(h: HWND) {
    MAIN.store(h.0 as isize, Ordering::Relaxed);
}

pub fn main_hwnd() -> Option<HWND> {
    let v = MAIN.load(Ordering::Relaxed);
    (v != 0).then_some(HWND(v as *mut _))
}

/// 창 전환 애니메이션 켜기·끄기
fn set_transitions(h: HWND, enabled: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};
    // BOOL (4바이트)
    let off: i32 = (!enabled).into();
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const _ as *const _, 4);
    }
}

/// 캡처 전에 숨기기: 사라지는 애니메이션 없이 바로 숨긴다.
/// 애니메이션이 돌면 SW_HIDE 뒤에도 0.2초쯤 창이 흐려지며 남아 있어서, 화면 합성 한 번만 기다리는 트레이가 그 모습을 찍는다.
fn hide_now(h: HWND) {
    set_transitions(h, false);
    unsafe {
        let _ = ShowWindow(h, SW_HIDE);
    }
}

/// 숨겼던 창을 다시 보일 때: 평소 애니메이션을 되돌린다
fn show_window(h: HWND, cmd: SHOW_WINDOW_CMD) {
    unsafe {
        let _ = ShowWindow(h, cmd);
    }
    set_transitions(h, true);
}

/// 숨겼거나 최소화한 편집기를 앞으로
fn show_main() {
    let Some(h) = main_hwnd() else { return };
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            show_window(h, SW_SHOW);
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let _ = SetForegroundWindow(h);
    }
}

/// 편집기에서: 스스로 숨고 트레이에 캡처를 부탁한다. 트레이가 없으면 false.
pub fn request_capture() -> bool {
    unsafe {
        let Ok(tray) = FindWindowW(w!("PbCaptureHost"), PCWSTR::null()) else { return false };
        if let Some(h) = main_hwnd() {
            hide_now(h);
        }
        // 트레이가 오버레이를 앞으로 띄울 수 있게
        let mut pid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        PostMessageW(Some(tray), WM_CAPTURE_REQUEST, WPARAM(0), LPARAM(0)).is_ok()
    }
}

/// 편집기 프로세스에서: 받는 창을 만든다 (창 초기화보다 먼저)
pub fn create_window() -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: hinst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("pb-capture editor"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default()
    }
}

/// 창이 생기면 연결 (명령이 오면 다시 그리게)
pub fn set_ctx(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
}

/// 같은 프로세스의 다른 스레드에서 명령 넣기 (GIF 변환이 끝났을 때 등)
pub fn push(cmd: String) {
    QUEUE.lock().unwrap().push(cmd);
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

/// 받은 명령을 꺼낸다
pub fn take() -> Vec<String> {
    std::mem::take(&mut *QUEUE.lock().unwrap())
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COPYDATA {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            if cds.dwData == MAGIC && !cds.lpData.is_null() {
                let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                let cmd = String::from_utf8_lossy(bytes).to_string();
                match cmd.as_str() {
                    // 캡처 전에 숨기기: 이 메시지가 끝나기 전에 숨겨야 트레이가 편집기 없는 화면을 찍는다
                    "hide" => {
                        let Some(h) = main_hwnd() else { return LRESULT(2) };
                        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                            return LRESULT(2);
                        }
                        hide_now(h);
                        return LRESULT(1);
                    }
                    "show" => show_main(),
                    // MCP가 찍은 뒤: 숨겼던 편집기를 포커스를 뺏지 않고 다시 보이게
                    "unhide" => {
                        if let Some(h) = main_hwnd() {
                            show_window(h, SW_SHOWNA);
                        }
                    }
                    // MCP가 표시를 고쳤을 때: 창을 앞으로 가져오지 않고 다음 화면에서 다시 읽는다
                    c if c.starts_with("reload\t") => QUEUE.lock().unwrap().push(cmd),
                    _ => {
                        QUEUE.lock().unwrap().push(cmd);
                        // 숨겨진 창은 다시 그리지 않아서 명령을 처리하지 못하므로 먼저 보이게
                        show_main();
                    }
                }
                if let Some(c) = CTX.get() {
                    c.request_repaint();
                }
                return LRESULT(1);
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// 트레이·녹화 프로세스에서: 떠 있는 편집기에 명령을 넘긴다. 받았으면 true (없거나 응답이 없으면 false → 새로 띄운다)
pub fn send_to_existing(cmd: &str) -> bool {
    send_raw(cmd) == Some(1)
}

/// 편집기 응답값 (편집기가 없거나 응답이 없으면 None)
pub fn send_raw(cmd: &str) -> Option<usize> {
    unsafe {
        let Ok(h) = FindWindowExW(Some(HWND_MESSAGE), None, CLASS, PCWSTR::null()) else {
            return None;
        };
        if h.is_invalid() {
            return None;
        }
        // 편집기 창이 앞으로 나올 수 있게 허용
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let cds = COPYDATASTRUCT {
            dwData: MAGIC,
            cbData: cmd.len() as u32,
            lpData: cmd.as_ptr() as *mut _,
        };
        let mut result = 0usize;
        let r = SendMessageTimeoutW(
            h,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut result),
        );
        (r.0 != 0).then_some(result)
    }
}

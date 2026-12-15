//! pb-capture (트레이 표시 이름: pebbles-capture)
//!
//! 트레이 상주 → 전역 단축키(PrintScreen, 다른 앱이 쓰고 있으면 Ctrl+Alt+A)
//!   - 짧게: 화면 정지 오버레이 → 드래그/클릭 → 클립보드 + 편집기
//!   - 길게: 라이브 영역 선택 → 녹화(MP4) → 다시 짧게 누르면 정지
//! 성능 측정값은 %LOCALAPPDATA%\pebbles\capture\prototype.log 에 남긴다.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg_attr(target_os = "macos", path = "mac/audio.rs")]
mod audio;
#[cfg(windows)]
mod autostart;
#[cfg_attr(target_os = "macos", path = "mac/clipboard.rs")]
mod clipboard;
mod editor;
#[cfg(windows)]
mod flow;
mod handoff;
#[cfg(windows)]
mod hotkey;
#[cfg(windows)]
mod hotkey_ui;
#[cfg_attr(target_os = "macos", path = "mac/install.rs")]
mod install;
mod metrics;
#[cfg(windows)]
mod overlay;
#[cfg(windows)]
mod rec_ui;
#[cfg(windows)]
mod recorder;
#[cfg(windows)]
mod screen;
#[cfg(windows)]
mod selftest;
mod settings;
#[cfg(windows)]
mod targets;
#[cfg_attr(target_os = "macos", path = "mac/util.rs")]
mod util;
// macOS 전용 (진입점·트레이·캡처·녹화)
#[cfg(target_os = "macos")]
mod mac;

#[cfg(windows)]
use windows::Win32::Foundation::*;
#[cfg(windows)]
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use windows::Win32::System::Threading::CreateMutexW;
#[cfg(windows)]
use windows::Win32::UI::HiDpi::*;
#[cfg(windows)]
use windows::Win32::UI::Shell::*;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::*;
#[cfg(windows)]
use windows::core::*;

#[cfg(windows)]
const WM_TRAY: u32 = WM_APP + 1;
#[cfg(windows)]
const TRAY_UID: u32 = 1;
#[cfg(windows)]
const TIMER_IDLE_MEM: usize = 1;
#[cfg(windows)]
const MENU_CAPTURE: usize = 100;
#[cfg(windows)]
const MENU_EXIT: usize = 101;
#[cfg(windows)]
const MENU_RECORD: usize = 102;
#[cfg(windows)]
const MENU_EDITOR: usize = 103;
#[cfg(windows)]
const MENU_AUTOSTART: usize = 104;
#[cfg(windows)]
const MENU_HOTKEY: usize = 105;

#[cfg(target_os = "macos")]
fn main() {
    mac::entry::main();
}

#[cfg(windows)]
fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--ipc-send") {
        // 점검용: 떠 있는 편집기에 명령 보내기 (인자를 탭으로 이어 붙임)
        let cmd = args[i + 1..].join("	");
        let ok = editor::ipc::send_to_existing(&cmd);
        metrics::log(&format!("ipc-send {cmd:?}: {ok}"));
        return;
    }
    if args.iter().any(|a| a == "--hotkey-test") {
        hotkey::run_test();
        return;
    }
    if args.iter().any(|a| a == "--hotkey-ui-test") {
        hotkey_ui::run_test();
        return;
    }
    if args.iter().any(|a| a == "--overlay-test") {
        overlay::run_test();
        return;
    }
    if args.iter().any(|a| a == "--selftest") {
        selftest::run();
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--rec-test") {
        recorder::run_test(&args[i + 1..]);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--video-test") {
        editor::video_test(&args[i + 1..]);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--rec-host") {
        recorder::run_host(&args[i + 1..]);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--raster-test") {
        let out = args.get(i + 1).cloned().unwrap_or_else(|| "raster-test.png".into());
        if let Err(e) = editor::raster_test(std::path::Path::new(&out)) {
            metrics::log(&format!("raster-test 실패: {e}"));
        }
        return;
    }
    if args.iter().any(|a| a == "--autostart-test") {
        autostart::run_test();
        return;
    }
    if args.iter().any(|a| a == "--install") {
        // 묻지 않고 설치한 뒤 설치된 트레이를 띄운다
        match install::install() {
            Ok(()) => install::launch_installed(),
            Err(e) => util::message_box(&format!("설치하지 못했어요.\n{e}")),
        }
        return;
    }
    if args.iter().any(|a| a == "--uninstall") {
        install::uninstall(args.iter().any(|a| a == "--yes"));
        return;
    }
    if args.iter().any(|a| a == "--mcp-setup") {
        editor::mcp::print_setup();
        return;
    }
    if args.iter().any(|a| a == "--mcp") {
        editor::mcp::run();
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--edit-entry") {
        if let Some(id) = args.get(i + 1) {
            editor::run_entry(id);
        }
        return;
    }
    if args.iter().any(|a| a == "--edit-history") {
        editor::run_history();
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--edit" || a == "--edit-video") {
        let is_video = args[i] == "--edit-video";
        let Some(path) = args.get(i + 1) else { return };
        let t_spawn = args
            .iter()
            .position(|a| a == "--t")
            .and_then(|j| args.get(j + 1))
            .and_then(|s| s.parse().ok());
        let size = args
            .iter()
            .position(|a| a == "--size")
            .and_then(|j| args.get(j + 1))
            .and_then(|s| s.split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
        editor::run(path.into(), t_spawn, is_video, size);
        return;
    }

    // 설치 위치 밖에서 처음 실행했으면 설치할지 묻는다 (설치하면 설치된 앱이 대신 뜬다)
    let just_installed = args.iter().any(|a| a == "--installed");
    if !just_installed && install::offer() {
        return;
    }

    unsafe {
        // 단일 인스턴스
        let _mutex = CreateMutexW(None, true, w!("Local\\pb-capture-prototype"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        // WinRT(화면 캡처)·셸 API용
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        metrics::log("=== start ===");
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();

        let class = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: hinst,
            lpszClassName: w!("PbCaptureHost"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let host = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("PbCaptureHost"),
            w!("pb-capture"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
        .expect("host window");

        overlay::init(hinst);
        rec_ui::init(hinst);
        // 트레이 안내 문구에 단축키 이름이 들어가므로 먼저 등록
        let registered = hotkey::register_at_startup(host);
        add_tray(host);
        if just_installed {
            // 단축키 안내가 있으면 그쪽이 덮어쓴다 (더 중요)
            let (title, text) = install::installed_notice();
            notify(host, &title, &text);
        }
        match registered {
            hotkey::Startup::Ok => {}
            hotkey::Startup::Fallback { wanted } => notify(
                host,
                &format!("단축키를 대신 등록했어요: {}", hotkey::label()),
                &format!("{wanted} 키는 이미 다른 앱에 등록되어 있어요. 트레이 메뉴 › 단축키 바꾸기에서 바꿀 수 있어요."),
            ),
            hotkey::Startup::None => util::message_box(
                "단축키를 등록하지 못했어요. 시도한 키가 모두 이미 다른 앱에 등록되어 있어요.\n트레이 메뉴 › 단축키 바꾸기에서 다른 조합을 누르거나, 메뉴에서 바로 캡처할 수 있어요.",
            ),
        }

        SetTimer(Some(host), TIMER_IDLE_MEM, 3000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        remove_tray(host);
        metrics::log("=== exit ===");
    }
}

#[cfg(windows)]
unsafe fn tray_data(host: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: host,
        uID: TRAY_UID,
        ..Default::default()
    };
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = util::app_icon(true);
    util::copy_wstr(&mut nid.szTip, &format!("pebbles-capture ({})", hotkey::label()));
    nid
}

/// 트레이 풍선 알림
#[cfg(windows)]
fn notify(host: HWND, title: &str, text: &str) {
    unsafe {
        let mut nid = tray_data(host);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        util::copy_wstr(&mut nid.szInfoTitle, title);
        util::copy_wstr(&mut nid.szInfo, text);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

#[cfg(windows)]
unsafe fn add_tray(host: HWND) {
    unsafe {
        let nid = tray_data(host);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

#[cfg(windows)]
unsafe fn remove_tray(host: HWND) {
    unsafe {
        let nid = tray_data(host);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

#[cfg(windows)]
unsafe fn show_tray_menu(host: HWND) {
    unsafe {
        let menu = CreatePopupMenu().unwrap();
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        let label = wide(&format!("영역 캡처\t{}", hotkey::label()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_CAPTURE, PCWSTR(label.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_EDITOR, w!("편집기 열기\t트레이 클릭"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        // 단축키 바꾸기: 화면 가운데 팝업에서 새 조합을 눌러 바꾼다
        let keys_label = wide(&format!("단축키 바꾸기…\t{}", hotkey::label()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_HOTKEY, PCWSTR(keys_label.as_ptr()));
        // 자동 실행: 다른 폴더의 exe로 등록돼 있으면 체크하지 않고 알려 준다 (누르면 지금 exe로 바꿈)
        let auto = autostart::state();
        let (auto_flag, auto_text) = match &auto {
            autostart::State::On => (MF_CHECKED, "Windows 시작 시 자동 실행".to_string()),
            autostart::State::Off => (MF_UNCHECKED, "Windows 시작 시 자동 실행".to_string()),
            autostart::State::Other(_) => (MF_UNCHECKED, "Windows 시작 시 자동 실행\t다른 폴더의 exe로 등록됨".to_string()),
        };
        let auto_label = wide(&auto_text);
        let _ = AppendMenuW(menu, MF_STRING | auto_flag, MENU_AUTOSTART, PCWSTR(auto_label.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, w!("종료"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(host);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            host,
            None,
        );
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            MENU_CAPTURE => flow::begin_capture(),
            MENU_EDITOR => open_editor(),
            MENU_AUTOSTART => {
                let on = !matches!(auto, autostart::State::On);
                if let Err(e) = autostart::set(on) {
                    util::message_box(&format!("자동 실행 설정을 바꾸지 못했어요.\n{e}"));
                }
            }
            MENU_RECORD => {
                if flow::is_recording() {
                    flow::stop_recording();
                } else {
                    flow::begin_record_select();
                }
            }
            MENU_EXIT => {
                flow::shutdown();
                let _ = DestroyWindow(host);
            }
            MENU_HOTKEY => hotkey_ui::show(host),
            _ => {}
        }
    }
}

/// 트레이 클릭·메뉴: 편집기 열기 (히스토리가 없으면 빈 편집기)
#[cfg(windows)]
fn open_editor() {
    if !editor::show_or_launch() {
        metrics::log("tray: 편집기를 띄우지 못함");
    }
}

#[cfg(windows)]
unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_HOTKEY if wp.0 as i32 == hotkey::ID => {
                if let Some(vk) = hotkey::vk() {
                    flow::on_hotkey(hwnd, vk);
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == flow::TIMER_HOLD => {
                flow::on_hold_timer(hwnd);
                LRESULT(0)
            }
            // 편집기의 [캡처] 버튼 (편집기는 이미 숨었다)
            editor::ipc::WM_CAPTURE_REQUEST => {
                flow::capture_from_editor();
                LRESULT(0)
            }
            // 단축키 팝업에서 바꿨다: 트레이 안내 문구 갱신 (결과는 팝업이 보여 줌)
            hotkey_ui::WM_HOTKEY_CHANGED => {
                let nid = tray_data(hwnd);
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                LRESULT(0)
            }
            WM_TRAY => {
                match (lp.0 as u32) & 0xFFFF {
                    WM_LBUTTONUP => open_editor(),
                    WM_RBUTTONUP => show_tray_menu(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_IDLE_MEM => {
                let _ = KillTimer(Some(hwnd), TIMER_IDLE_MEM);
                metrics::log(&format!("idle 3s: {}", metrics::memory_summary()));
                LRESULT(0)
            }
            // 설치·업데이트·제거가 트레이를 닫을 때: 메뉴의 [종료]와 같게
            WM_CLOSE => {
                flow::shutdown();
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

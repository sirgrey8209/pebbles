//! macOS용 `editor::ipc` (Windows는 `src/editor/ipc.rs`, WM_COPYDATA)
//!
//! 프로세스 사이 연결은 사용자 임시 폴더의 Unix 소켓으로 한다.
//! - `pb-capture-editor.sock`: 편집기가 받는다. 명령 문자열은 Windows와 같다
//!   (`hide`·`show`·`unhide`·`reload\t<id>`·`image\t<raw>\t<ms>`·`video\t<mp4>\t<W>x<H>\t<ms>`·`hist\t<id>`·`open\t<path>`).
//! - `pb-capture-tray.sock`: 상주 프로세스가 받는다 (`capture` = 편집기의 [캡처] 버튼, `quit`, `cancel` = 영역 선택 취소).
//! 한 번 연결에 명령 하나: 보내는 쪽이 명령을 쓰고 쓰기를 닫으면, 받는 쪽이 응답 숫자(1·2…)를 쓰고 닫는다.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSWindow};

use crate::metrics;
use crate::util::HWND;

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CTX: OnceLock<egui::Context> = OnceLock::new();

pub fn sock_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("pb-capture-{name}.sock"))
}

/// `name` 소켓에 명령을 보내고 응답 숫자를 받는다 (받는 쪽이 없거나 응답이 없으면 None)
pub fn send_to(name: &str, cmd: &str) -> Option<usize> {
    let mut s = UnixStream::connect(sock_path(name)).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    s.write_all(cmd.as_bytes()).ok()?;
    s.shutdown(std::net::Shutdown::Write).ok()?;
    let mut reply = String::new();
    s.read_to_string(&mut reply).ok()?;
    reply.trim().parse().ok()
}

/// 소켓을 열고 연결마다 `handle(명령) -> 응답`을 부른다 (별도 스레드). 이미 다른 프로세스가 받고 있으면 Err.
pub fn serve(name: &str, handle: impl Fn(&str) -> usize + Send + 'static) -> std::io::Result<()> {
    let path = sock_path(name);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(_) => {
            // 살아 있는 프로세스가 받고 있으면 그대로 두고, 남은 파일이면 지우고 다시
            if UnixStream::connect(&path).is_ok() {
                return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "이미 실행 중"));
            }
            let _ = std::fs::remove_file(&path);
            UnixListener::bind(&path)?
        }
    };
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let mut cmd = String::new();
            if s.read_to_string(&mut cmd).is_err() {
                continue;
            }
            let r = handle(&cmd);
            let _ = s.write_all(r.to_string().as_bytes());
        }
    });
    Ok(())
}

// ---------- 편집기 쪽 ----------

/// 편집기 본 창 (파일 열기 창의 부모 자리, macOS에서는 쓰지 않음)
pub fn main_hwnd() -> Option<HWND> {
    None
}

fn main_window(mtm: MainThreadMarker) -> Option<objc2::rc::Retained<NSWindow>> {
    NSApplication::sharedApplication(mtm).windows().iter().find(|w| w.title().to_string().starts_with("pb-capture"))
}

fn on_main<R: Send>(f: impl FnOnce(MainThreadMarker) -> R + Send) -> R {
    if let Some(mtm) = MainThreadMarker::new() {
        return f(mtm);
    }
    let mut out = None;
    dispatch2::DispatchQueue::main().exec_sync(|| out = Some(f(MainThreadMarker::new().unwrap())));
    out.unwrap()
}

/// 숨겼거나 최소화한 편집기를 앞으로
fn show_main() {
    on_main(|mtm| {
        if let Some(w) = main_window(mtm) {
            if w.isMiniaturized() {
                w.deminiaturize(None);
            }
            w.makeKeyAndOrderFront(None);
        }
        NSApplication::sharedApplication(mtm).activate();
    });
    repaint();
}

/// 숨기기: 보이던 창을 숨겼으면 1, 원래 안 보였으면 2
fn hide_main() -> usize {
    on_main(|mtm| match main_window(mtm) {
        Some(w) if w.isVisible() && !w.isMiniaturized() => {
            w.orderOut(None);
            1
        }
        _ => 2,
    })
}

fn repaint() {
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

fn handle(cmd: &str) -> usize {
    match cmd {
        // 캡처 전에 숨기기: 응답하기 전에 숨겨야 트레이가 편집기 없는 화면을 찍는다
        "hide" => return hide_main(),
        "show" => show_main(),
        // MCP가 찍은 뒤: 포커스를 뺏지 않고 다시 보이게
        "unhide" => on_main(|mtm| {
            if let Some(w) = main_window(mtm) {
                w.orderFront(None);
            }
        }),
        c if c.starts_with("reload\t") => {
            QUEUE.lock().unwrap().push(cmd.to_string());
            repaint();
        }
        _ => {
            QUEUE.lock().unwrap().push(cmd.to_string());
            // 숨겨진 창은 다시 그리지 않아서 명령을 처리하지 못하므로 먼저 보이게
            show_main();
        }
    }
    1
}

/// 편집기에서: 스스로 숨고 트레이에 캡처를 부탁한다. 트레이가 없으면 false (다시 보임).
pub fn request_capture() -> bool {
    let hidden = hide_main();
    if send_to("tray", "capture") == Some(1) {
        return true;
    }
    if hidden == 1 {
        show_main();
    }
    false
}

/// 편집기 프로세스에서: 명령 받기를 시작한다 (창 초기화보다 먼저)
pub fn create_window() -> HWND {
    if let Err(e) = serve("editor", handle) {
        metrics::log(&format!("editor ipc 시작 실패: {e}"));
    }
    HWND
}

/// 창이 생기면 연결 (명령이 오면 다시 그리게)
pub fn set_ctx(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
}

/// 같은 프로세스의 다른 스레드에서 명령 넣기
pub fn push(cmd: String) {
    QUEUE.lock().unwrap().push(cmd);
    repaint();
}

/// 받은 명령을 꺼낸다
pub fn take() -> Vec<String> {
    std::mem::take(&mut *QUEUE.lock().unwrap())
}

// ---------- 트레이·녹화 쪽 ----------

/// 떠 있는 편집기에 명령을 넘긴다. 받았으면 true (없으면 false → 새로 띄운다)
pub fn send_to_existing(cmd: &str) -> bool {
    send_raw(cmd) == Some(1)
}

/// 편집기 응답값 (편집기가 없거나 응답이 없으면 None)
pub fn send_raw(cmd: &str) -> Option<usize> {
    send_to("editor", cmd)
}

//! macOS용 `editor::ipc` (Windows는 `src/editor/ipc.rs`).
//!
//! 1단계(편집기만): 다른 프로세스와 주고받는 부분은 아직 없다. 트레이·녹화가 생기면
//! 로컬 소켓으로 `send_to_existing`(Windows에만 있음)·`request_capture`를 채운다.
//! 같은 프로세스 안의 명령 대기열(`push`/`take`)은 Windows와 똑같이 동작한다.

use std::sync::{Mutex, OnceLock};

use crate::util::HWND;

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// 편집기 본 창 (macOS에서는 쓰지 않음)
pub fn main_hwnd() -> Option<HWND> {
    None
}

/// 편집기에서: 트레이에 캡처를 부탁한다. 아직 트레이가 없으므로 항상 false.
pub fn request_capture() -> bool {
    false
}

/// 편집기 프로세스에서: 받는 창 (macOS에서는 빈 값)
pub fn create_window() -> HWND {
    HWND
}

/// 창이 생기면 연결 (명령이 오면 다시 그리게)
pub fn set_ctx(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
}

/// 같은 프로세스의 다른 스레드에서 명령 넣기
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

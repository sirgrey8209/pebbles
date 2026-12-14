//! 캡처 단축키 흐름 (기획 §4)
//!
//! - 누른 순간 화면을 정지 캡처해 둔다 (누른 시점 보존).
//! - HOLD_MS 안에 떼면 스크린샷 → 정지 화면 오버레이.
//! - 계속 누르고 있으면 녹화 → 라이브 영역 선택 → 놓는 즉시 녹화 시작.
//! - 녹화 중 단축키를 누르면 정지.
//!
//! 단축키 등록(RegisterHotKey)은 뗀 순간을 알려 주지 않으므로, 누르고 있는 동안만
//! 짧은 타이머로 키 상태를 확인한다. 평소에는 타이머가 돌지 않는다.
//!
//! 편집기가 떠 있으면 화면을 찍기 전에 숨긴다. 새 캡처·녹화가 편집기로 들어가면 편집기가 스스로 다시 나타나고,
//! 취소하면 트레이가 다시 보이게 한다.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, GetCursorPos, KillTimer, SetTimer};

use crate::recorder;

use crate::metrics;
use crate::screen::{self, Frame, GrabTimes};

pub const TIMER_HOLD: usize = 2;
const HOLD_POLL_MS: u32 = 15;
const HOLD_MS: u128 = 400;

struct Hold {
    frame: Frame,
    gt: GrabTimes,
    t0: Instant,
    vk: i32,
}

/// 녹화 전용 자식 프로세스 (`--rec-host`). 녹화가 끝나면 프로세스째 사라져 메모리가 트레이에 남지 않는다.
struct RecHost {
    child: Child,
    stdin: ChildStdin,
}

impl RecHost {
    fn spawn(x: i32, y: i32) -> Option<RecHost> {
        let exe = std::env::current_exe().ok()?;
        let mut child = Command::new(exe)
            .args(["--rec-host", &x.to_string(), &y.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| metrics::log(&format!("rec-host 실행 실패: {e}")))
            .ok()?;
        let stdin = child.stdin.take()?;
        // 녹화 프로세스가 끝낸 뒤 띄우는 창(오류 메시지·탐색기)이 앞으로 나올 수 있게
        unsafe {
            let _ = AllowSetForegroundWindow(child.id());
        }
        Some(RecHost { child, stdin })
    }

    fn send(&mut self, cmd: &str) -> bool {
        writeln!(self.stdin, "{cmd}").and_then(|_| self.stdin.flush()).is_ok()
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

thread_local! {
    static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) };
    /// 영역 선택 중 미리 띄워 둔 녹화 프로세스
    static PENDING: RefCell<Option<RecHost>> = const { RefCell::new(None) };
    /// 녹화 중인 프로세스
    static REC: RefCell<Option<RecHost>> = const { RefCell::new(None) };
    /// 캡처하려고 편집기를 숨겨 둔 상태 (취소하면 다시 보이게)
    static EDITOR_HIDDEN: Cell<bool> = const { Cell::new(false) };
}

/// 화면을 찍기 전에: 떠 있는 편집기를 숨기고 화면에서 사라질 때까지 기다린다
fn hide_editor() {
    let t = Instant::now();
    if crate::editor::ipc::send_raw("hide") == Some(1) {
        EDITOR_HIDDEN.with(|c| c.set(true));
        wait_compose();
        metrics::log(&format!("editor hidden for capture ({:.1}ms)", metrics::ms(t)));
    }
}

/// 숨긴 창이 실제 화면에서 빠질 때까지 (화면 합성 한 번)
fn wait_compose() {
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
    }
}

/// 캡처를 취소했을 때: 숨겨 둔 편집기를 다시 보이게
pub fn restore_editor() {
    if EDITOR_HIDDEN.with(|c| c.replace(false)) {
        let _ = crate::editor::ipc::send_raw("show");
    }
}

/// 새 캡처·녹화가 편집기로 넘어간다 (편집기가 스스로 다시 나타남)
pub fn editor_taken() {
    EDITOR_HIDDEN.with(|c| c.set(false));
}

/// 편집기의 [캡처] 버튼: 편집기는 이미 스스로 숨었다
pub fn capture_from_editor() {
    if is_recording() || busy() {
        let _ = crate::editor::ipc::send_raw("show");
        return;
    }
    EDITOR_HIDDEN.with(|c| c.set(true));
    wait_compose();
    crate::overlay::begin();
    if !crate::overlay::is_active() {
        restore_editor();
    }
}

/// 트레이 메뉴의 영역 캡처
pub fn begin_capture() {
    if is_recording() || busy() {
        return;
    }
    hide_editor();
    crate::overlay::begin();
    if !crate::overlay::is_active() {
        restore_editor();
    }
}

/// 녹화 영역 선택을 띄우고, 그동안 커서가 있는 모니터로 녹화를 미리 준비한다.
fn enter_record_select(frame: &Frame) {
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let t = Instant::now();
    let host = RecHost::spawn(cursor.x, cursor.y);
    metrics::log(&format!("rec-host spawn {:.1}ms", metrics::ms(t)));
    PENDING.with(|c| *c.borrow_mut() = host);
    crate::rec_ui::begin_select(frame);
}

/// 영역 선택이 취소됐다.
pub fn cancel_record_select() {
    if let Some(mut h) = PENDING.with(|c| c.borrow_mut().take()) {
        h.send("cancel");
    }
    restore_editor();
}

pub fn is_recording() -> bool {
    REC.with(|r| r.borrow().is_some())
}

/// 녹화 중 주기적으로 (표시 창 타이머에서) 호출: 녹화 프로세스가 스스로 끝났으면 (시작 실패 등) 표시를 내린다.
pub fn poll_recording() {
    let dead = REC.with(|r| r.borrow_mut().as_mut().is_some_and(|h| !h.alive()));
    if dead {
        REC.with(|r| r.borrow_mut().take());
        crate::rec_ui::hide_indicator();
        metrics::log("rec-host가 먼저 끝남");
        restore_editor();
    }
}

fn busy() -> bool {
    crate::overlay::is_active() || crate::rec_ui::is_selecting() || HOLD.with(|h| h.borrow().is_some())
}
/// 단축키가 눌렸다. `vk`는 단축키의 주 키 (홀드 판정용).
pub fn on_hotkey(host: HWND, vk: i32) {
    if is_recording() {
        stop_recording();
        return;
    }
    if busy() {
        return;
    }
    let t0 = Instant::now();
    hide_editor();
    let Some((frame, gt)) = screen::grab() else {
        metrics::log("grab 실패");
        restore_editor();
        return;
    };
    HOLD.with(|h| *h.borrow_mut() = Some(Hold { frame, gt, t0, vk }));
    unsafe {
        SetTimer(Some(host), TIMER_HOLD, HOLD_POLL_MS, None);
    }
}

pub fn on_hold_timer(host: HWND) {
    let decision = HOLD.with(|h| {
        let b = h.borrow();
        let hold = b.as_ref()?;
        let down = unsafe { GetAsyncKeyState(hold.vk) } as u16 & 0x8000 != 0;
        let held_ms = hold.t0.elapsed().as_millis();
        if !down {
            Some(false)
        } else if held_ms >= HOLD_MS {
            Some(true)
        } else {
            None
        }
    });
    let Some(record) = decision else { return };
    unsafe {
        let _ = KillTimer(Some(host), TIMER_HOLD);
    }
    let Some(hold) = HOLD.with(|h| h.borrow_mut().take()) else { return };
    if record {
        metrics::log(&format!("hold → 녹화 모드 ({}ms)", hold.t0.elapsed().as_millis()));
        enter_record_select(&hold.frame);
    } else {
        metrics::log(&format!("tap → 스크린샷 ({}ms)", hold.t0.elapsed().as_millis()));
        crate::overlay::begin_with(hold.frame, hold.gt, hold.t0);
    }
}

/// 트레이 메뉴에서 바로 녹화 영역 선택
pub fn begin_record_select() {
    if is_recording() || busy() {
        return;
    }
    hide_editor();
    match screen::grab() {
        Some((frame, _)) => enter_record_select(&frame),
        None => restore_editor(),
    }
}

pub fn start_recording(region: RECT) {
    let host = PENDING.with(|c| c.borrow_mut().take()).or_else(|| {
        // 트레이 메뉴 등 준비 없이 들어온 경우
        RecHost::spawn((region.left + region.right) / 2, (region.top + region.bottom) / 2)
    });
    let Some(mut host) = host else {
        restore_editor();
        crate::util::message_box("녹화를 시작하지 못했어요. (녹화 프로세스 실행 실패)");
        return;
    };
    if !host.send(&format!("start {} {} {} {}", region.left, region.top, region.right, region.bottom)) {
        restore_editor();
        crate::util::message_box("녹화를 시작하지 못했어요. (녹화 프로세스 응답 없음)");
        return;
    }
    crate::rec_ui::show_indicator(recorder::effective_region(&region));
    REC.with(|c| *c.borrow_mut() = Some(host));
}

pub fn stop_recording() {
    let Some(mut host) = REC.with(|c| c.borrow_mut().take()) else { return };
    crate::rec_ui::hide_indicator();
    // 마무리·저장·편집기 열기는 녹화 프로세스가 한다. 기다리지 않는다.
    // 녹화 프로세스가 띄우는 편집기가 앞으로 나올 수 있게 허용 (단축키를 받은 지금만 가능)
    unsafe {
        let _ = AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY);
    }
    // 녹화 프로세스가 결과를 편집기로 넘기면 편집기가 다시 나타난다
    if host.send("stop") {
        editor_taken();
    } else {
        restore_editor();
    }
    metrics::log(&format!("tray after rec: {}", metrics::memory_summary()));
}

/// 트레이 종료 시: 녹화 중이면 저장하게 하고, 준비 중이면 취소.
pub fn shutdown() {
    stop_recording();
    cancel_record_select();
}

//! 캡처 단축키 흐름 (Windows는 `src/flow.rs`, 같은 규칙)
//!
//! - 누른 순간 화면을 정지 캡처해 둔다 (누른 시점 보존).
//! - HOLD_MS 안에 떼면 스크린샷 → 정지 화면 오버레이.
//! - 계속 누르고 있으면 녹화 → 실제 화면 위 영역 선택 → 놓는 즉시 녹화 시작.
//! - 녹화 중 단축키를 누르면 정지.
//! macOS 단축키는 뗀 순간도 알려 주므로 Windows처럼 키 상태를 훑지 않는다.
//!
//! 편집기가 떠 있으면 화면을 찍기 전에 숨긴다. 새 캡처·녹화가 편집기로 들어가면 편집기가 스스로 다시 나타나고,
//! 취소하면 다시 보이게 한다.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::Instant;

use super::cg::{self, Rect};
use super::overlay::{self, Mode};
use super::screen::{self, Frame};
use super::{rec_ui, rt};
use crate::editor::ipc;
use crate::{handoff, metrics, util};

const HOLD_MS: u128 = 400;

struct Hold {
    frame: Frame,
    t0: Instant,
    /// 한 번의 누름마다 번호 (늦게 도착한 타이머가 다음 누름을 건드리지 않게)
    seq: u64,
}

/// 녹화 전용 자식 프로세스 (`--rec-host`). 녹화가 끝나면 프로세스째 사라져 메모리가 상주 프로세스에 남지 않는다.
struct RecHost {
    child: Child,
    stdin: ChildStdin,
}

impl RecHost {
    fn spawn(x: f64, y: f64) -> Option<RecHost> {
        let exe = std::env::current_exe().ok()?;
        let mut child = Command::new(exe)
            .args(["--rec-host", &format!("{x}"), &format!("{y}")])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| metrics::log(&format!("rec-host 실행 실패: {e}")))
            .ok()?;
        let stdin = child.stdin.take()?;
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
    static SEQ: Cell<u64> = const { Cell::new(0) };
    static PENDING: RefCell<Option<RecHost>> = const { RefCell::new(None) };
    static REC: RefCell<Option<RecHost>> = const { RefCell::new(None) };
    static EDITOR_HIDDEN: Cell<bool> = const { Cell::new(false) };
}

/// 숨긴 창이 실제 화면에서 빠질 때까지 (화면 합성 몇 번)
fn wait_compose() {
    std::thread::sleep(std::time::Duration::from_millis(50));
}

/// 화면을 찍기 전에: 떠 있는 편집기를 숨긴다
fn hide_editor() {
    let t = Instant::now();
    if ipc::send_raw("hide") == Some(1) {
        EDITOR_HIDDEN.with(|c| c.set(true));
        wait_compose();
        metrics::log(&format!("editor hidden for capture ({:.1}ms)", metrics::ms(t)));
    }
}

/// 캡처를 취소했을 때: 숨겨 둔 편집기를 다시 보이게
pub fn restore_editor() {
    if EDITOR_HIDDEN.with(|c| c.replace(false)) {
        let _ = ipc::send_raw("show");
    }
}

/// 새 캡처·녹화가 편집기로 넘어간다 (편집기가 스스로 다시 나타남)
fn editor_taken() {
    EDITOR_HIDDEN.with(|c| c.set(false));
}

fn busy() -> bool {
    overlay::is_active() || HOLD.with(|h| h.borrow().is_some())
}

pub fn is_recording() -> bool {
    REC.with(|r| r.borrow().is_some())
}

/// 떠 있는 편집기에 넘기고, 없으면 새로 띄운다
pub fn open_or_spawn(cmd: &str, args: &[String]) -> std::io::Result<()> {
    let t = Instant::now();
    if ipc::send_to_existing(cmd) {
        metrics::log(&format!("editor: 떠 있는 편집기로 넘김 ({:.1}ms)", metrics::ms(t)));
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    Command::new(exe).args(args).stdin(Stdio::null()).spawn().map(|_| ())
}

/// 트레이 클릭·메뉴: 편집기 열기 (떠 있으면 앞으로, 없으면 최근 히스토리로)
pub fn open_editor() {
    if open_or_spawn("show", &["--edit-history".into()]).is_err() {
        metrics::log("tray: 편집기를 띄우지 못함");
    }
}

// ---------- 스크린샷 ----------

fn shot_overlay(frame: Frame) {
    let ok = overlay::begin(Mode::Shot(frame), Box::new(on_shot_done));
    if !ok {
        restore_editor();
    }
}

fn on_shot_done(rect: Option<Rect>, frame: Option<Frame>) {
    let (Some(r), Some(frame)) = (rect, frame) else {
        restore_editor();
        return;
    };
    let shot = frame
        .shot_at(r.origin.x + r.size.w / 2.0, r.origin.y + r.size.h / 2.0)
        .or_else(|| frame.shot_at(r.origin.x, r.origin.y));
    let Some((shot, pr)) = shot.and_then(|s| s.px_rect(&r).map(|pr| (s, pr))) else {
        restore_editor();
        return;
    };
    let t = Instant::now();
    let px = shot.crop(pr);
    let (w, h) = (pr.2, pr.3);
    if let Err(e) = crate::clipboard::copy_bgra_ex(util::HWND, w as i32, h as i32, &px, true) {
        metrics::log(&format!("clipboard 실패: {e}"));
    }
    let path = match handoff::write_px(w, h, &px) {
        Ok(p) => p,
        Err(e) => {
            metrics::log(&format!("handoff 실패: {e}"));
            restore_editor();
            return;
        }
    };
    drop(frame);
    let ms = handoff::unix_ms();
    let p = path.to_string_lossy().to_string();
    let r = open_or_spawn(&format!("image\t{p}\t{ms}"), &["--edit".into(), p.clone(), "--t".into(), ms.to_string()]);
    match r {
        Ok(()) => editor_taken(),
        Err(e) => {
            metrics::log(&format!("editor 실행 실패: {e}"));
            let _ = std::fs::remove_file(&path);
            restore_editor();
        }
    }
    metrics::log(&format!("shot {w}x{h} → clipboard + editor in {:.1}ms", metrics::ms(t)));
}

/// 트레이 메뉴의 영역 캡처
pub fn begin_capture() {
    if is_recording() || busy() {
        return;
    }
    hide_editor();
    match screen::grab() {
        Ok(f) => shot_overlay(f),
        Err(e) => grab_failed(&e),
    }
}

/// 편집기의 [캡처] 버튼: 편집기는 이미 스스로 숨었다
pub fn capture_from_editor() {
    if is_recording() || busy() {
        let _ = ipc::send_raw("show");
        return;
    }
    EDITOR_HIDDEN.with(|c| c.set(true));
    wait_compose();
    match screen::grab() {
        Ok(f) => shot_overlay(f),
        Err(e) => grab_failed(&e),
    }
}

fn grab_failed(e: &str) {
    metrics::log(&format!("grab 실패: {e}"));
    restore_editor();
    if !screen::ensure_permission() {
        util::message_box(
            "화면을 찍으려면 화면 기록 권한이 필요해요.\n시스템 설정 › 개인정보 보호 및 보안 › 화면 및 시스템 오디오 기록에서 pb-capture를 켠 뒤 다시 실행해 주세요.",
        );
    }
}

// ---------- 단축키 ----------

/// 단축키 누름(true)·뗌(false)
pub fn on_hotkey(pressed: bool) {
    // 단축키 바꾸기 팝업에서 누른 키는 팝업이 받는다
    if super::hotkey_ui::is_open() {
        return;
    }
    if !pressed {
        // 짧게 눌렀다 뗐다 → 스크린샷
        let hold = HOLD.with(|h| {
            let mut b = h.borrow_mut();
            if b.as_ref().is_some_and(|x| x.t0.elapsed().as_millis() < HOLD_MS) { b.take() } else { None }
        });
        if let Some(hold) = hold {
            metrics::log(&format!("tap → 스크린샷 ({}ms)", hold.t0.elapsed().as_millis()));
            shot_overlay(hold.frame);
        }
        return;
    }
    if is_recording() {
        stop_recording();
        return;
    }
    if busy() {
        return;
    }
    let t0 = Instant::now();
    hide_editor();
    let frame = match screen::grab() {
        Ok(f) => f,
        Err(e) => return grab_failed(&e),
    };
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    HOLD.with(|h| *h.borrow_mut() = Some(Hold { frame, t0, seq }));
    let wait = HOLD_MS.saturating_sub(t0.elapsed().as_millis()) as u64;
    rt::after_ms(wait, move || on_hold_timer(seq));
}

/// 누른 지 HOLD_MS가 지났는데 아직 안 뗐다 → 녹화
fn on_hold_timer(seq: u64) {
    let hold = HOLD.with(|h| {
        let mut b = h.borrow_mut();
        if b.as_ref().is_some_and(|x| x.seq == seq) { b.take() } else { None }
    });
    if let Some(hold) = hold {
        metrics::log(&format!("hold → 녹화 모드 ({}ms)", hold.t0.elapsed().as_millis()));
        drop(hold.frame);
        enter_record_select();
    }
}

// ---------- 녹화 ----------

/// 녹화 영역 선택을 띄우고, 그동안 녹화 프로세스를 미리 준비한다.
fn enter_record_select() {
    let c = cg::cursor();
    let t = Instant::now();
    let host = RecHost::spawn(c.x, c.y);
    metrics::log(&format!("rec-host spawn {:.1}ms", metrics::ms(t)));
    PENDING.with(|p| *p.borrow_mut() = host);
    let ok = overlay::begin(
        Mode::Record,
        Box::new(|rect, _| match rect {
            Some(r) => start_recording(r),
            None => cancel_record_select(),
        }),
    );
    if !ok {
        cancel_record_select();
    }
}

/// 트레이 메뉴에서 바로 녹화 영역 선택
pub fn begin_record_select() {
    if is_recording() || busy() {
        return;
    }
    hide_editor();
    enter_record_select();
}

fn cancel_record_select() {
    if let Some(mut h) = PENDING.with(|c| c.borrow_mut().take()) {
        h.send("cancel");
    }
    restore_editor();
}

fn start_recording(region: Rect) {
    let host = PENDING.with(|c| c.borrow_mut().take()).or_else(|| {
        RecHost::spawn(region.origin.x + region.size.w / 2.0, region.origin.y + region.size.h / 2.0)
    });
    let Some(mut host) = host else {
        restore_editor();
        util::message_box("녹화를 시작하지 못했어요. (녹화 프로세스 실행 실패)");
        return;
    };
    let r = region;
    if !host.send(&format!("start {} {} {} {}", r.origin.x, r.origin.y, r.right(), r.bottom())) {
        restore_editor();
        util::message_box("녹화를 시작하지 못했어요. (녹화 프로세스 응답 없음)");
        return;
    }
    rec_ui::show_indicator(super::recorder::effective_region(&region));
    REC.with(|c| *c.borrow_mut() = Some(host));
}

/// 녹화 중 주기적으로 (표시 창 타이머에서) 호출: 녹화 프로세스가 스스로 끝났으면 (시작 실패 등) 표시를 내린다.
pub fn poll_recording() {
    let dead = REC.with(|r| r.borrow_mut().as_mut().is_some_and(|h| !h.alive()));
    if dead {
        REC.with(|r| r.borrow_mut().take());
        rec_ui::hide_indicator();
        metrics::log("rec-host가 먼저 끝남");
        restore_editor();
    }
}

pub fn stop_recording() {
    let Some(mut host) = REC.with(|c| c.borrow_mut().take()) else { return };
    rec_ui::hide_indicator();
    // 마무리·저장·편집기 열기는 녹화 프로세스가 한다. 기다리지 않는다.
    if host.send("stop") {
        editor_taken();
    } else {
        restore_editor();
    }
    metrics::log(&format!("tray after rec: {}", metrics::memory_summary()));
}

/// 종료할 때: 녹화 중이면 저장하게 하고, 준비 중이면 취소
pub fn shutdown() {
    stop_recording();
    if let Some(mut h) = PENDING.with(|c| c.borrow_mut().take()) {
        h.send("cancel");
    }
}

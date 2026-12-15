//! macOS용 `crate::util` (Windows는 `src/util.rs`).
//! 편집기가 쓰는 것만 같은 이름으로 둔다: 시각·파일 이름·폴더·알림 창.

use std::path::PathBuf;

/// Windows의 창 핸들 자리를 채우는 빈 값.
/// 편집기 코드(app.rs)가 클립보드 소유 창·파일 열기 창의 부모로 `HWND`를 넘기는데,
/// macOS에는 해당 개념이 필요 없어서 같은 이름의 빈 타입으로 둔다 (Windows 코드를 덜 건드리려고).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct HWND;

/// 현지 시각 (년, 월, 일, 시, 분, 초, 밀리초)
pub fn local_parts() -> (i32, u32, u32, u32, u32, u32, u32) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    (
        tm.tm_year + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_hour as u32,
        tm.tm_min as u32,
        tm.tm_sec as u32,
        now.subsec_millis(),
    )
}

/// 파일 이름용 현지 시각 `YYYYMMDD-HHMMSS`
pub fn local_stamp() -> String {
    let (y, mo, d, h, mi, s, _) = local_parts();
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// `dir/prefix-YYYYMMDD-HHMMSS.ext` (겹치면 -2, -3 …)
pub fn unique_path(dir: &std::path::Path, prefix: &str, ext: &str) -> PathBuf {
    let base = format!("{prefix}-{}", local_stamp());
    let mut path = dir.join(format!("{base}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{base}-{n}.{ext}"));
        n += 1;
    }
    path
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// 사진 폴더 (~/Pictures)
pub fn pictures_dir() -> PathBuf {
    home().join("Pictures")
}

/// 기록·설정·로그 폴더: ~/Library/Application Support/pebbles/capture
pub fn data_dir() -> PathBuf {
    home().join("Library").join("Application Support").join("pebbles").join("capture")
}

/// (배율, 작업 영역 너비, 높이) — 너비·높이는 논리 좌표(포인트). 메뉴 막대·Dock을 뺀 주 화면 기준.
/// 편집기 첫 창 크기 어림값용. 못 읽으면 1배 1440×900.
pub fn screen_metrics() -> (f32, f32, f32) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;
    let fallback = (1.0, 1440.0, 900.0);
    let Some(mtm) = MainThreadMarker::new() else { return fallback };
    let Some(screen) = NSScreen::mainScreen(mtm) else { return fallback };
    let frame = screen.visibleFrame();
    (
        screen.backingScaleFactor() as f32,
        frame.size.width as f32,
        frame.size.height as f32,
    )
}

/// 경고 창. 메인 스레드가 아니면 띄울 수 없어서 로그에만 남긴다.
pub fn message_box(text: &str) {
    alert(text);
}

fn alert(text: &str) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSApplication};
    use objc2_foundation::NSString;
    crate::metrics::log(&format!("message: {text}"));
    let Some(mtm) = MainThreadMarker::new() else { return };
    // 편집기 창이 뜨기 전이면 앱 객체가 없을 수 있다
    let _ = NSApplication::sharedApplication(mtm);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("pb-capture"));
    alert.setInformativeText(&NSString::from_str(text));
    alert.runModal();
}

/// 버튼 여러 개짜리 질문 창. 누른 버튼 번호(0부터)를 돌려준다. 메인 스레드가 아니면 마지막 버튼(취소 쪽)으로 본다.
pub fn ask(title: &str, text: &str, buttons: &[&str]) -> usize {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation::NSString;
    let Some(mtm) = MainThreadMarker::new() else { return buttons.len().saturating_sub(1) };
    let app = NSApplication::sharedApplication(mtm);
    // 터미널·Finder에서 바로 띄운 실행 파일은 앱으로 취급되지 않아 창이 뒤에 숨을 수 있다
    if app.activationPolicy() == NSApplicationActivationPolicy::Prohibited {
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    for b in buttons {
        alert.addButtonWithTitle(&NSString::from_str(b));
    }
    let r = alert.runModal();
    (r - NSAlertFirstButtonReturn).clamp(0, buttons.len() as isize - 1) as usize
}

/// 표준 출력에 쓴다 (`--mcp-setup` 같은 안내문)
pub fn print_out(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}

//! 설치 · 업데이트 · 제거 — macOS용 `crate::install` (Windows는 `src/install.rs`). 관리자 권한 없이 내 계정에만.
//!
//! - 위치: `~/Applications/pb-capture.app` (메뉴 막대 전용 앱: Dock에 안 보임, LSUIElement)
//!   실행 파일은 `pb-capture.app/Contents/MacOS/pb-capture`. 앱 묶음이어야 Launchpad·Spotlight에서 찾을 수 있고,
//!   화면 기록 권한도 앱 이름으로 묶인다.
//! - 서명: 서명 없는 앱은 권한 목록에서 매번 새 앱으로 보일 수 있어 ad-hoc 서명(`codesign -s -`)을 한다.
//!   ad-hoc 서명은 실행 파일이 바뀌면 달라지므로, 업데이트 뒤에는 화면 기록 권한을 다시 켜야 할 수 있다.
//! - 설치 위치 밖의 실행 파일을 그냥 실행하면(메뉴 막대 모드) 처음 한 번 "설치할까요?"를 묻는다.
//!   [지금 위치에서 실행]을 고른 경로는 기억해 두고 다시 묻지 않는다 (settings `install_skip`, Windows와 같음).
//! - 업데이트: 떠 있는 메뉴 막대 앱을 닫고 새 실행 파일을 임시 이름으로 복사한 뒤 이름을 바꿔 덮는다.
//!   옛 파일로 떠 있는 편집기·MCP 서버는 그대로 돈다 (macOS는 실행 중인 파일을 바꿔도 된다).
//! - 캡처 기록·설정(`~/Library/Application Support/pebbles/capture`)은 설치와 따로 있어 업데이트해도 그대로다.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::editor::ipc;
use crate::mac::autostart;
use crate::{metrics, settings, util};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const BUNDLE_ID: &str = "com.pebbles.pb-capture";
const ICON_PNG: &[u8] = include_bytes!("../../../../assets/icons/pb-capture-256.png");

/// `~/Applications/pb-capture.app`
pub fn dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Applications").join("pb-capture.app")
}

pub fn exe() -> PathBuf {
    dir().join("Contents").join("MacOS").join("pb-capture")
}

fn plist_path() -> PathBuf {
    dir().join("Contents").join("Info.plist")
}

fn same_path(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

fn current_exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// 지금 설치 위치의 실행 파일로 돌고 있는지
pub fn is_installed_exe() -> bool {
    current_exe().is_some_and(|me| same_path(&me, &exe()))
}

/// 설치돼 있으면 그 버전 (Info.plist에서 읽고, 못 읽으면 "?")
pub fn installed_version() -> Option<String> {
    if !exe().exists() {
        return None;
    }
    let text = std::fs::read_to_string(plist_path()).unwrap_or_default();
    let v = text
        .split("<key>CFBundleShortVersionString</key>")
        .nth(1)
        .and_then(|r| r.split("<string>").nth(1))
        .and_then(|r| r.split("</string>").next())
        .map(str::to_string);
    Some(v.unwrap_or_else(|| "?".into()))
}

// ---------- 처음 실행 때 묻기 ----------

/// 메뉴 막대 모드로 시작할 때 부른다. `true`면 설치된 앱을 새로 띄웠거나 닫기로 했으니 이 프로세스는 끝내야 한다.
pub fn offer() -> bool {
    if is_installed_exe() {
        return false;
    }
    let Some(me) = current_exe() else { return false };
    let me_str = me.display().to_string();
    if settings::get("install_skip").is_some_and(|p| same_path(Path::new(&p), &me)) {
        return false;
    }
    let dir = dir();
    let text = match installed_version() {
        None => format!(
            "pb-capture를 이 Mac에 설치할까요?\n\n\
             설치 위치: {}\n\
             · Launchpad·Spotlight에서 찾을 수 있어요\n\
             · 관리자 권한은 필요 없어요",
            dir.display()
        ),
        Some(v) if v == VERSION => format!(
            "같은 버전({v})이 이미 설치돼 있어요. 이 실행 파일로 다시 설치할까요?\n\n설치 위치: {}",
            dir.display()
        ),
        Some(v) => format!(
            "설치된 pb-capture {v}을(를) 이 버전({VERSION})으로 바꿀까요?\n\n\
             설치 위치: {}\n\
             캡처 기록과 설정은 그대로 남아요.",
            dir.display()
        ),
    };
    match util::ask("pb-capture 설치", &text, &["설치", "지금 위치에서 실행", "닫기"]) {
        0 => match install() {
            Ok(()) => {
                launch_installed();
                true
            }
            Err(e) => {
                util::message_box(&format!("설치하지 못했어요.\n{e}\n\n지금 위치에서 실행할게요."));
                false
            }
        },
        1 => {
            settings::set("install_skip", &me_str);
            metrics::log(&format!("install: 건너뜀 ({me_str})"));
            false
        }
        _ => true,
    }
}

/// 설치된 앱을 메뉴 막대 모드로 띄운다 (`--installed`: 설치 완료 알림).
/// `open`으로 띄워야 앱 묶음으로 실행돼서 권한이 앱 이름으로 묶인다.
pub fn launch_installed() {
    let r = Command::new("open").arg("-n").arg(dir()).args(["--args", "--installed"]).status();
    if !r.is_ok_and(|s| s.success()) {
        util::message_box("설치는 됐지만 실행하지 못했어요.");
    }
}

// ---------- 설치 ----------

pub fn install() -> Result<(), String> {
    let src = current_exe().ok_or("지금 실행 파일 경로를 알 수 없어요")?;
    let app = dir();
    let dst = exe();
    let macos = dst.parent().unwrap().to_path_buf();
    let res = app.join("Contents").join("Resources");
    for d in [&macos, &res] {
        std::fs::create_dir_all(d).map_err(|e| format!("폴더를 만들지 못했어요: {}\n{e}", d.display()))?;
    }

    // 떠 있는 메뉴 막대 앱은 어느 폴더 것이든 닫는다 (새 앱과 단축키·아이콘이 겹치므로)
    close_tray();

    if !same_path(&src, &dst) {
        let tmp = macos.join(".pb-capture.tmp");
        let copied = std::fs::copy(&src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst));
        if let Err(e) = copied {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("실행 파일을 복사하지 못했어요.\n{e}"));
        }
    }
    std::fs::write(plist_path(), info_plist()).map_err(|e| format!("Info.plist를 쓰지 못했어요.\n{e}"))?;
    if let Err(e) = write_icon(&res) {
        metrics::log(&format!("install: 아이콘 실패 {e}"));
    }
    // ad-hoc 서명 (실패해도 실행은 된다)
    match Command::new("codesign").args(["--force", "--sign", "-"]).arg(&app).output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => metrics::log(&format!("install: 서명 실패 {}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => metrics::log(&format!("install: 서명 실패 {e}")),
    }
    // Launchpad·Spotlight에 바로 보이게
    let _ = Command::new("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister")
        .arg("-f")
        .arg(&app)
        .output();
    // 자동 실행이 켜져 있었으면(옛 위치 포함) 설치 위치로 옮긴다. 꺼져 있으면 그대로 둔다.
    if autostart::registered().is_some() {
        let _ = autostart::set_exe(&dst.display().to_string());
    }
    metrics::log(&format!("install: {VERSION} → {}", app.display()));
    Ok(())
}

fn info_plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>{BUNDLE_ID}</string>
	<key>CFBundleName</key>
	<string>pb-capture</string>
	<key>CFBundleDisplayName</key>
	<string>pebbles-capture</string>
	<key>CFBundleExecutable</key>
	<string>pb-capture</string>
	<key>CFBundleIconFile</key>
	<string>pb-capture</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{VERSION}</string>
	<key>CFBundleVersion</key>
	<string>{VERSION}</string>
	<key>LSMinimumSystemVersion</key>
	<string>14.0</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
"#
    )
}

/// 256px PNG → pb-capture.icns (macOS 기본 도구 sips·iconutil)
fn write_icon(res: &Path) -> Result<(), String> {
    let work = std::env::temp_dir().join(format!("pb-capture-icon-{}", std::process::id()));
    let set = work.join("pb-capture.iconset");
    std::fs::create_dir_all(&set).map_err(|e| e.to_string())?;
    let src = work.join("src.png");
    std::fs::write(&src, ICON_PNG).map_err(|e| e.to_string())?;
    let run = |args: &[&str], out: &Path| -> Result<(), String> {
        let o = Command::new(args[0]).args(&args[1..]).arg(out).output().map_err(|e| e.to_string())?;
        if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
    };
    let r = (|| {
        for (name, px) in [("16x16", 16), ("16x16@2x", 32), ("32x32", 32), ("32x32@2x", 64), ("128x128", 128), ("128x128@2x", 256), ("256x256", 256)] {
            let p = px.to_string();
            let s = src.display().to_string();
            run(&["sips", "-z", &p, &p, &s, "--out"], &set.join(format!("icon_{name}.png")))?;
        }
        run(&["iconutil", "-c", "icns", &set.display().to_string(), "-o"], &res.join("pb-capture.icns"))
    })();
    let _ = std::fs::remove_dir_all(&work);
    r
}

/// 떠 있는 메뉴 막대 앱에 끝내라고 하고, 소켓이 닫힐 때까지 조금 기다린다
fn close_tray() {
    if ipc::send_to("tray", "quit").is_none() {
        return;
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(100));
        if ipc::send_to("tray", "ping").is_none() {
            return;
        }
    }
    metrics::log("install: 메뉴 막대 앱이 3초 안에 끝나지 않음");
}

/// 설치 위치의 실행 파일로 떠 있는 다른 프로세스(편집기·MCP 서버·녹화 도우미) 모두 끝내기
fn kill_installed(exe: &Path) {
    let Ok(o) = Command::new("pgrep").arg("-f").arg(exe).output() else { return };
    let me = std::process::id();
    for pid in String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
        if pid != me {
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
    }
}

// ---------- 제거 ----------

/// `--uninstall`. `yes`: 묻지 않고 프로그램만 지운다 (기록·설정은 남김).
pub fn uninstall(yes: bool) {
    let app = dir();
    let exe = exe();
    let mut remove_data = false;
    if !yes {
        let text = format!(
            "pb-capture를 제거할까요?\n\n\
             · 실행 중인 pb-capture(메뉴 막대·편집기)를 닫아요\n\
             · 앱과 로그인 시 자동 실행 등록을 지워요\n\n\
             위치: {}",
            app.display()
        );
        if util::ask("pb-capture 제거", &text, &["제거", "취소"]) != 0 {
            return;
        }
        let text = format!("캡처 기록과 설정도 지울까요?\n\n{}\n\n[남겨 두기]를 고르면 다시 설치했을 때 이어서 써요.", util::data_dir().display());
        remove_data = util::ask("pb-capture 제거", &text, &["남겨 두기", "지우기"]) == 1;
    }
    metrics::log(&format!("uninstall: 시작 (기록 삭제 {remove_data})"));
    close_tray();
    kill_installed(&exe);
    if autostart::registered().is_some_and(|r| same_path(Path::new(&r), &exe) || !Path::new(&r).exists()) {
        let _ = autostart::set(false);
    }
    let _ = std::fs::remove_dir_all(&app);
    if remove_data {
        let _ = std::fs::remove_dir_all(util::data_dir());
    } else {
        metrics::log("uninstall: 끝");
    }
    if !yes {
        util::message_box("pb-capture를 제거했어요.");
    }
}

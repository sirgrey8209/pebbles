//! 로그인 시 자동 실행 (Windows는 `src/autostart.rs`, HKCU Run 키)
//!
//! 사용자 LaunchAgent `~/Library/LaunchAgents/com.pebbles.pb-capture.plist`에 실행 파일 경로를 적는다.
//! 앱 번들이 아니어도 되고, Windows처럼 "다른 위치의 실행 파일로 등록됨"을 알 수 있다.

use std::path::PathBuf;

const LABEL: &str = "com.pebbles.pb-capture";

pub enum State {
    Off,
    On,
    /// 다른 위치의 실행 파일로 등록됨
    Other(String),
}

fn plist() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library").join("LaunchAgents").join(format!("{LABEL}.plist"))
}

/// 등록된 실행 파일 경로
pub fn registered() -> Option<String> {
    let text = std::fs::read_to_string(plist()).ok()?;
    let start = text.find("<key>ProgramArguments</key>")?;
    let rest = &text[start..];
    let s = rest.find("<string>")? + "<string>".len();
    let e = rest[s..].find("</string>")?;
    Some(unescape(&rest[s..s + e]))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn current() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
}

pub fn state() -> State {
    match registered() {
        None => State::Off,
        Some(p) if p == current() => State::On,
        Some(p) => State::Other(p),
    }
}

pub fn set(on: bool) -> Result<(), String> {
    if on { set_exe(&current()) } else { std::fs::remove_file(plist()).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e.to_string()) }) }
}

pub fn set_exe(exe: &str) -> Result<(), String> {
    let path = plist();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#,
        escape(exe)
    );
    std::fs::write(&path, text).map_err(|e| e.to_string())
}

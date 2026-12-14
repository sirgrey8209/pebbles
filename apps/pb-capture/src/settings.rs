//! 사용자 설정 `%LOCALAPPDATA%\pebbles\capture\settings.txt` — 한 줄에 `키<TAB>값`

use crate::metrics;

fn path() -> std::path::PathBuf {
    metrics::log_path().with_file_name("settings.txt")
}

pub fn get(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(path()).ok()?;
    let prefix = format!("{key}\t");
    text.lines().find_map(|l| l.strip_prefix(&prefix)).map(|v| v.trim().to_string())
}

/// 값을 바꾼다 (다른 줄은 그대로 둔다)
pub fn set(key: &str, value: &str) {
    write(key, Some(value));
}

/// 값을 지운다 (남은 줄이 없으면 파일도 지운다)
pub fn remove(key: &str) {
    write(key, None);
}

fn write(key: &str, value: Option<&str>) {
    let path = path();
    let prefix = format!("{key}\t");
    let mut lines: Vec<String> = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with(&prefix) && !l.trim().is_empty())
        .map(str::to_string)
        .collect();
    if let Some(v) = value {
        lines.push(format!("{key}\t{v}"));
    }
    if lines.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, lines.join("\n") + "\n") {
        metrics::log(&format!("설정 저장 실패: {e}"));
    }
}

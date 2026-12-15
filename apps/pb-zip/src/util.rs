//! 작은 공용 도구: 와이드 문자열, 메시지 상자, 폴더 위치, 설정, 시간 변환

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

pub fn error_box(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("pb-zip"), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
    }
}

pub fn known_folder(id: &windows::core::GUID, fallback: &str) -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                return s.into();
            }
        }
    }
    std::env::var_os("USERPROFILE").map(|u| PathBuf::from(u).join(fallback)).unwrap_or_else(std::env::temp_dir)
}

/// `%LOCALAPPDATA%\pebbles\zip` (설정)
pub fn data_dir() -> PathBuf {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_LocalAppData, "AppData\\Local").join("pebbles").join("zip")
}

pub fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 64)
}

pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else if v < 10.0 { format!("{v:.1} {}", U[i]) } else { format!("{v:.0} {}", U[i]) }
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    norm(a).eq_ignore_ascii_case(&norm(b))
}

// ---------- 설정 (key=value 한 줄씩) ----------

pub mod settings {
    use super::data_dir;

    fn path() -> std::path::PathBuf {
        data_dir().join("settings.ini")
    }

    pub fn get(key: &str) -> Option<String> {
        let text = std::fs::read_to_string(path()).ok()?;
        text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim().to_string()))
    }

    pub fn set(key: &str, value: &str) {
        let p = path();
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        let mut lines: Vec<String> = text
            .lines()
            .filter(|l| l.split_once('=').is_none_or(|(k, _)| k.trim() != key))
            .map(str::to_string)
            .collect();
        lines.push(format!("{key}={value}"));
        let _ = std::fs::create_dir_all(data_dir());
        let _ = std::fs::write(&p, lines.join("\n") + "\n");
    }

    /// 압축 수준 1..=9 (기본 6)
    pub fn level() -> u32 {
        get("level").and_then(|v| v.parse().ok()).filter(|l| (1..=9).contains(l)).unwrap_or(6)
    }

    pub fn open_after() -> bool {
        get("open_after").is_some_and(|v| v == "1")
    }
}

// ---------- 시간 ----------

const FT_UNIX_DIFF: u64 = 116_444_736_000_000_000; // 1601→1970, 100ns 단위

/// FILETIME(UTC, 100ns) → SystemTime
pub fn from_filetime(ft: u64) -> Option<SystemTime> {
    if ft < FT_UNIX_DIFF {
        return None;
    }
    let t = ft - FT_UNIX_DIFF;
    Some(UNIX_EPOCH + Duration::new(t / 10_000_000, ((t % 10_000_000) * 100) as u32))
}

fn to_filetime(t: SystemTime) -> u64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    d.as_secs() * 10_000_000 + (d.subsec_nanos() / 100) as u64 + FT_UNIX_DIFF
}

fn ft(v: u64) -> FILETIME {
    FILETIME { dwLowDateTime: v as u32, dwHighDateTime: (v >> 32) as u32 }
}

/// MS-DOS 날짜·시각(현지 시각) → SystemTime
pub fn from_dos(date: u16, time: u16) -> Option<SystemTime> {
    let local = SYSTEMTIME {
        wYear: 1980 + (date >> 9),
        wMonth: (date >> 5) & 0xF,
        wDay: date & 0x1F,
        wHour: time >> 11,
        wMinute: (time >> 5) & 0x3F,
        wSecond: (time & 0x1F) * 2,
        ..Default::default()
    };
    unsafe {
        let mut utc = SYSTEMTIME::default();
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        let mut f = FILETIME::default();
        SystemTimeToFileTime(&utc, &mut f).ok()?;
        from_filetime(((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64)
    }
}

/// SystemTime → MS-DOS (날짜, 시각) 현지 시각
pub fn to_dos(t: SystemTime) -> (u16, u16) {
    unsafe {
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft(to_filetime(t)), &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
            || local.wYear < 1980
        {
            return (0x21, 0); // 1980-01-01
        }
        let date = ((local.wYear - 1980) << 9) | (local.wMonth << 5) | local.wDay;
        let time = (local.wHour << 11) | (local.wMinute << 5) | (local.wSecond / 2);
        (date, time)
    }
}

pub fn unix_secs(t: SystemTime) -> u32 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs().min(u32::MAX as u64) as u32).unwrap_or(0)
}

pub fn set_mtime(f: &File, t: Option<SystemTime>) {
    if let Some(t) = t {
        let _ = f.set_modified(t);
    }
}

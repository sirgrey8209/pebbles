//! 로그와 성능 측정 (프로토타입 검증용)

use std::io::Write;
use std::path::PathBuf;

#[cfg(windows)]
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
#[cfg(windows)]
use windows::Win32::System::Threading::GetCurrentProcess;

#[cfg(not(windows))]
pub fn log_path() -> PathBuf {
    // macOS: ~/Library/Application Support/pebbles/capture
    crate::util::data_dir().join("prototype.log")
}

#[cfg(windows)]
pub fn log_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    // 기록·설정·로그 폴더: %LOCALAPPDATA%\pebbles\capture (install::data_dir가 이 폴더를 쓴다)
    base.join("pebbles").join("capture").join("prototype.log")
}

pub fn log(msg: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "[{now}] {msg}");
    }
}

/// macOS: (최대 상주 메모리 MB, 0). 지금 값 대신 최대값이라 참고용.
#[cfg(not(windows))]
pub fn memory_mb() -> (f64, f64) {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
        return (0.0, 0.0);
    }
    // macOS의 ru_maxrss는 바이트 단위
    (ru.ru_maxrss as f64 / 1048576.0, 0.0)
}

/// (작업 집합 MB, 전용 바이트 MB)
#[cfg(windows)]
pub fn memory_mb() -> (f64, f64) {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        );
        if ok.is_err() {
            return (0.0, 0.0);
        }
        (
            c.WorkingSetSize as f64 / 1048576.0,
            c.PrivateUsage as f64 / 1048576.0,
        )
    }
}

pub fn memory_summary() -> String {
    let (ws, private) = memory_mb();
    format!("working set {ws:.1}MB, private {private:.1}MB")
}

pub fn ms(since: std::time::Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

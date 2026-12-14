//! Windows 시작 시 자동 실행 (사용자 범위 Run 키, 관리자 권한 필요 없음)
//!
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 의 `pb-capture` 값 = `"<exe 경로>"`.
//! 켜져 있다 = 그 값이 지금 실행 중인 exe를 가리킨다. 다른 폴더의 exe를 가리키면 꺼진 것으로 보고,
//! 켜면 지금 exe로 바꿔 쓴다 (새 버전 폴더로 옮겼을 때).

use windows::Win32::System::Registry::*;
use windows::core::{PCWSTR, w};

use crate::metrics;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("pb-capture");

pub enum State {
    Off,
    /// 지금 exe로 켜져 있음
    On,
    /// 다른 폴더의 exe로 등록되어 있음
    Other(String),
}

fn current_exe() -> Option<String> {
    std::env::current_exe().ok().map(|p| p.display().to_string())
}

/// 등록된 값 (따옴표 벗김)
pub fn registered() -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if r.is_err() {
        return None;
    }
    let n = (size as usize / 2).saturating_sub(1).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim().trim_matches('"').to_string())
}

pub fn state() -> State {
    match (registered(), current_exe()) {
        (None, _) => State::Off,
        (Some(r), Some(me)) if r.eq_ignore_ascii_case(&me) => State::On,
        (Some(r), _) => State::Other(r),
    }
}

/// 켜기(지금 exe로) / 끄기. 실패하면 이유.
pub fn set(on: bool) -> Result<(), String> {
    if on {
        set_exe(&current_exe().ok_or("exe 경로를 알 수 없어요")?)
    } else {
        write(None)
    }
}

/// 지정한 exe로 켠다 (설치·업데이트 때 설치 위치로 옮기기)
pub fn set_exe(exe: &str) -> Result<(), String> {
    write(Some(exe))
}

fn write(exe: Option<&str>) -> Result<(), String> {
    let on = exe.is_some();
    let r = if let Some(exe) = exe {
        let data: Vec<u16> = format!("\"{exe}\"").encode_utf16().chain(Some(0)).collect();
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                REG_SZ.0,
                Some(data.as_ptr() as *const _),
                (data.len() * 2) as u32,
            )
        }
    } else {
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
        // 원래 없었으면 끈 것과 같다
        if r == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND { windows::Win32::Foundation::ERROR_SUCCESS } else { r }
    };
    if r.is_ok() {
        metrics::log(&format!("autostart {}", if on { "켬" } else { "끔" }));
        Ok(())
    } else {
        let e = windows::core::Error::from_hresult(r.to_hresult());
        metrics::log(&format!("autostart 설정 실패: {e}"));
        Err(e.message())
    }
}

/// `--autostart-test`: 켜기·확인·끄기를 실제 레지스트리로 점검한다 (원래 상태로 되돌림)
pub fn run_test() {
    let before = registered();
    let log = |m: String| metrics::log(&format!("autostart-test: {m}"));
    let name = |s: State| match s {
        State::Off => "Off".to_string(),
        State::On => "On".to_string(),
        State::Other(p) => format!("Other({p})"),
    };
    log(format!("처음: {}", name(state())));
    log(format!("켜기: {:?} → {}", set(true), name(state())));
    log(format!("끄기: {:?} → {}", set(false), name(state())));
    log(format!("한 번 더 끄기: {:?} → {}", set(false), name(state())));
    // 원래 값 되돌리기
    if let Some(v) = before {
        let data: Vec<u16> = format!("\"{v}\"").encode_utf16().chain(Some(0)).collect();
        let _ = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE, REG_SZ.0, Some(data.as_ptr() as *const _), (data.len() * 2) as u32)
        };
    }
    log(format!("되돌림: {}", name(state())));
}

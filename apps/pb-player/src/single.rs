//! 단일 창: pb-player 창은 하나만 뜬다.
//!
//! - 처음 뜬 프로세스가 대표가 된다(이름 있는 뮤텍스). 대표는 플레이어 창을 띄운다.
//! - 뒤에 뜬 프로세스는 파일 경로만 대표 창에 넘기고(WM_COPYDATA) 바로 끝난다.
//!   탐색기에서 영상 여러 개를 골라 열면 파일마다 exe가 따로 뜨는데, 이렇게 한 창으로 모인다.
//! - 대표 창은 받은 경로를 잠깐(OPEN_DELAY_MS) 모았다가 한 번에 연다 (main.rs의 OPEN_TIMER).
//! - 대표는 창을 닫기 시작할 때 뮤텍스를 놓는다. 닫힌 뒤 libmpv DLL을 내리느라 프로세스가
//!   몇 초 더 남는데, 그 사이에 연 파일이 닫히는 창으로 가지 않고 새 대표가 받게 하려는 것.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// WM_COPYDATA 구분용 ("pbpl")
pub const MAGIC: usize = 0x7062_706C;
const GIVE_UP: Duration = Duration::from_secs(5);

pub enum Start {
    /// 우리가 대표다. 뮤텍스 핸들은 창을 닫을 때 놓는다 (만들지 못했으면 None — 혼자 동작)
    Main(Option<HANDLE>),
    /// 다른 창에 넘겼다. 이 프로세스는 끝내면 된다
    Forwarded,
}

pub fn claim(files: &[String]) -> Start {
    let started = Instant::now();
    loop {
        let h = unsafe { CreateMutexW(None, false, w!("Local\\pebbles.pb-player")) };
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        match h {
            Ok(h) if !existed => return Start::Main(Some(h)),
            Ok(h) => unsafe {
                let _ = CloseHandle(h);
            },
            Err(_) => return Start::Main(None),
        }
        // 대표가 막 떠서 아직 창이 없을 수 있으니 잠깐 기다리며 다시 본다
        if let Ok(w) = unsafe { FindWindowW(crate::CLASS, None) }
            && send(w, files)
        {
            return Start::Forwarded;
        }
        if started.elapsed() > GIVE_UP {
            return Start::Main(None); // 대표가 응답하지 않으면 혼자 띄운다
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 경로들을 NUL로 이어 보낸다. 파일이 없으면 빈 데이터 = "창만 앞으로"
fn send(w: HWND, files: &[String]) -> bool {
    let mut data: Vec<u16> = Vec::new();
    for f in files {
        data.extend(f.encode_utf16());
        data.push(0);
    }
    unsafe {
        // 탐색기가 띄운 우리는 창을 앞으로 가져올 권한이 있다 — 그 권한을 대표에게 넘긴다
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, Some(&mut pid));
        let _ = AllowSetForegroundWindow(pid);
    }
    let cds = COPYDATASTRUCT { dwData: MAGIC, cbData: (data.len() * 2) as u32, lpData: data.as_ptr() as *mut _ };
    let mut result = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(w, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 2000, Some(&mut result))
    };
    r.0 != 0 && result == 1
}

/// WM_COPYDATA의 lparam → 경로들 (우리 것이 아니면 None)
pub unsafe fn receive(lp: LPARAM) -> Option<Vec<String>> {
    let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
    if cds.dwData != MAGIC {
        return None;
    }
    if cds.cbData == 0 || cds.lpData.is_null() {
        return Some(Vec::new());
    }
    let words = unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2) };
    Some(words.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
}

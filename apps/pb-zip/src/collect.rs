//! 여러 파일을 골라 메뉴를 누르면 탐색기는 파일마다 pb-zip.exe를 따로 띄운다.
//! 처음 뜬 프로세스가 대표가 되어 잠깐(마지막 도착 후 0.25초) 나머지의 경로를 받아 모은 뒤 한 번에 처리한다.
//! 나머지 프로세스는 경로만 넘기고 바로 끝난다.
//!
//! - 대표 찾기: 이름 있는 뮤텍스(동사 + 폴더별) + 메시지 전용 창(WM_COPYDATA로 받기)
//! - 대표가 받기를 마치면 창을 닫고 뮤텍스를 놓는다. 그 뒤에 뜬 프로세스는 새 대표가 된다.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const MAGIC: usize = 0x707A_6970; // "pzip"
const IDLE: Duration = Duration::from_millis(250);
const GIVE_UP: Duration = Duration::from_secs(5);

thread_local! {
    static GOT: RefCell<(Vec<PathBuf>, Instant, bool)> = RefCell::new((Vec::new(), Instant::now(), true));
}

fn key(verb: &str, first: &std::path::Path) -> String {
    // 같은 폴더에서 같은 동사끼리만 모은다
    let parent = first.parent().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in parent.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    format!("pb-zip-{verb}-{h:016x}")
}

/// 대표면 모은 경로 전체를, 다른 대표에게 넘겼으면 None
pub fn gather(verb: &str, paths: Vec<PathBuf>) -> Option<Vec<PathBuf>> {
    let Some(first) = paths.first().cloned() else { return Some(paths) };
    let key = key(verb, &first);
    let mutex_name = HSTRING::from(format!("Local\\{key}"));
    let title = HSTRING::from(&key);
    let started = Instant::now();
    let mutex = loop {
        let h = unsafe { CreateMutexW(None, false, &mutex_name) };
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        match h {
            Ok(h) if !existed => break Some(h),
            Ok(h) => unsafe {
                let _ = CloseHandle(h);
            },
            Err(_) => break None,
        }
        if let Ok(w) = unsafe { FindWindowExW(Some(HWND_MESSAGE), None, w!("PbZipCollect"), &title) }
            && send(w, &paths)
        {
            return None;
        }
        if started.elapsed() > GIVE_UP {
            break None; // 대표가 응답하지 않으면 혼자 처리
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let Some(mutex) = mutex else { return Some(paths) };

    // 대표: 받기 창을 열고 잠깐 기다린다
    GOT.with(|g| *g.borrow_mut() = (paths, Instant::now(), true));
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hinst.into(), lpszClassName: w!("PbZipCollect"), ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("PbZipCollect"),
            &title,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        );
        loop {
            let last = GOT.with(|g| g.borrow().1);
            if last.elapsed() >= IDLE {
                break;
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        GOT.with(|g| g.borrow_mut().2 = false); // 이제 안 받는다
        if let Ok(hwnd) = hwnd {
            // 그 사이 도착한 것까지 마저 처리
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
        }
        let _ = CloseHandle(mutex);
    }
    let mut all = GOT.with(|g| std::mem::take(&mut g.borrow_mut().0));
    // 같은 경로가 두 번 오면 하나만
    let mut seen = std::collections::HashSet::new();
    all.retain(|p| seen.insert(p.to_string_lossy().to_lowercase()));
    Some(all)
}

fn send(w: HWND, paths: &[PathBuf]) -> bool {
    let mut data: Vec<u16> = Vec::new();
    for p in paths {
        data.extend(p.as_os_str().to_string_lossy().encode_utf16());
        data.push(0);
    }
    let cds = COPYDATASTRUCT { dwData: MAGIC, cbData: (data.len() * 2) as u32, lpData: data.as_ptr() as *mut _ };
    let mut result = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(
            w,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
    };
    r.0 != 0 && result == 1
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_COPYDATA {
        let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
        if cds.dwData != MAGIC {
            return LRESULT(0);
        }
        let accepted = GOT.with(|g| {
            let mut g = g.borrow_mut();
            if !g.2 {
                return false;
            }
            let words = unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2) };
            for s in words.split(|&c| c == 0).filter(|s| !s.is_empty()) {
                g.0.push(PathBuf::from(String::from_utf16_lossy(s)));
            }
            g.1 = Instant::now();
            true
        });
        return LRESULT(accepted as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

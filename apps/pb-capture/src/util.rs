use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

/// 고정 길이 UTF-16 버퍼에 문자열을 복사한다 (넘치면 자름, 항상 NUL 종료).
pub fn copy_wstr(dst: &mut [u16], s: &str) {
    let mut n = 0;
    for (i, c) in s.encode_utf16().enumerate() {
        if i + 1 >= dst.len() {
            break;
        }
        dst[i] = c;
        n = i + 1;
    }
    if n < dst.len() {
        dst[n] = 0;
    }
}

/// 알려진 폴더(사진·동영상 등) 경로. 실패하면 사용자 폴더 아래 `fallback`.
pub fn known_folder(id: &windows::core::GUID, fallback: &str) -> std::path::PathBuf {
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
    std::env::var_os("USERPROFILE")
        .map(|u| std::path::PathBuf::from(u).join(fallback))
        .unwrap_or_else(std::env::temp_dir)
}

/// 파일 이름용 현지 시각 `YYYYMMDD-HHMMSS`
pub fn local_stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// `dir/prefix-YYYYMMDD-HHMMSS.ext` (겹치면 -2, -3 …)
pub fn unique_path(dir: &std::path::Path, prefix: &str, ext: &str) -> std::path::PathBuf {
    let base = format!("{prefix}-{}", local_stamp());
    let mut path = dir.join(format!("{base}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{base}-{n}.{ext}"));
        n += 1;
    }
    path
}

/// exe에 넣은 앱 아이콘 (리소스 1번, build.rs). `small`: 트레이·제목줄 크기, 아니면 Alt+Tab·작업 표시줄 크기.
/// 크기별로 한 번만 읽어 두고 계속 쓴다. 리소스가 없으면 Windows 기본 아이콘.
pub fn app_icon(small: bool) -> windows::Win32::UI::WindowsAndMessaging::HICON {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;
    static CACHE: [AtomicIsize; 2] = [AtomicIsize::new(0), AtomicIsize::new(0)];
    let slot = &CACHE[small as usize];
    let cached = slot.load(Ordering::Relaxed);
    if cached != 0 {
        return HICON(cached as *mut _);
    }
    let (cx, cy) = if small { (SM_CXSMICON, SM_CYSMICON) } else { (SM_CXICON, SM_CYICON) };
    let icon = unsafe {
        let hinst = GetModuleHandleW(None).ok();
        let (w, h) = (GetSystemMetrics(cx), GetSystemMetrics(cy));
        // MAKEINTRESOURCE(1): 정수 리소스 id를 포인터 자리에 넣는다
        LoadImageW(hinst.map(Into::into), windows::core::PCWSTR(1 as *const u16), IMAGE_ICON, w, h, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default()
    };
    slot.store(icon.0 as isize, Ordering::Relaxed);
    icon
}

/// 창 제목줄·작업 표시줄 아이콘을 앱 아이콘으로 (eframe 창처럼 클래스를 직접 만들지 않은 창용)
pub fn set_window_icon(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{ICON_BIG, ICON_SMALL, SendMessageW, WM_SETICON};
    unsafe {
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(app_icon(true).0 as isize)));
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(app_icon(false).0 as isize)));
    }
}

pub fn message_box(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("pb-capture"), MB_OK | MB_ICONWARNING);
    }
}

pub fn message_box_info(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("pb-capture"), MB_OK | MB_ICONINFORMATION);
    }
}

pub fn rect_w(r: &RECT) -> i32 {
    r.right - r.left
}

pub fn rect_h(r: &RECT) -> i32 {
    r.bottom - r.top
}

pub fn rect_empty(r: &RECT) -> bool {
    rect_w(r) <= 0 || rect_h(r) <= 0
}

pub fn rect_contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn rect_intersect(a: &RECT, b: &RECT) -> RECT {
    RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    }
}

pub fn rect_union(a: &RECT, b: &RECT) -> RECT {
    if rect_empty(a) {
        return *b;
    }
    if rect_empty(b) {
        return *a;
    }
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

pub fn rect_offset(r: &RECT, dx: i32, dy: i32) -> RECT {
    RECT {
        left: r.left + dx,
        top: r.top + dy,
        right: r.right + dx,
        bottom: r.bottom + dy,
    }
}

pub fn rect_inflate(r: &RECT, d: i32) -> RECT {
    RECT {
        left: r.left - d,
        top: r.top - d,
        right: r.right + d,
        bottom: r.bottom + d,
    }
}

/// 두 점으로 정규화된 사각형 (끝점 포함 → right/bottom +1)
pub fn rect_from_points(x0: i32, y0: i32, x1: i32, y1: i32) -> RECT {
    RECT {
        left: x0.min(x1),
        top: y0.min(y1),
        right: x0.max(x1) + 1,
        bottom: y0.max(y1) + 1,
    }
}

/// 명령줄 출력 (창 앱이라 콘솔이 따로 없다)
/// - 출력이 파이프·파일로 돌려져 있으면 UTF-8로 쓴다
/// - 콘솔에서 실행했으면 그 콘솔에 붙어서 쓴다 (한글이 깨지지 않게 WriteConsoleW)
/// - 탐색기에서 더블클릭했으면 메시지 창으로 보여 준다
pub fn print_out(text: &str) {
    use std::io::Write;
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::Console::*;
    unsafe {
        if let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) {
            let mut mode = CONSOLE_MODE(0);
            if !h.is_invalid() && !h.0.is_null() && GetConsoleMode(h, &mut mode).is_err() {
                let mut out = std::io::stdout();
                let _ = out.write_all(text.as_bytes());
                let _ = out.flush();
                return;
            }
        }
        if AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            if let Ok(con) = CreateFileW(
                w!("CONOUT$"),
                GENERIC_WRITE.0,
                FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) {
                // 창 앱은 셸이 기다리지 않아 프롬프트 뒤에 찍히므로 한 줄 띄운다
                let wide: Vec<u16> = format!("\r\n{}", text.replace('\n', "\r\n")).encode_utf16().collect();
                let _ = WriteConsoleW(con, &wide, None, None);
                let _ = windows::Win32::Foundation::CloseHandle(con);
                let _ = FreeConsole();
                return;
            }
        }
        MessageBoxW(None, &HSTRING::from(text), w!("pb-capture"), MB_OK | windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION);
    }
}

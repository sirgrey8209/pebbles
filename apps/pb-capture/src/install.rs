//! 설치 · 업데이트 · 제거 (관리자 권한 없이 내 계정에만)
//!
//! - 위치: `%LOCALAPPDATA%\Programs\pebbles\pb-capture\pb-capture.exe`
//! - 시작 메뉴 바로가기, 설정 › 앱 목록 등록(`HKCU\...\Uninstall\pb-capture`)
//! - 설치 위치 밖의 exe를 그냥 실행하면(트레이 모드) 처음 한 번 "설치할까요?"를 묻는다.
//!   [아니요]를 고른 exe 경로는 기억해 두고 다시 묻지 않는다 (settings `install_skip`).
//! - 업데이트: 실행 중인 트레이를 닫고, 설치된 exe는 지우지 않고 `*.old`로 이름만 바꾼 뒤(실행 중이어도 됨)
//!   새 exe를 복사한다. 그래서 MCP 서버·편집기처럼 옛 exe로 떠 있는 프로세스는 그대로 돈다.
//!   남은 `*.old`는 다음 실행 때 지운다.
//! - 캡처 기록·설정(`%LOCALAPPDATA%\pebbles\capture`)은 설치와 따로 있어 업데이트해도 그대로다.

use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, LPARAM, WPARAM};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::{autostart, metrics, settings, util};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const EXE_NAME: &str = "pb-capture.exe";
const UNINSTALL_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\pb-capture");

/// `%LOCALAPPDATA%\Programs\pebbles\pb-capture` — 제거할 때 이 폴더째 지우므로 앱마다 따로 둔다
pub fn dir() -> PathBuf {
    util::known_folder(&windows::Win32::UI::Shell::FOLDERID_UserProgramFiles, "AppData\\Local\\Programs")
        .join("pebbles")
        .join("pb-capture")
}

pub fn exe() -> PathBuf {
    dir().join(EXE_NAME)
}

/// 캡처 기록·설정·로그 폴더
fn data_dir() -> PathBuf {
    metrics::log_path().parent().map(Path::to_path_buf).unwrap_or_default()
}

fn shortcut() -> PathBuf {
    util::known_folder(&windows::Win32::UI::Shell::FOLDERID_Programs, "AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs")
        .join("pb-capture.lnk")
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    norm(a).eq_ignore_ascii_case(&norm(b))
}

fn current_exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// 지금 설치 위치의 exe로 실행 중인지
pub fn is_installed_exe() -> bool {
    current_exe().is_some_and(|me| same_path(&me, &exe()))
}

/// 설치돼 있으면 그 버전 (앱 목록 등록이 없으면 "?")
pub fn installed_version() -> Option<String> {
    if !exe().exists() {
        return None;
    }
    Some(reg_get(UNINSTALL_KEY, w!("DisplayVersion")).unwrap_or_else(|| "?".into()))
}

// ---------- 처음 실행 때 묻기 ----------

/// 트레이 모드로 시작할 때 부른다. `true`면 설치된 앱을 새로 띄웠으니 이 프로세스는 끝내야 한다.
pub fn offer() -> bool {
    if is_installed_exe() {
        cleanup_old();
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
            "pb-capture를 이 PC에 설치할까요?\n\n\
             설치 위치: {}\n\
             · 시작 메뉴에 등록돼요\n\
             · 설정 › 앱에서 제거할 수 있어요\n\
             · 관리자 권한은 필요 없어요\n\n\
             [아니요] 설치하지 않고 지금 위치에서 실행\n\
             [취소] 실행하지 않고 닫기",
            dir.display()
        ),
        Some(v) if v == VERSION => format!(
            "같은 버전({v})이 이미 설치돼 있어요. 이 exe로 다시 설치할까요?\n\n\
             설치 위치: {}\n\n\
             [아니요] 설치하지 않고 지금 위치에서 실행\n\
             [취소] 실행하지 않고 닫기",
            dir.display()
        ),
        Some(v) => format!(
            "설치된 pb-capture {v}을(를) 이 버전({VERSION})으로 바꿀까요?\n\n\
             설치 위치: {}\n\
             캡처 기록과 설정은 그대로 남아요.\n\n\
             [아니요] 바꾸지 않고 지금 위치에서 실행\n\
             [취소] 실행하지 않고 닫기",
            dir.display()
        ),
    };
    let answer = unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("pb-capture 설치"), MB_YESNOCANCEL | MB_ICONQUESTION | MB_SETFOREGROUND)
    };
    match answer {
        IDYES => match install() {
            Ok(()) => {
                launch_installed();
                true
            }
            Err(e) => {
                util::message_box(&format!("설치하지 못했어요.\n{e}\n\n지금 위치에서 실행할게요."));
                false
            }
        },
        IDNO => {
            settings::set("install_skip", &me_str);
            metrics::log(&format!("install: 건너뜀 ({me_str})"));
            false
        }
        _ => true,
    }
}

/// 설치된 exe를 트레이 모드로 띄운다 (`--installed`: 설치 완료 알림)
pub fn launch_installed() {
    if let Err(e) = Command::new(exe()).arg("--installed").current_dir(dir()).spawn() {
        util::message_box(&format!("설치는 됐지만 실행하지 못했어요.\n{e}"));
    }
}

// ---------- 설치 ----------

pub fn install() -> Result<(), String> {
    let src = current_exe().ok_or("지금 exe 경로를 알 수 없어요")?;
    let dir = dir();
    let dst = exe();
    std::fs::create_dir_all(&dir).map_err(|e| format!("폴더를 만들지 못했어요: {}\n{e}", dir.display()))?;

    // 떠 있는 트레이는 어느 폴더 것이든 닫는다 (새 트레이와 단축키·아이콘이 겹치므로)
    close_trays(None);

    if !same_path(&src, &dst) {
        // 실행 중인 exe도 이름은 바꿀 수 있다 → 옛 exe로 돌던 편집기·MCP 서버는 그대로 둔다
        let mut old = None;
        if dst.exists() {
            let o = dir.join(format!("pb-capture.{}.{}.old", util::local_stamp(), std::process::id()));
            std::fs::rename(&dst, &o).map_err(|e| format!("설치된 exe를 바꾸지 못했어요.\n{e}"))?;
            old = Some(o);
        }
        let tmp = dir.join("pb-capture.exe.tmp");
        let copied = std::fs::copy(&src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst));
        if let Err(e) = copied {
            let _ = std::fs::remove_file(&tmp);
            if let Some(o) = old {
                let _ = std::fs::rename(o, &dst);
            }
            return Err(format!("exe를 복사하지 못했어요.\n{e}"));
        }
    }

    if let Err(e) = create_shortcut(&dst, &dir) {
        metrics::log(&format!("install: 바로가기 실패 {e}"));
    }
    register_uninstall(&dst, &dir)?;
    // 자동 실행이 켜져 있었으면(옛 폴더 exe 포함) 설치 위치로 옮긴다. 꺼져 있으면 그대로 둔다.
    if autostart::registered().is_some() {
        let _ = autostart::set_exe(&dst.display().to_string());
    }
    cleanup_old();
    metrics::log(&format!("install: {VERSION} → {}", dst.display()));
    Ok(())
}

/// 설치 폴더의 `*.old` (업데이트 때 이름만 바꿔 둔 옛 exe). 아직 실행 중이면 지워지지 않으니 다음에 다시 시도.
fn cleanup_old() {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("old")) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

fn create_shortcut(target: &Path, workdir: &Path) -> windows::core::Result<()> {
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()))?;
        link.SetDescription(w!("화면 캡처 · 녹화 · 편집"))?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(shortcut().as_os_str()), true)
    }
}

fn register_uninstall(exe: &Path, dir: &Path) -> Result<(), String> {
    let exe_s = exe.display().to_string();
    let size_kb = std::fs::metadata(exe).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    let strings = [
        (w!("DisplayName"), "pb-capture".to_string()),
        (w!("DisplayVersion"), VERSION.to_string()),
        (w!("DisplayIcon"), format!("{exe_s},0")),
        (w!("InstallLocation"), dir.display().to_string()),
        (w!("InstallDate"), util::local_stamp()[..8].to_string()),
        (w!("UninstallString"), format!("\"{exe_s}\" --uninstall")),
        (w!("QuietUninstallString"), format!("\"{exe_s}\" --uninstall --yes")),
    ];
    for (name, value) in strings {
        let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
        let r = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, UNINSTALL_KEY, name, REG_SZ.0, Some(data.as_ptr() as *const _), (data.len() * 2) as u32)
        };
        if r.is_err() {
            return Err(format!("앱 목록에 등록하지 못했어요.\n{}", windows::core::Error::from_hresult(r.to_hresult()).message()));
        }
    }
    for (name, value) in [(w!("NoModify"), 1u32), (w!("NoRepair"), 1), (w!("EstimatedSize"), size_kb)] {
        let _ = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, UNINSTALL_KEY, name, REG_DWORD.0, Some(&value as *const u32 as *const _), 4)
        };
    }
    Ok(())
}

fn reg_get(key: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
    };
    if r.is_err() {
        return None;
    }
    let n = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

// ---------- 실행 중인 프로세스 ----------

fn image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// 프로세스가 끝나기를 기다리고, 안 끝나면 강제로 끝낸다
fn wait_or_kill(pid: u32, ms: u32) {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) else { return };
        if WaitForSingleObject(h, ms) != windows::Win32::Foundation::WAIT_OBJECT_0 {
            metrics::log(&format!("install: pid {pid} 강제 종료"));
            let _ = TerminateProcess(h, 1);
            let _ = WaitForSingleObject(h, 2000);
        }
        let _ = CloseHandle(h);
    }
}

/// 떠 있는 트레이를 [종료]처럼 닫는다. `only`가 있으면 그 exe로 실행된 트레이만.
fn close_trays(only: Option<&Path>) {
    let me = std::process::id();
    for _ in 0..4 {
        let Ok(host) = (unsafe { FindWindowW(w!("PbCaptureHost"), PCWSTR::null()) }) else { return };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(host, Some(&mut pid)) };
        if pid == 0 || pid == me {
            return;
        }
        if let Some(only) = only
            && !image_path(pid).is_some_and(|p| same_path(&p, only))
        {
            return;
        }
        metrics::log(&format!("install: 트레이(pid {pid}) 닫기"));
        unsafe {
            let _ = PostMessageW(Some(host), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        wait_or_kill(pid, 5000);
    }
}

/// 설치 위치의 exe로 떠 있는 다른 프로세스(편집기·MCP 서버·녹화 도우미) 모두 끝내기
fn kill_installed(exe: &Path) {
    use windows::Win32::System::ProcessStatus::EnumProcesses;
    let mut pids = vec![0u32; 4096];
    let mut bytes = 0u32;
    if unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut bytes) }.is_err() {
        return;
    }
    let me = std::process::id();
    for &pid in &pids[..bytes as usize / 4] {
        if pid != me && pid != 0 && image_path(pid).is_some_and(|p| same_path(&p, exe)) {
            wait_or_kill(pid, 0);
        }
    }
}

// ---------- 제거 ----------

/// `--uninstall` (설정 › 앱 › 제거). `yes`: 묻지 않고 프로그램만 지운다 (기록·설정은 남김).
pub fn uninstall(yes: bool) {
    let dir = dir();
    let exe = exe();
    let mut remove_data = false;
    if !yes {
        let text = format!(
            "pb-capture를 제거할까요?\n\n\
             · 실행 중인 pb-capture(트레이·편집기)를 닫아요\n\
             · 프로그램, 시작 메뉴 바로가기, 자동 실행 등록을 지워요\n\n\
             위치: {}",
            dir.display()
        );
        let r = unsafe { MessageBoxW(None, &HSTRING::from(text), w!("pb-capture 제거"), MB_OKCANCEL | MB_ICONQUESTION | MB_SETFOREGROUND) };
        if r != IDOK {
            return;
        }
        let text = format!(
            "캡처 기록과 설정도 지울까요?\n\n{}\n\n[아니요] 남겨 두기 (다시 설치하면 이어서 써요)",
            data_dir().display()
        );
        let r = unsafe { MessageBoxW(None, &HSTRING::from(text), w!("pb-capture 제거"), MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) };
        remove_data = r == IDYES;
    }
    metrics::log(&format!("uninstall: 시작 (기록 삭제 {remove_data})"));

    close_trays(Some(&exe));
    kill_installed(&exe);
    let _ = std::fs::remove_file(shortcut());
    let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, UNINSTALL_KEY) };
    if autostart::registered().is_some_and(|r| same_path(Path::new(&r), &exe)) {
        let _ = autostart::set(false);
    }
    if !yes {
        util::message_box_info("pb-capture를 제거했어요.");
    }
    // 실행 중인 exe는 자기 자신을 지울 수 없으므로, 이 프로세스가 끝난 뒤 cmd가 폴더를 지운다
    let mut script = format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
    if remove_data {
        script += &format!(" & rmdir /s /q \"{}\"", data_dir().display());
    } else {
        metrics::log("uninstall: 끝");
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = Command::new("cmd.exe")
        .raw_arg(format!("/D /S /C \"{script}\""))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// 설치 완료 알림 문구 (새로 띄운 트레이가 풍선으로 보여 줌)
pub fn installed_notice() -> (String, String) {
    (
        format!("pb-capture {VERSION}을(를) 설치했어요"),
        "시작 메뉴에서 찾을 수 있어요. 트레이 아이콘을 누르면 편집기가 열려요.".into(),
    )
}

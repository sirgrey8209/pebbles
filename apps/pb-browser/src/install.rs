//! 설치 · 브라우저 등록 · 제거 (관리자 권한 없이 내 계정에만)
//!
//! - 위치: `%LOCALAPPDATA%\Programs\pebbles\pb-browser\pb-browser.exe`
//! - 시작 메뉴 바로가기, 설정 › 앱 목록 등록(`HKCU\...\Uninstall\pb-browser`)
//! - 브라우저 등록(HKCU): http·https·.htm·.html·.xhtml을 열 수 있는 앱으로 Windows에 알린다.
//!   그래야 설정 › 기본 앱 목록에 나온다. 실제 기본 브라우저 지정은 Windows 설정에서 사용자가 한다.
//! - 설치 위치 밖의 exe를 그냥 실행하면(릴리스 빌드) 처음 한 번 "설치할까요?"를 묻는다.
//!   [아니요]를 고른 exe 경로는 기억해 두고 다시 묻지 않는다 (data_dir/install-skip).
//! - 업데이트: 설치된 exe는 지우지 않고 `*.old`로 이름만 바꾼 뒤(실행 중이어도 됨) 새 exe를 복사한다.
//!   떠 있던 창은 옛 exe로 계속 돌고, 다음 실행부터 새 exe가 뜬다. 남은 `*.old`는 다음 실행 때 지운다.
//! - 즐겨찾기·로그인 정보(`%LOCALAPPDATA%\pebbles\browser`)는 설치와 따로 있어 업데이트해도 그대로다.

use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::APP_NAME;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const EXE_NAME: &str = "pb-browser.exe";
const UNINSTALL_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\pb-browser");
// 브라우저 등록
const PROGID: &str = "PbBrowserHTML";
const CLIENT_KEY: &str = "Software\\Clients\\StartMenuInternet\\pb-browser";
const REGISTERED_APPS: PCWSTR = w!("Software\\RegisteredApplications");
const REG_NAME: &str = "pb-browser"; // RegisteredApplications 값 이름 (설정 페이지 바로 열기에도 쓴다)
const URL_SCHEMES: [&str; 2] = ["http", "https"];
const FILE_EXTS: [&str; 4] = [".htm", ".html", ".shtml", ".xhtml"];

fn env_dir(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join(fallback)
    })
}

/// `%LOCALAPPDATA%\Programs\pebbles\pb-browser` — 제거할 때 이 폴더째 지우므로 앱마다 따로 둔다
pub fn dir() -> PathBuf {
    env_dir("LOCALAPPDATA", "AppData\\Local").join("Programs").join("pebbles").join("pb-browser")
}

pub fn exe() -> PathBuf {
    dir().join(EXE_NAME)
}

fn shortcut() -> PathBuf {
    env_dir("APPDATA", "AppData\\Roaming").join("Microsoft\\Windows\\Start Menu\\Programs").join("pb-browser.lnk")
}

fn skip_file() -> PathBuf {
    crate::data_dir().join("install-skip")
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    norm(a).eq_ignore_ascii_case(&norm(b))
}

fn current_exe() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

pub fn is_installed_exe() -> bool {
    current_exe().is_some_and(|me| same_path(&me, &exe()))
}

fn installed_version() -> Option<String> {
    exe().exists().then(|| reg_get(UNINSTALL_KEY, w!("DisplayVersion")).unwrap_or_else(|| "?".into()))
}

fn message(text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(APP_NAME), flags | MB_SETFOREGROUND) }
}

// ---------- 처음 실행 때 묻기 ----------

/// 시작할 때 부른다. `true`면 설치된 exe를 새로 띄웠거나 취소했으니 이 프로세스는 끝내야 한다.
/// args: 넘겨받은 명령줄 인자(주소). 설치된 exe에 그대로 넘긴다.
pub fn offer(args: &[String]) -> bool {
    if is_installed_exe() {
        cleanup_old();
        return false;
    }
    if cfg!(debug_assertions) {
        return false; // 개발 중인 디버그 빌드는 묻지 않는다
    }
    let Some(me) = current_exe() else { return false };
    if std::fs::read_to_string(skip_file()).is_ok_and(|p| same_path(Path::new(p.trim()), &me)) {
        return false;
    }
    let dir = dir();
    let text = match installed_version() {
        None => format!(
            "pb-browser를 이 PC에 설치할까요?\n\n\
             설치 위치: {}\n\
             · 시작 메뉴에 등록돼요\n\
             · 기본 브라우저로 고를 수 있게 Windows에 등록돼요\n\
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
            "설치된 pb-browser {v}을(를) 이 버전({VERSION})으로 바꿀까요?\n\n\
             설치 위치: {}\n\
             즐겨찾기와 로그인 정보는 그대로 남아요.\n\
             이미 떠 있는 창은 닫으면 다음부터 새 버전으로 떠요.\n\n\
             [아니요] 바꾸지 않고 지금 위치에서 실행\n\
             [취소] 실행하지 않고 닫기",
            dir.display()
        ),
    };
    match message(&text, MB_YESNOCANCEL | MB_ICONQUESTION) {
        IDYES => match install() {
            Ok(()) => {
                let mut cmd = Command::new(exe());
                cmd.arg("--installed").args(args).current_dir(dir);
                if let Err(e) = cmd.spawn() {
                    message(&format!("설치는 됐지만 실행하지 못했어요.\n{e}"), MB_ICONWARNING);
                }
                true
            }
            Err(e) => {
                message(&format!("설치하지 못했어요.\n{e}\n\n지금 위치에서 실행할게요."), MB_ICONWARNING);
                false
            }
        },
        IDNO => {
            let _ = std::fs::create_dir_all(crate::data_dir());
            let _ = std::fs::write(skip_file(), me.display().to_string());
            false
        }
        _ => true,
    }
}

/// 설치 직후 처음 뜬 설치본이 부른다: 기본 브라우저 설정을 열지 묻는다.
pub fn after_install() {
    let text = format!(
        "pb-browser {VERSION}을(를) 설치했어요. 시작 메뉴에서 찾을 수 있어요.\n\n\
         기본 브라우저로 쓰시려면 Windows 설정에서 골라야 해요. 지금 설정을 열까요?"
    );
    if message(&text, MB_YESNO | MB_ICONINFORMATION) == IDYES {
        open_default_settings();
    }
}

/// Windows 설정 › 기본 앱의 pb-browser 페이지를 연다 (등록이 없으면 기본 앱 첫 화면).
pub fn open_default_settings() {
    let uri = format!("ms-settings:defaultapps?registeredAppUser={REG_NAME}");
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(uri), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

// ---------- 설치 ----------

pub fn install() -> Result<(), String> {
    let src = current_exe().ok_or("지금 exe 경로를 알 수 없어요")?;
    let dir = dir();
    let dst = exe();
    std::fs::create_dir_all(&dir).map_err(|e| format!("폴더를 만들지 못했어요: {}\n{e}", dir.display()))?;
    if !same_path(&src, &dst) {
        // 실행 중인 exe도 이름은 바꿀 수 있다 → 떠 있는 창은 옛 exe로 그대로 돈다
        let mut old = None;
        if dst.exists() {
            let o = dir.join(format!("pb-browser.{}.old", std::process::id()));
            std::fs::rename(&dst, &o).map_err(|e| format!("설치된 exe를 바꾸지 못했어요.\n{e}"))?;
            old = Some(o);
        }
        let tmp = dir.join("pb-browser.exe.tmp");
        let copied = std::fs::copy(&src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst));
        if let Err(e) = copied {
            let _ = std::fs::remove_file(&tmp);
            if let Some(o) = old {
                let _ = std::fs::rename(o, &dst);
            }
            return Err(format!("exe를 복사하지 못했어요.\n{e}"));
        }
    }
    let _ = create_shortcut(&dst, &dir);
    register_uninstall(&dst, &dir)?;
    register_browser(&dst)?;
    cleanup_old();
    Ok(())
}

/// 설치 폴더의 `*.old`. 아직 실행 중이면 지워지지 않으니 다음에 다시 시도.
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
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()))?;
        link.SetDescription(w!("가벼운 웹 브라우저"))?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(shortcut().as_os_str()), true)
    }
}

// ---------- 레지스트리 ----------

fn reg_set(key: &str, name: Option<&str>, value: &str) -> Result<(), String> {
    let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let name = name.map(HSTRING::from);
    let r = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
            REG_SZ.0,
            Some(data.as_ptr() as *const _),
            (data.len() * 2) as u32,
        )
    };
    if r.is_err() {
        return Err(format!("레지스트리에 쓰지 못했어요 ({key}).\n{}", windows::core::Error::from_hresult(r.to_hresult()).message()));
    }
    Ok(())
}

fn reg_set_dword(key: &str, name: &str, value: u32) {
    let _ = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_DWORD.0, Some(&value as *const u32 as *const _), 4)
    };
}

fn reg_get(key: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) };
    if r.is_err() {
        return None;
    }
    let n = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn register_uninstall(exe: &Path, dir: &Path) -> Result<(), String> {
    let exe_s = exe.display().to_string();
    let key = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\pb-browser";
    let size_kb = std::fs::metadata(exe).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    for (name, value) in [
        ("DisplayName", "pb-browser".to_string()),
        ("DisplayVersion", VERSION.to_string()),
        ("DisplayIcon", format!("{exe_s},0")),
        ("InstallLocation", dir.display().to_string()),
        ("UninstallString", format!("\"{exe_s}\" --uninstall")),
        ("QuietUninstallString", format!("\"{exe_s}\" --uninstall --yes")),
    ] {
        reg_set(key, Some(name), &value)?;
    }
    for (name, value) in [("NoModify", 1u32), ("NoRepair", 1), ("EstimatedSize", size_kb)] {
        reg_set_dword(key, name, value);
    }
    Ok(())
}

/// Windows에 "웹 브라우저"로 알린다 (설정 › 기본 앱에 나오게).
fn register_browser(exe: &Path) -> Result<(), String> {
    let exe_s = exe.display().to_string();
    let icon = format!("{exe_s},0");
    let open = format!("\"{exe_s}\" \"%1\"");

    // 주소·파일을 여는 방법 (ProgID)
    let progid = format!("Software\\Classes\\{PROGID}");
    reg_set(&progid, None, "pb-browser HTML 문서")?;
    reg_set(&progid, Some("FriendlyTypeName"), "pb-browser HTML 문서")?;
    reg_set(&progid, Some("URL Protocol"), "")?;
    reg_set(&format!("{progid}\\DefaultIcon"), None, &icon)?;
    reg_set(&format!("{progid}\\shell\\open\\command"), None, &open)?;
    // .html 등을 열 수 있는 앱 목록에도 나오게
    for ext in FILE_EXTS {
        reg_set(&format!("Software\\Classes\\{ext}\\OpenWithProgids"), Some(PROGID), "")?;
    }

    // 브라우저 등록 + 할 수 있는 일(Capabilities)
    reg_set(CLIENT_KEY, None, "pb-browser")?;
    reg_set(&format!("{CLIENT_KEY}\\DefaultIcon"), None, &icon)?;
    reg_set(&format!("{CLIENT_KEY}\\shell\\open\\command"), None, &format!("\"{exe_s}\""))?;
    let caps = format!("{CLIENT_KEY}\\Capabilities");
    reg_set(&caps, Some("ApplicationName"), "pb-browser")?;
    reg_set(&caps, Some("ApplicationDescription"), "pebbles의 가벼운 웹 브라우저")?;
    reg_set(&caps, Some("ApplicationIcon"), &icon)?;
    reg_set(&format!("{caps}\\StartMenu"), Some("StartMenuInternet"), "pb-browser")?;
    for scheme in URL_SCHEMES {
        reg_set(&format!("{caps}\\URLAssociations"), Some(scheme), PROGID)?;
    }
    for ext in FILE_EXTS {
        reg_set(&format!("{caps}\\FileAssociations"), Some(ext), PROGID)?;
    }
    reg_set("Software\\RegisteredApplications", Some(REG_NAME), &caps)?;
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
    Ok(())
}

fn unregister_browser() {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(format!("Software\\Classes\\{PROGID}")));
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(CLIENT_KEY));
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, REGISTERED_APPS, &HSTRING::from(REG_NAME));
        for ext in FILE_EXTS {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(format!("Software\\Classes\\{ext}\\OpenWithProgids")), &HSTRING::from(PROGID));
        }
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

// ---------- 실행 중인 설치본 ----------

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

/// 설치 위치의 exe로 떠 있는 다른 pb-browser를 모두 끝낸다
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
            unsafe {
                if let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                    let _ = TerminateProcess(h, 1);
                    let _ = WaitForSingleObject(h, 3000);
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

// ---------- 제거 ----------

/// `--uninstall` (설정 › 앱 › 제거). `yes`: 묻지 않고 프로그램만 지운다 (즐겨찾기·로그인 정보는 남김).
pub fn uninstall(yes: bool) {
    let dir = dir();
    let exe = exe();
    let data = crate::data_dir();
    let mut remove_data = false;
    if !yes {
        let text = format!(
            "pb-browser를 제거할까요?\n\n\
             · 떠 있는 pb-browser 창을 모두 닫아요\n\
             · 프로그램, 시작 메뉴 바로가기, 브라우저 등록을 지워요\n\n\
             위치: {}",
            dir.display()
        );
        if message(&text, MB_OKCANCEL | MB_ICONQUESTION) != IDOK {
            return;
        }
        let text = format!(
            "즐겨찾기와 로그인 정보(쿠키·방문 기록)도 지울까요?\n\n{}\n\n[아니요] 남겨 두기 (다시 설치하면 이어서 써요)",
            data.display()
        );
        remove_data = message(&text, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES;
    }
    kill_installed(&exe);
    let _ = std::fs::remove_file(shortcut());
    unregister_browser();
    let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, UNINSTALL_KEY) };
    if !yes {
        message("pb-browser를 제거했어요.", MB_ICONINFORMATION);
    }
    // 실행 중인 exe는 자기 자신을 지울 수 없으므로, 이 프로세스가 끝난 뒤 cmd가 폴더를 지운다
    let mut script = format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
    if remove_data {
        script += &format!(" & rmdir /s /q \"{}\"", data.display());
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

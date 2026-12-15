//! 설치 · 확장자 연결 등록/해제 · 제거 (관리자 권한 없이 내 계정에만)
//!
//! - `--register`: exe와 libmpv-2.dll을 `%LOCALAPPDATA%\Programs\pebbles\pb-player\`에 복사하고,
//!   등록은 그 복사본을 가리킨다. 그래서 빌드 폴더를 지우거나 옮겨도 연결이 깨지지 않는다.
//! - 등록하는 곳 (HKCU\Software\…)
//!   - `Classes\pebbles.pb-player.video` — 파일 형식(ProgID): 아이콘·여는 명령
//!   - `Classes\.<확장자>\OpenWithProgids` — "연결 프로그램" 목록에 pb-player가 나오게
//!   - `Classes\Applications\pb-player.exe` — 앱 이름·지원 확장자
//!   - `pebbles\pb-player\Capabilities` + `RegisteredApplications` — 설정 › 기본 앱 목록
//!   - `Microsoft\Windows\CurrentVersion\Uninstall\pb-player` — 설정 › 앱 목록(제거)
//! - Windows 10부터는 프로그램이 스스로 기본 앱이 될 수 없다. 등록 뒤 선생님이
//!   연결 프로그램 › pb-player › "항상"을 한 번 골라야 한다.

use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::mpv::DLL;

/// 연결할 영상 확장자 (소리 파일은 넣지 않는다)
pub const EXTENSIONS: &[&str] =
    &["mp4", "mkv", "webm", "mov", "avi", "wmv", "flv", "m4v", "ts", "m2ts", "mpg", "mpeg", "3gp", "ogv"];

const PROG_ID: &str = "pebbles.pb-player.video";
const PROG_KEY: &str = r"Software\Classes\pebbles.pb-player.video";
const APP_KEY: &str = r"Software\Classes\Applications\pb-player.exe";
const CAPS_ROOT: &str = r"Software\pebbles\pb-player";
const CAPS_KEY: &str = r"Software\pebbles\pb-player\Capabilities";
const REGISTERED_APPS: &str = r"Software\RegisteredApplications";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\pb-player";
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn install_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Programs")
        .join("pebbles")
        .join("pb-player")
}

fn installed_exe() -> PathBuf {
    install_dir().join("pb-player.exe")
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    norm(a).eq_ignore_ascii_case(&norm(b))
}

// ── 레지스트리 ─────────────────────────────────────

fn reg_set(key: &str, name: Option<&str>, value: &str) -> Result<(), String> {
    let data: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let name_h = name.map(HSTRING::from);
    let r = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            name_h.as_ref().map(|h| PCWSTR(h.as_ptr())).unwrap_or(PCWSTR::null()),
            REG_SZ.0,
            Some(data.as_ptr() as *const _),
            (data.len() * 2) as u32,
        )
    };
    if r.is_err() {
        return Err(format!("레지스트리에 쓰지 못했어요 ({key})"));
    }
    Ok(())
}

/// 값 없이 이름만 있는 항목 (OpenWithProgids는 이 형식을 쓴다)
fn reg_set_empty(key: &str, name: &str) -> Result<(), String> {
    let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_NONE.0, None, 0) };
    if r.is_err() {
        return Err(format!("레지스트리에 쓰지 못했어요 ({key})"));
    }
    Ok(())
}

fn reg_set_dword(key: &str, name: PCWSTR, value: u32) {
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), name, REG_DWORD.0, Some(&value as *const u32 as *const _), 4);
    }
}

fn reg_delete_tree(key: &str) {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key));
    }
}

fn reg_delete_value(key: &str, name: &str) {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name));
    }
}

fn notify() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

// ── 설치 (파일 복사) ───────────────────────────────

/// 지금 exe와 DLL을 설치 폴더로 복사한다. 설치된 pb-player가 실행 중이어도 되도록,
/// 기존 파일은 이름만 바꿔 두고(실행 중인 파일도 이름은 바꿀 수 있다) 새 파일을 놓는다.
fn install() -> Result<PathBuf, String> {
    let src_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let src_dir = src_exe.parent().ok_or("exe 폴더를 알 수 없어요")?.to_path_buf();
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("폴더를 만들지 못했어요: {}\n{e}", dir.display()))?;
    cleanup_old(&dir);
    if same_path(&src_dir, &dir) {
        return Ok(installed_exe()); // 설치본에서 다시 등록만 하는 경우
    }
    let src_dll = src_dir.join(DLL);
    if !src_dll.exists() {
        return Err(format!("{DLL}이 exe 옆에 없어요: {}", src_dll.display()));
    }
    copy_replace(&src_exe, &dir.join("pb-player.exe"))?;
    // DLL은 123MB라 같은 파일이면 건너뛴다
    let dst_dll = dir.join(DLL);
    let same = match (std::fs::metadata(&src_dll), std::fs::metadata(&dst_dll)) {
        (Ok(a), Ok(b)) => a.len() == b.len() && a.modified().ok() == b.modified().ok(),
        _ => false,
    };
    if !same {
        copy_replace(&src_dll, &dst_dll)?;
    }
    cleanup_old(&dir);
    Ok(installed_exe())
}

fn copy_replace(src: &Path, dst: &Path) -> Result<(), String> {
    let name = dst.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let dir = dst.parent().unwrap_or(Path::new("."));
    let mut old = None;
    if dst.exists() {
        let o = dir.join(format!("{name}.{}.old", std::process::id()));
        std::fs::rename(dst, &o).map_err(|e| format!("설치된 {name}을 바꾸지 못했어요.\n{e}"))?;
        old = Some(o);
    }
    let tmp = dir.join(format!("{name}.tmp"));
    if let Err(e) = std::fs::copy(src, &tmp).and_then(|_| std::fs::rename(&tmp, dst)) {
        let _ = std::fs::remove_file(&tmp);
        if let Some(o) = old {
            let _ = std::fs::rename(o, dst);
        }
        return Err(format!("{name}을 복사하지 못했어요.\n{e}"));
    }
    Ok(())
}

/// 바꿔치기하고 남은 옛 파일들. 아직 실행 중이면 지워지지 않으니 다음 기회에.
fn cleanup_old(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("old")) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

// ── 등록 / 해제 ────────────────────────────────────

pub fn register() -> Result<PathBuf, String> {
    let exe = install()?;
    let exe_s = exe.display().to_string();
    let open = format!("\"{exe_s}\" \"%1\"");
    let icon = format!("\"{exe_s}\",0");

    // 파일 형식
    reg_set(PROG_KEY, None, "동영상 (pb-player)")?;
    reg_set(&format!(r"{PROG_KEY}\DefaultIcon"), None, &icon)?;
    reg_set(&format!(r"{PROG_KEY}\shell\open\command"), None, &open)?;
    // 앱 정보
    reg_set(APP_KEY, Some("FriendlyAppName"), "pb-player")?;
    reg_set(&format!(r"{APP_KEY}\DefaultIcon"), None, &icon)?;
    reg_set(&format!(r"{APP_KEY}\shell\open\command"), None, &open)?;
    // 기본 앱 목록
    reg_set(CAPS_KEY, Some("ApplicationName"), "pb-player")?;
    reg_set(CAPS_KEY, Some("ApplicationDescription"), "pebbles 동영상 플레이어")?;
    reg_set(CAPS_KEY, Some("ApplicationIcon"), &icon)?;
    reg_set(REGISTERED_APPS, Some("pb-player"), CAPS_KEY)?;
    for ext in EXTENSIONS {
        reg_set_empty(&format!(r"Software\Classes\.{ext}\OpenWithProgids"), PROG_ID)?;
        reg_set(&format!(r"{APP_KEY}\SupportedTypes"), Some(&format!(".{ext}")), "")?;
        reg_set(&format!(r"{CAPS_KEY}\FileAssociations"), Some(&format!(".{ext}")), PROG_ID)?;
    }
    register_uninstall(&exe)?;
    notify();
    Ok(exe)
}

fn register_uninstall(exe: &Path) -> Result<(), String> {
    let exe_s = exe.display().to_string();
    for (name, value) in [
        ("DisplayName", "pb-player".to_string()),
        ("DisplayVersion", VERSION.to_string()),
        ("DisplayIcon", format!("\"{exe_s}\",0")),
        ("Publisher", "pebbles".to_string()),
        ("InstallLocation", install_dir().display().to_string()),
        ("UninstallString", format!("\"{exe_s}\" --uninstall")),
        ("QuietUninstallString", format!("\"{exe_s}\" --uninstall --yes")),
    ] {
        reg_set(UNINSTALL_KEY, Some(name), &value)?;
    }
    let size_kb = [exe.to_path_buf(), install_dir().join(DLL)]
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| (m.len() / 1024) as u32)
        .sum();
    reg_set_dword(UNINSTALL_KEY, w!("NoModify"), 1);
    reg_set_dword(UNINSTALL_KEY, w!("NoRepair"), 1);
    reg_set_dword(UNINSTALL_KEY, w!("EstimatedSize"), size_kb);
    Ok(())
}

/// 등록을 지우고 설치 폴더를 지운다. (기본 앱으로 골라 둔 확장자는 Windows가 알아서 다른 앱으로 돌린다)
pub fn unregister() {
    reg_delete_tree(PROG_KEY);
    reg_delete_tree(APP_KEY);
    reg_delete_tree(CAPS_ROOT);
    reg_delete_value(REGISTERED_APPS, "pb-player");
    for ext in EXTENSIONS {
        reg_delete_value(&format!(r"Software\Classes\.{ext}\OpenWithProgids"), PROG_ID);
    }
    reg_delete_tree(UNINSTALL_KEY);
    notify();
    let me = std::env::current_exe().ok();
    if me.as_deref().is_some_and(|m| same_path(m, &installed_exe())) {
        remove_dir_later(&install_dir());
    } else {
        let _ = std::fs::remove_dir_all(install_dir());
    }
}

/// 실행 중인 exe는 자기 자신을 지울 수 없으니, 이 프로세스가 끝난 뒤 cmd가 지운다
fn remove_dir_later(dir: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // libmpv를 불러오지 않은 프로세스라 금방 끝나지만, 넉넉히 3초 기다린다
    let script = format!("ping -n 4 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
    let _ = std::process::Command::new("cmd.exe")
        .raw_arg(format!("/D /S /C \"{script}\""))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn info(text: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("pb-player"), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND);
    }
}

/// `--register`: 설치하고 등록한 뒤 다음 할 일을 알려 준다
pub fn run_register() -> Result<(), String> {
    let exe = register()?;
    info(&format!(
        "pb-player를 설치하고 영상 확장자에 등록했어요.\n\n\
         위치: {}\n\n\
         기본 플레이어로 쓰려면 영상 파일 하나를 우클릭 › 연결 프로그램 › 다른 앱 선택 › pb-player를 고르고 \
         \"항상\"을 눌러 주세요. (Windows는 프로그램이 스스로 기본 앱이 되는 걸 막아 둬서, 한 번은 직접 골라야 해요)",
        exe.parent().unwrap_or(&exe).display()
    ));
    Ok(())
}

/// `--uninstall` (설정 › 앱 › 제거)
pub fn uninstall(yes: bool) {
    if !yes {
        let text = format!(
            "pb-player를 제거할까요?\n\n· 영상 확장자 연결을 지워요\n· 프로그램과 설정을 지워요\n\n위치: {}",
            install_dir().display()
        );
        let r = unsafe { MessageBoxW(None, &HSTRING::from(text), w!("pb-player 제거"), MB_OKCANCEL | MB_ICONQUESTION | MB_SETFOREGROUND) };
        if r != IDOK {
            return;
        }
    }
    unregister();
    let _ = std::fs::remove_dir_all(crate::settings::data_dir());
    if !yes {
        info("pb-player를 제거했어요.");
    }
}

//! 설치 · 탐색기 우클릭 메뉴 등록/해제 · 제거 (관리자 권한 없이 내 계정에만)
//!
//! - [등록]을 누르면 exe를 `%LOCALAPPDATA%\Programs\pebbles\pb-zip\`에 복사하고, 메뉴는 그 exe를 가리킨다.
//!   그래서 내려받은 exe를 옮기거나 지워도 메뉴가 깨지지 않는다.
//! - 메뉴(HKCU\Software\Classes):
//!   - `SystemFileAssociations\.<확장자>\shell\pb-zip.extract` → `pb-zip.exe x "%1"`
//!   - `*\shell\pb-zip.compress`, `Directory\shell\pb-zip.compress` → `pb-zip.exe a "%1"`
//!   - 여러 개를 골랐을 때도 보이도록 MultiSelectModel=Player. 탐색기는 파일마다 exe를 따로 띄우므로
//!     하나로 모으는 일은 collect.rs가 한다.
//! - 설정 › 앱 목록에도 올려서 거기서 제거할 수 있게 한다.
//! - Windows 11 첫 메뉴: 셸 확장 DLL(pb_zip_shell.dll, shellext.rs)을 exe 옆에 두고,
//!   설치 폴더를 외부 위치로 쓰는 "sparse 패키지"를 등록한다(`pkg\AppxManifest.xml`).
//!   서명 없이 개발자 모드 등록을 하므로 개발자 모드가 꺼진 PC에서는 실패할 수 있다.
//!   셸 확장 항목은 "추가 옵션 표시"에도 함께 나오므로, 성공하면 위의 옛 메뉴 키는 넣지 않고 실패했을 때만 대신 넣는다.

use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::{HSTRING, PCWSTR, w};

use crate::extract::EXTENSIONS;
use crate::util::{self, VERSION};

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\pb-zip";
const COMPRESS_KEYS: [&str; 2] = [r"Software\Classes\*\shell\pb-zip.compress", r"Software\Classes\Directory\shell\pb-zip.compress"];

fn extract_key(ext: &str) -> String {
    format!(r"Software\Classes\SystemFileAssociations\.{ext}\shell\pb-zip.extract")
}

pub fn install_dir() -> PathBuf {
    util::known_folder(&windows::Win32::UI::Shell::FOLDERID_UserProgramFiles, "AppData\\Local\\Programs").join("pebbles").join("pb-zip")
}

pub fn installed_exe() -> PathBuf {
    install_dir().join("pb-zip.exe")
}

const DLL: &str = "pb_zip_shell.dll";
const PKG_NAME: &str = "pebbles.pb-zip";
const PKG_PUBLISHER: &str = "CN=pebbles";
/// shellext.rs의 CLSID_COMMAND와 같아야 한다
const CLSID: &str = "6f3e2a10-5b7c-4d21-9a8e-70627a697001";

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

fn reg_get(key: &str, name: Option<&str>) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    let name_h = name.map(HSTRING::from);
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            name_h.as_ref().map(|h| PCWSTR(h.as_ptr())).unwrap_or(PCWSTR::null()),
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
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn reg_delete_tree(key: &str) {
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key));
    }
}

fn notify() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// 등록된 exe (등록 안 됐으면 None). 메뉴 방식(첫 메뉴/옛 메뉴)과 상관없이 늘 쓰는 앱 목록 항목에서 읽는다.
pub fn registered_exe() -> Option<String> {
    let cmd = reg_get(UNINSTALL_KEY, Some("UninstallString"))?;
    let exe = cmd.trim_start_matches('"').split('"').next()?.to_string();
    Some(exe)
}

/// 지금 exe를 설치 위치에 복사한다 (같은 exe면 그대로). 실행 중인 옛 exe(MCP 서버 등)는 이름만 바꿔 둔다.
fn install() -> Result<PathBuf, String> {
    let src = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("폴더를 만들지 못했어요: {}\n{e}", dir.display()))?;
    cleanup_old(&dir);
    let dst = install_file(&src, &dir, "pb-zip.exe").map_err(|e| format!("exe를 복사하지 못했어요.\n{e}"))?;
    cleanup_old(&dir);
    Ok(dst)
}

/// `src`를 `dir\name`으로 복사. 쓰는 중인 옛 파일(실행 중인 exe, 탐색기에 올라간 DLL)은 이름만 바꿔 비켜 둔다.
fn install_file(src: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let dst = dir.join(name);
    if util::same_path(src, &dst) {
        return Ok(dst);
    }
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let mut old = None;
    if dst.exists() {
        let o = dir.join(format!("{stem}.{}.old", std::process::id()));
        let _ = std::fs::remove_file(&o);
        std::fs::rename(&dst, &o)?;
        old = Some(o);
    }
    let tmp = dir.join(format!("{name}.tmp"));
    if let Err(e) = std::fs::copy(src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst)) {
        let _ = std::fs::remove_file(&tmp);
        if let Some(o) = old {
            let _ = std::fs::rename(o, &dst);
        }
        return Err(e);
    }
    Ok(dst)
}

fn cleanup_old(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("old")) {
            let _ = std::fs::remove_file(&p); // 아직 실행 중이면 다음에
        }
    }
}

pub struct Registered {
    pub exe: PathBuf,
    /// Windows 11 첫 메뉴(셸 확장 패키지) 등록 결과
    pub modern: Result<(), String>,
}

/// 첫 메뉴(셸 확장) 등록이 되면 옛 메뉴 항목은 넣지 않는다 — 셸 확장 항목이 "추가 옵션 표시"에도
/// 함께 나오므로 둘 다 두면 겹친다. 셸 확장이 실패했을 때만 옛 메뉴로 대신한다.
pub fn register() -> Result<Registered, String> {
    let exe = install()?;
    let modern = register_modern();
    if modern.is_ok() {
        remove_classic();
    } else {
        register_classic(&exe)?;
    }
    register_uninstall(&exe)?;
    notify();
    Ok(Registered { exe, modern })
}

fn remove_classic() {
    for ext in EXTENSIONS {
        reg_delete_tree(&extract_key(ext));
    }
    for key in COMPRESS_KEYS {
        reg_delete_tree(key);
    }
}

fn register_classic(exe: &Path) -> Result<(), String> {
    let exe_s = exe.display().to_string();
    let icon = format!("{exe_s},0");
    for ext in EXTENSIONS {
        let key = extract_key(ext);
        reg_set(&key, Some("MUIVerb"), "압축 풀기")?;
        reg_set(&key, Some("Icon"), &icon)?;
        reg_set(&key, Some("MultiSelectModel"), "Player")?;
        reg_set(&format!(r"{key}\command"), None, &format!("\"{exe_s}\" x \"%1\""))?;
    }
    for key in COMPRESS_KEYS {
        reg_set(key, Some("MUIVerb"), "ZIP으로 압축하기")?;
        reg_set(key, Some("Icon"), &icon)?;
        reg_set(key, Some("MultiSelectModel"), "Player")?;
        reg_set(&format!(r"{key}\command"), None, &format!("\"{exe_s}\" a \"%1\""))?;
    }
    Ok(())
}

/// 셸 확장 DLL을 설치하고 sparse 패키지를 (다시) 등록한다
fn register_modern() -> Result<(), String> {
    let dir = install_dir();
    let src = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name(DLL);
    if !src.exists() {
        return Err(format!("{DLL}이(가) pb-zip.exe 옆에 없어요"));
    }
    install_file(&src, &dir, DLL).map_err(|e| format!("{DLL}을(를) 복사하지 못했어요: {e}"))?;
    let pkg = dir.join("pkg");
    std::fs::create_dir_all(&pkg).map_err(|e| e.to_string())?;
    std::fs::write(pkg.join("logo.png"), LOGO_PNG).map_err(|e| e.to_string())?;
    let manifest = pkg.join("AppxManifest.xml");
    std::fs::write(&manifest, manifest_xml()).map_err(|e| e.to_string())?;
    remove_package(); // 같은 버전을 다시 등록하면 거절되므로 지우고 새로
    package::register(&manifest, &dir).map_err(|e| format!("패키지 등록 실패: {e}"))
}

fn remove_package() {
    let _ = package::remove(PKG_NAME, PKG_PUBLISHER);
}

/// 앱 목록에는 안 나오지만(AppListEntry=none) 매니페스트에 로고가 꼭 있어야 한다 — 1×1 투명 PNG
const LOGO_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49,
    0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0x64, 0x60, 0xF8, 0x5F, 0x0F, 0x00, 0x02, 0x87, 0x01, 0x80, 0xEB, 0x47, 0xBA,
    0x92, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// 모든 파일(*)과 폴더에 항목 하나. 풀기/압축은 DLL이 고른 파일을 보고 정한다.
fn manifest_xml() -> String {
    let mut nums: Vec<&str> = VERSION.split(['.', '-']).take(3).collect();
    nums.resize(3, "0");
    let version = format!("{}.0", nums.join("."));
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
  xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
  xmlns:uap10="http://schemas.microsoft.com/appx/manifest/uap/windows10/10"
  xmlns:desktop4="http://schemas.microsoft.com/appx/manifest/desktop/windows10/4"
  xmlns:desktop5="http://schemas.microsoft.com/appx/manifest/desktop/windows10/5"
  xmlns:com="http://schemas.microsoft.com/appx/manifest/com/windows10"
  xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
  IgnorableNamespaces="uap uap10 desktop4 desktop5 com rescap">
  <Identity Name="{PKG_NAME}" Publisher="{PKG_PUBLISHER}" Version="{version}" ProcessorArchitecture="neutral"/>
  <Properties>
    <DisplayName>pb-zip</DisplayName>
    <PublisherDisplayName>pebbles</PublisherDisplayName>
    <Logo>logo.png</Logo>
    <uap10:AllowExternalContent>true</uap10:AllowExternalContent>
  </Properties>
  <Resources><Resource Language="ko-kr"/></Resources>
  <Dependencies><TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.19041.0" MaxVersionTested="10.0.26100.0"/></Dependencies>
  <Capabilities><rescap:Capability Name="runFullTrust"/><rescap:Capability Name="unvirtualizedResources"/></Capabilities>
  <Applications>
    <Application Id="pbzip" Executable="pb-zip.exe" uap10:TrustLevel="mediumIL" uap10:RuntimeBehavior="win32App">
      <uap:VisualElements AppListEntry="none" DisplayName="pb-zip" Description="pb-zip" BackgroundColor="transparent" Square150x150Logo="logo.png" Square44x44Logo="logo.png"/>
      <Extensions>
        <desktop4:Extension Category="windows.fileExplorerContextMenus">
          <desktop4:FileExplorerContextMenus>
            <desktop5:ItemType Type="*"><desktop5:Verb Id="PbZip" Clsid="{CLSID}"/></desktop5:ItemType>
            <desktop5:ItemType Type="Directory"><desktop5:Verb Id="PbZipDir" Clsid="{CLSID}"/></desktop5:ItemType>
          </desktop4:FileExplorerContextMenus>
        </desktop4:Extension>
        <com:Extension Category="windows.comServer">
          <com:ComServer>
            <com:SurrogateServer DisplayName="pb-zip shell">
              <com:Class Id="{CLSID}" Path="{DLL}" ThreadingModel="STA"/>
            </com:SurrogateServer>
          </com:ComServer>
        </com:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>
"#
    )
}

/// WinRT PackageManager로 등록·제거 (PowerShell 없이)
mod package {
    use std::path::Path;

    use windows::Foundation::Uri;
    use windows::Management::Deployment::{PackageManager, RegisterPackageOptions};
    use windows::core::HSTRING;

    fn uri(p: &Path) -> windows::core::Result<Uri> {
        let s = p.display().to_string().replace('\\', "/");
        Uri::CreateUri(&HSTRING::from(format!("file:///{s}")))
    }

    pub fn register(manifest: &Path, external: &Path) -> Result<(), String> {
        let run = || -> windows::core::Result<()> {
            let pm = PackageManager::new()?;
            let opt = RegisterPackageOptions::new()?;
            opt.SetDeveloperMode(true)?;
            opt.SetExternalLocationUri(&uri(external)?)?;
            opt.SetForceUpdateFromAnyVersion(true)?;
            pm.RegisterPackageByUriAsync(&uri(manifest)?, &opt)?.join()?;
            Ok(())
        };
        run().map_err(|e| {
            let msg = e.message();
            let hint = if e.code().0 as u32 == 0x80073CFF || msg.contains("개발자") || msg.to_lowercase().contains("developer") {
                " — 설정 › 시스템 › 개발자용에서 개발자 모드를 켜면 돼요"
            } else {
                ""
            };
            format!("{msg} (0x{:08X}){hint}", e.code().0 as u32)
        })
    }

    pub fn remove(name: &str, publisher: &str) -> windows::core::Result<()> {
        let pm = PackageManager::new()?;
        for p in pm.FindPackagesByUserSecurityIdNamePublisher(&HSTRING::new(), &HSTRING::from(name), &HSTRING::from(publisher))? {
            let full = p.Id()?.FullName()?;
            pm.RemovePackageAsync(&full)?.join()?;
        }
        Ok(())
    }
}

/// 메뉴와 앱 목록 등록을 지운다. 설치된 exe는 실행 중이 아니면 지운다.
pub fn unregister() -> Result<(), String> {
    remove_package();
    remove_classic();
    reg_delete_tree(UNINSTALL_KEY);
    notify();
    move_out_loaded_files(&install_dir());
    let me = std::env::current_exe().ok();
    if !me.as_deref().is_some_and(|m| util::same_path(m, &installed_exe())) {
        let _ = std::fs::remove_dir_all(install_dir());
    } else {
        remove_dir_later(&install_dir());
    }
    Ok(())
}

fn register_uninstall(exe: &Path) -> Result<(), String> {
    let exe_s = exe.display().to_string();
    let today = {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}{:02}{:02}", t.wYear, t.wMonth, t.wDay)
    };
    for (name, value) in [
        ("DisplayName", "pb-zip".to_string()),
        ("DisplayVersion", VERSION.to_string()),
        ("DisplayIcon", format!("{exe_s},0")),
        ("Publisher", "pebbles".to_string()),
        ("InstallLocation", install_dir().display().to_string()),
        ("InstallDate", today),
        ("UninstallString", format!("\"{exe_s}\" --uninstall")),
        ("QuietUninstallString", format!("\"{exe_s}\" --uninstall --yes")),
    ] {
        reg_set(UNINSTALL_KEY, Some(name), &value)?;
    }
    let size_kb = std::fs::metadata(exe).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    for (name, value) in [(w!("NoModify"), 1u32), (w!("NoRepair"), 1), (w!("EstimatedSize"), size_kb)] {
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(UNINSTALL_KEY),
                name,
                REG_DWORD.0,
                Some(&value as *const u32 as *const _),
                4,
            );
        }
    }
    Ok(())
}

/// 탐색기가 아직 붙잡고 있는 DLL(과 그 .old)은 지울 수 없지만 이름은 바꿀 수 있다 →
/// 임시 폴더로 비켜 두어 설치 폴더는 깨끗이 지워지게 한다. (임시 폴더는 Windows가 나중에 정리)
fn move_out_loaded_files(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let tmp = std::env::temp_dir();
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_lowercase();
        if !(name.starts_with("pb_zip_shell.") && (name.ends_with(".dll") || name.ends_with(".old"))) {
            continue;
        }
        if std::fs::remove_file(&p).is_ok() {
            continue;
        }
        let to = tmp.join(format!("pb_zip_shell.{}.{}.old", std::process::id(), name.len()));
        let _ = std::fs::rename(&p, to);
    }
}

/// 실행 중인 exe는 자기 자신을 지울 수 없으니, 이 프로세스가 끝난 뒤 cmd가 지운다
fn remove_dir_later(dir: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = format!("ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{}\"", dir.display());
    let _ = std::process::Command::new("cmd.exe")
        .raw_arg(format!("/D /S /C \"{script}\""))
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// `--uninstall` (설정 › 앱 › 제거)
pub fn uninstall(yes: bool) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    if !yes {
        let text = format!(
            "pb-zip을 제거할까요?\n\n· 탐색기 우클릭 메뉴를 지워요\n· 프로그램과 설정을 지워요\n\n위치: {}",
            install_dir().display()
        );
        let r = unsafe { MessageBoxW(None, &HSTRING::from(text), w!("pb-zip 제거"), MB_OKCANCEL | MB_ICONQUESTION | MB_SETFOREGROUND) };
        if r != IDOK {
            return;
        }
    }
    let _ = unregister();
    let _ = std::fs::remove_dir_all(util::data_dir());
    if !yes {
        unsafe {
            MessageBoxW(None, w!("pb-zip을 제거했어요."), w!("pb-zip"), MB_OK | MB_ICONINFORMATION);
        }
    }
}

/// 클립보드에 글자 넣기
pub fn copy_text(s: &str) -> bool {
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    const CF_UNICODETEXT: u32 = 13;
    let data: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = (|| -> Option<()> {
            let h: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2).ok()?;
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(h);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h.0))).ok()?;
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

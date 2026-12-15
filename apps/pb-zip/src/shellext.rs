//! pb_zip_shell.dll — Windows 11 첫 우클릭 메뉴용 셸 확장 (IExplorerCommand)
//!
//! 탐색기(explorer.exe) 안에 올라오므로 하는 일을 최소로 둔다: 제목·아이콘을 알려 주고,
//! 누르면 같은 폴더의 pb-zip.exe를 `x`/`a` + 고른 경로들로 띄우는 것뿐. 실제 일은 전부 exe가 한다.
//!
//! 항목은 하나만 낸다. 한 앱이 항목을 둘 이상 내면 Windows 11이 "pb-zip ▸" 하위 메뉴로 묶어 버리기 때문.
//! - 고른 것이 전부 압축 파일 → "압축 풀기"
//! - 그 밖(일반 파일, 폴더, 섞여 있음) → "ZIP으로 압축하기"
//! 그래서 압축 파일만 골랐을 때는 "ZIP으로 압축하기"가 없다 (압축 파일과 다른 파일을 함께 고르면 압축).
//!
//! 여기서 패닉이 나면 탐색기가 죽으므로 unwrap 없이 실패는 조용히 넘긴다.

#![allow(non_snake_case)]

mod exts;

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::core::*;

/// 매니페스트의 com:Class Id와 같아야 한다 (shell.rs)
pub const CLSID_COMMAND: GUID = GUID::from_u128(0x6f3e2a10_5b7c_4d21_9a8e_70627a697001);

static MODULE: AtomicIsize = AtomicIsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
extern "system" fn DllMain(module: HINSTANCE, reason: u32, _: *mut c_void) -> BOOL {
    const DLL_PROCESS_ATTACH: u32 = 1;
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0 as isize, Ordering::Relaxed);
    }
    TRUE
}

/// 이 DLL 옆의 pb-zip.exe
fn exe_path() -> Option<Vec<u16>> {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(Some(HMODULE(MODULE.load(Ordering::Relaxed) as *mut c_void)), &mut buf) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    buf.truncate(n);
    let cut = buf.iter().rposition(|&c| c == '\\' as u16)?;
    buf.truncate(cut + 1);
    buf.extend("pb-zip.exe".encode_utf16());
    Some(buf)
}

fn co_str(s: &[u16]) -> Result<PWSTR> {
    unsafe {
        let p = CoTaskMemAlloc((s.len() + 1) * 2) as *mut u16;
        if p.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
        *p.add(s.len()) = 0;
        Ok(PWSTR(p))
    }
}

/// 고른 항목들의 파일 시스템 경로 (가상 항목은 건너뜀)
fn paths(items: &IShellItemArray) -> Vec<Vec<u16>> {
    let mut out = Vec::new();
    let n = unsafe { items.GetCount() }.unwrap_or(0);
    for i in 0..n {
        let Ok(item) = (unsafe { items.GetItemAt(i) }) else { continue };
        let Ok(p) = (unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }) else { continue };
        let s = unsafe { p.as_wide() }.to_vec();
        unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
        if !s.is_empty() {
            out.push(s);
        }
    }
    out
}

/// 확장자가 압축 형식이고 폴더가 아닌지
fn is_archive(path: &[u16]) -> bool {
    let name_at = path.iter().rposition(|&c| c == '\\' as u16 || c == '/' as u16).map_or(0, |i| i + 1);
    let Some(dot) = path[name_at..].iter().rposition(|&c| c == '.' as u16) else { return false };
    let ext = String::from_utf16_lossy(&path[name_at + dot + 1..]).to_ascii_lowercase();
    if !exts::EXTENSIONS.contains(&ext.as_str()) {
        return false;
    }
    let mut z = path.to_vec();
    z.push(0);
    let a = unsafe { GetFileAttributesW(PCWSTR(z.as_ptr())) };
    a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_DIRECTORY.0 == 0
}

/// 풀기(true) / 압축(false)
fn wants_extract(items: Ref<IShellItemArray>) -> bool {
    let Some(items) = items.as_ref() else { return false };
    let ps = paths(items);
    !ps.is_empty() && ps.iter().all(|p| is_archive(p))
}

/// `"exe" verb "p1" "p2" …` — 명령줄 한도(32K)를 넘으면 나눠 띄운다. exe 쪽 collect.rs가 다시 하나로 모은다.
fn launch(exe: &[u16], verb: &str, paths: &[Vec<u16>]) -> Result<()> {
    const LIMIT: usize = 30_000;
    let head: Vec<u16> = std::iter::once('"' as u16)
        .chain(exe.iter().copied())
        .chain(format!("\" {verb}").encode_utf16())
        .collect();
    let mut cmd = head.clone();
    let mut count = 0;
    for p in paths {
        if count > 0 && cmd.len() + p.len() + 3 > LIMIT {
            spawn(exe, cmd)?;
            cmd = head.clone();
            count = 0;
        }
        cmd.extend(" \"".encode_utf16());
        cmd.extend_from_slice(p);
        cmd.push('"' as u16);
        count += 1;
    }
    if count > 0 {
        spawn(exe, cmd)?;
    }
    Ok(())
}

fn spawn(exe: &[u16], mut cmd: Vec<u16>) -> Result<()> {
    let mut app: Vec<u16> = exe.to_vec();
    app.push(0);
    cmd.push(0);
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            None,
            &si,
            &mut pi,
        )?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[implement(IExplorerCommand)]
struct Command;

impl Command {
    fn new() -> Self {
        LIVE.fetch_add(1, Ordering::Relaxed);
        Command
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

impl IExplorerCommand_Impl for Command_Impl {
    fn GetTitle(&self, items: Ref<IShellItemArray>) -> Result<PWSTR> {
        let t = if wants_extract(items) { "압축 풀기" } else { "ZIP으로 압축하기" };
        co_str(&t.encode_utf16().collect::<Vec<_>>())
    }

    fn GetIcon(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        let mut s = exe_path().ok_or(Error::from(E_FAIL))?;
        s.extend(",0".encode_utf16());
        co_str(&s)
    }

    fn GetToolTip(&self, _: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID_COMMAND)
    }

    fn GetState(&self, _: Ref<IShellItemArray>, _: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _: Ref<IBindCtx>) -> Result<()> {
        let items = items.ok()?;
        let exe = exe_path().ok_or(Error::from(E_FAIL))?;
        let ps = paths(items);
        if ps.is_empty() {
            return Ok(());
        }
        let verb = if ps.iter().all(|p| is_archive(p)) { "x" } else { "a" };
        launch(&exe, verb, &ps)
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
struct Factory;

impl Factory {
    fn new() -> Self {
        LIVE.fetch_add(1, Ordering::Relaxed);
        Factory
    }
}

impl Drop for Factory {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let cmd: IExplorerCommand = Command::new().into();
        unsafe { cmd.query(riid, ppv).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            LIVE.fetch_add(1, Ordering::Relaxed);
        } else {
            LIVE.fetch_sub(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if clsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = std::ptr::null_mut() };
    if unsafe { *clsid } != CLSID_COMMAND {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let f: IClassFactory = Factory::new().into();
    unsafe { f.query(riid, ppv) }
}

#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LIVE.load(Ordering::Relaxed) == 0 { S_OK } else { S_FALSE }
}

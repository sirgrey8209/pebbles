//! 압축 풀기 공통 흐름
//!
//! 어떤 형식이든 같은 순서로 푼다.
//! 1. 압축 파일 옆에 숨김 임시 폴더(`.pb-zip-…`)를 만들고 그 안에 푼다.
//! 2. 다 풀리면 임시 폴더 최상단을 본다.
//!    - 항목이 하나(파일이든 폴더든) → 그 항목만 압축 파일 옆으로 옮긴다.
//!    - 여러 개 → 임시 폴더를 압축 파일 이름의 폴더로 바꾼다.
//!    이미 같은 이름이 있으면 `이름 (2)`처럼 새 이름을 쓴다. 덮어쓰지 않는다.
//! 3. 취소·실패하면 임시 폴더째 지운다. 원래 있던 파일은 건드리지 않는다.
//!
//! 이름을 옮기는 건 같은 디스크 안 이름 바꾸기라서 파일 크기와 상관없이 바로 끝난다.
//! TAR.GZ처럼 끝까지 풀어 봐야 목록을 아는 형식도 한 번만 읽으면 된다.

mod rar;
mod sevenz;
mod stream;
mod zip;

use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::job::{Ctx, Progress, Result, msg};
use crate::names;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Zip,
    SevenZ,
    Rar,
    Tar,
    /// 압축 스트림 하나(gz·bz2·xz·zst·lzma·lz). 안이 TAR면 TAR로 푼다.
    Stream(stream::Codec),
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::SevenZ => "7z",
            Format::Rar => "rar",
            Format::Tar => "tar",
            Format::Stream(c) => c.name(),
        }
    }
}

pub use crate::exts::EXTENSIONS;

/// 확장자가 아니라 파일 앞부분(매직 넘버)으로 형식을 고른다
pub fn detect(path: &Path) -> Result<Format> {
    let mut head = [0u8; 512];
    let n = {
        let mut f = File::open(path)?;
        let mut n = 0;
        while n < head.len() {
            match f.read(&mut head[n..])? {
                0 => break,
                k => n += k,
            }
        }
        n
    };
    let h = &head[..n];
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    Ok(if h.starts_with(b"PK\x03\x04") || h.starts_with(b"PK\x05\x06") || h.starts_with(b"PK\x07\x08") {
        Format::Zip
    } else if h.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Format::SevenZ
    } else if h.starts_with(b"Rar!\x1A\x07") {
        Format::Rar
    } else if let Some(c) = stream::Codec::sniff(h, &ext) {
        Format::Stream(c)
    } else if n >= 262 && &h[257..262] == b"ustar" || ext == "tar" {
        Format::Tar
    } else if ext == "zip" || ext == "zipx" {
        Format::Zip // 앞에 다른 데이터가 붙은 ZIP(자동 풀림 exe 등)
    } else {
        return Err(msg("지원하지 않는 압축 형식이에요"));
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// 최상단 항목이 하나면 그 자리에, 아니면 폴더를 만들어서
    Smart,
    /// 항상 압축 파일 옆에 (항목마다 이름이 겹치면 새 이름)
    Here,
    /// 항상 압축 파일 이름의 폴더를 만들어서
    Folder,
}

pub struct Outcome {
    /// 풀린 결과 (파일·폴더 하나, 또는 Here 모드에서는 풀린 폴더 위치)
    pub path: PathBuf,
    pub files: u64,
    pub warnings: Vec<String>,
}

/// 풀어 넣을 곳 (임시 폴더). 형식별 모듈은 이것만 보고 쓴다.
pub struct Out {
    pub root: PathBuf,
    pub files: AtomicU64,
    warnings: Mutex<Vec<String>>,
}

impl Out {
    fn new(root: PathBuf) -> Self {
        Out { root, files: AtomicU64::new(0), warnings: Mutex::new(Vec::new()) }
    }

    /// 압축 안 이름 → 실제로 쓸 경로. 건너뛸 항목이면 None.
    pub fn target(&self, name: &str) -> Option<PathBuf> {
        if names::is_junk(name) {
            return None;
        }
        names::safe_rel_path(name).map(|rel| self.root.join(rel))
    }

    pub fn create_file(&self, path: &Path) -> std::io::Result<File> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let f = File::create(path)?;
        self.files.fetch_add(1, Ordering::Relaxed);
        Ok(f)
    }

    pub fn create_dir(&self, path: &Path) {
        if let Err(e) = std::fs::create_dir_all(path) {
            self.warn(path, &crate::job::io_msg(&e));
        }
    }

    pub fn warn(&self, path: &Path, what: &str) {
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        self.warnings.lock().unwrap().push(format!("{}: {what}", rel.display()));
    }

    /// 암호를 다시 넣고 처음부터 풀 때 — 지금까지 푼 것을 비운다
    pub fn clear(&self) -> std::io::Result<()> {
        std::fs::remove_dir_all(&self.root)?;
        std::fs::create_dir_all(&self.root)?;
        self.files.store(0, Ordering::Relaxed);
        self.warnings.lock().unwrap().clear();
        Ok(())
    }
}

thread_local! {
    static BUF: RefCell<Vec<u8>> = RefCell::new(vec![0u8; 256 * 1024]);
}

/// 이보다 큰 파일은 푸는 스레드와 쓰는 스레드를 나눠 겹쳐 돌린다
const PIPE_MIN: u64 = 8 << 20;
const PIPE_BUF: usize = 1 << 20;

/// 읽어서 쓰면서 진행률을 올린다(`count`). 취소되면 중간에 멈춘다.
/// `size`(풀린 크기)를 알면 파일 자리를 미리 잡고, 크면 풀기와 디스크 쓰기를 동시에 한다.
pub fn copy(r: &mut dyn Read, w: &mut File, prog: &Progress, count: bool, size: Option<u64>) -> Result<u64> {
    if let Some(n) = size.filter(|&n| n >= 1 << 20) {
        let _ = w.set_len(n); // 조각나지 않게 미리 (순서대로 쓰므로 0으로 채우는 비용 없음)
    }
    let total = if size.is_some_and(|n| n >= PIPE_MIN) { copy_piped(r, w, prog, count)? } else { copy_simple(r, w, prog, count)? };
    if size.is_some_and(|n| n != total && n >= 1 << 20) {
        w.set_len(total)?;
    }
    Ok(total)
}

fn read_err(e: std::io::Error, prog: &Progress) -> crate::job::Error {
    if prog.check().is_err() { crate::job::Error::Cancelled } else { e.into() } // 취소로 끊긴 읽기면 취소
}

fn copy_simple(r: &mut dyn Read, w: &mut File, prog: &Progress, count: bool) -> Result<u64> {
    BUF.with(|b| {
        let mut buf = b.borrow_mut();
        let mut total = 0u64;
        loop {
            prog.check()?;
            let n = match r.read(&mut buf) {
                Ok(0) => return Ok(total),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(read_err(e, prog)),
            };
            w.write_all(&buf[..n])?;
            total += n as u64;
            if count {
                prog.add(n as u64);
            }
        }
    })
}

/// 큰 파일: 이 스레드는 풀기만, 쓰기는 다른 스레드가. 버퍼 4개를 돌려 쓴다.
fn copy_piped(r: &mut dyn Read, w: &mut File, prog: &Progress, count: bool) -> Result<u64> {
    use std::sync::mpsc::sync_channel;
    let (full_tx, full_rx) = sync_channel::<(Vec<u8>, usize)>(4);
    let (empty_tx, empty_rx) = sync_channel::<Vec<u8>>(4);
    for _ in 0..4 {
        let _ = empty_tx.send(vec![0u8; PIPE_BUF]);
    }
    std::thread::scope(|s| {
        let writer = s.spawn(move || -> std::io::Result<()> {
            for (buf, n) in full_rx {
                let r = w.write_all(&buf[..n]);
                if count {
                    prog.add(n as u64);
                }
                let _ = empty_tx.send(buf);
                r?;
            }
            Ok(())
        });
        let mut total = 0u64;
        let result = (|| -> Result<()> {
            loop {
                prog.check()?;
                let Ok(mut buf) = empty_rx.recv() else { return Ok(()) }; // 쓰기 쪽이 오류로 끝남
                // 버퍼를 가득 채워 보낸다 (작은 쓰기를 줄이려고)
                let mut n = 0;
                while n < buf.len() {
                    match r.read(&mut buf[n..]) {
                        Ok(0) => break,
                        Ok(k) => n += k,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(read_err(e, prog)),
                    }
                }
                if n == 0 {
                    return Ok(());
                }
                total += n as u64;
                if full_tx.send((buf, n)).is_err() {
                    return Ok(());
                }
            }
        })();
        drop(full_tx);
        let written = writer.join().unwrap_or_else(|_| Err(std::io::Error::other("쓰기 스레드 오류")));
        result?;
        written?;
        Ok(total)
    })
}

/// `a.tar.gz` → `a`, `a.part1.rar` → `a`, `a.zip` → `a`
pub fn stem(archive: &Path) -> String {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    for ext in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar.lzma", ".tar.lz"] {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    let mut s = match name.rfind('.') {
        Some(i) if i > 0 => name[..i].to_string(),
        _ => name.clone(),
    };
    // a.part01.rar → a
    if lower.ends_with(".rar")
        && let Some(i) = s.to_ascii_lowercase().rfind(".part")
        && s[i + 5..].chars().all(|c| c.is_ascii_digit())
        && s.len() > i + 5
    {
        s.truncate(i);
    }
    if s.is_empty() { "압축 풀림".into() } else { s }
}

/// 이미 있으면 `이름 (2).확장자`, `폴더 (2)` …
pub fn unique(path: PathBuf, is_dir: bool) -> PathBuf {
    if std::fs::symlink_metadata(&path).is_err() {
        return path;
    }
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (base, ext) = match name.rfind('.') {
        Some(i) if !is_dir && i > 0 => (name[..i].to_string(), name[i..].to_string()),
        _ => (name.clone(), String::new()),
    };
    for n in 2.. {
        let p = parent.join(format!("{base} ({n}){ext}"));
        if std::fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
    unreachable!()
}

fn set_hidden(path: &Path, hidden: bool) {
    use windows::Win32::Storage::FileSystem::*;
    let w = crate::util::wide(path);
    unsafe {
        let attr = GetFileAttributesW(windows::core::PCWSTR(w.as_ptr()));
        if attr == INVALID_FILE_ATTRIBUTES {
            return;
        }
        let attr = if hidden { attr | FILE_ATTRIBUTE_HIDDEN.0 } else { attr & !FILE_ATTRIBUTE_HIDDEN.0 };
        let _ = SetFileAttributesW(windows::core::PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attr));
    }
}

/// 강제 종료로 남은 임시 폴더·파일(`.pb-zip-<pid>-…`)을 치운다. 그 pid가 아직 살아 있으면 건드리지 않는다.
pub fn clean_stale(dir: &Path) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(".pb-zip-") else { continue };
        let Some(pid) = rest.split(['-', '.']).next().and_then(|p| p.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() {
            continue;
        }
        let alive = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map(|h| unsafe { CloseHandle(h) }).is_ok();
        if !alive {
            let p = e.path();
            let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
}

fn make_stage(dir: &Path) -> Result<PathBuf> {
    clean_stale(dir);
    static N: AtomicU64 = AtomicU64::new(0);
    loop {
        let p = dir.join(format!(".pb-zip-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        match std::fs::create_dir(&p) {
            Ok(()) => {
                set_hidden(&p, true);
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(msg(format!("풀 폴더를 만들지 못했어요: {}\n{}", dir.display(), crate::job::io_msg(&e)))),
        }
    }
}

pub fn display_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// 압축 파일 하나를 푼다. `dest_dir`가 없으면 압축 파일이 있는 폴더.
pub fn extract(archive: &Path, dest_dir: Option<&Path>, mode: Mode, ctx: &Ctx) -> Result<Outcome> {
    let fmt = detect(archive)?;
    let dir = match dest_dir {
        Some(d) => d.to_path_buf(),
        None => archive.parent().map(Path::to_path_buf).ok_or_else(|| msg("폴더를 알 수 없어요"))?,
    };
    std::fs::create_dir_all(&dir)?;
    let stage = make_stage(&dir)?;
    let out = Out::new(stage.clone());
    let r = match fmt {
        Format::Zip => zip::extract(archive, &out, ctx),
        Format::SevenZ => sevenz::extract(archive, &out, ctx),
        Format::Rar => rar::extract(archive, &out, ctx),
        Format::Tar => stream::extract_tar_file(archive, &out, ctx),
        Format::Stream(c) => stream::extract(archive, c, &stem(archive), &out, ctx),
    };
    if let Err(e) = r {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }
    let files = out.files.load(Ordering::Relaxed);
    let warnings = std::mem::take(&mut *out.warnings.lock().unwrap());
    let path = match finish(&stage, &dir, &stem(archive), mode) {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(e);
        }
    };
    Ok(Outcome { path, files, warnings })
}

/// 임시 폴더 → 최종 위치
fn finish(stage: &Path, dir: &Path, stem: &str, mode: Mode) -> Result<PathBuf> {
    let top: Vec<PathBuf> = std::fs::read_dir(stage)?.flatten().map(|e| e.path()).collect();
    if top.is_empty() {
        let _ = std::fs::remove_dir(stage);
        return Err(msg("풀 수 있는 파일이 없어요 (빈 압축 파일)"));
    }
    let move_out = |p: &Path| -> Result<PathBuf> {
        let is_dir = p.is_dir();
        let to = unique(dir.join(p.file_name().unwrap()), is_dir);
        std::fs::rename(p, &to).map_err(|e| msg(format!("옮기지 못했어요: {}\n{}", to.display(), crate::job::io_msg(&e))))?;
        Ok(to)
    };
    let as_folder = |stage: &Path| -> Result<PathBuf> {
        let to = unique(dir.join(stem), true);
        std::fs::rename(stage, &to).map_err(|e| msg(format!("폴더 이름을 바꾸지 못했어요: {}\n{}", to.display(), crate::job::io_msg(&e))))?;
        set_hidden(&to, false);
        Ok(to)
    };
    match mode {
        Mode::Smart if top.len() == 1 => {
            let to = move_out(&top[0])?;
            let _ = std::fs::remove_dir(stage);
            Ok(to)
        }
        Mode::Smart | Mode::Folder => as_folder(stage),
        Mode::Here => {
            for p in &top {
                move_out(p)?;
            }
            let _ = std::fs::remove_dir(stage);
            Ok(dir.to_path_buf())
        }
    }
}

// ---------- 목록 (MCP) ----------

pub struct Entry {
    pub name: String,
    pub size: u64,
    pub dir: bool,
    pub encrypted: bool,
}

pub fn list(archive: &Path, ctx: &Ctx) -> Result<(Format, Vec<Entry>)> {
    let fmt = detect(archive)?;
    let entries = match fmt {
        Format::Zip => zip::list(archive)?,
        Format::SevenZ => sevenz::list(archive, ctx)?,
        Format::Rar => rar::list(archive, ctx)?,
        Format::Tar => stream::list_tar_file(archive, ctx)?,
        Format::Stream(c) => stream::list(archive, c, &stem(archive), ctx)?,
    };
    Ok((fmt, entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems() {
        assert_eq!(stem(Path::new("a.tar.gz")), "a");
        assert_eq!(stem(Path::new("자료.zip")), "자료");
        assert_eq!(stem(Path::new("movie.part01.rar")), "movie");
        assert_eq!(stem(Path::new("a.b.7z")), "a.b");
        assert_eq!(stem(Path::new(".zip")), ".zip");
    }
}

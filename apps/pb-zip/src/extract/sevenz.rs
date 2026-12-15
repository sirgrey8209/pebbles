//! 7z 풀기 — 블록(압축 단위)끼리는 서로 독립이라 블록마다 스레드를 나눠 푼다.
//! 통짜(solid) 압축이라 블록이 하나뿐이면 그 블록 안에서 LZMA2 멀티스레드를 쓴다(만든 쪽이 MT로 만들었을 때).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use sevenz_rust2::{Archive, BlockDecoder, Error as SzError, Password};

use super::{Entry, Out, copy, display_name};
use crate::job::{Ctx, Error, PwFlow, Result, msg};
use crate::{names, util};

fn szerr(e: SzError) -> Error {
    match e {
        SzError::PasswordRequired => msg("암호가 필요해요"),
        SzError::MaybeBadPassword(_) => msg("암호가 틀렸어요"),
        SzError::ChecksumVerificationFailed => msg("CRC가 맞지 않아요 (손상된 파일)"),
        SzError::UnsupportedCompressionMethod(m) => msg(format!("지원하지 않는 압축 방식이에요 ({m})")),
        SzError::Io(e, _) | SzError::FileOpen(e, _) => e.into(),
        other => msg(format!("7z 파일을 읽지 못했어요 ({other})")),
    }
}

fn is_pw_error(e: &SzError) -> bool {
    matches!(e, SzError::PasswordRequired | SzError::MaybeBadPassword(_))
}

/// 헤더까지 암호가 걸린 7z는 여는 순간 암호가 필요하다
fn open(path: &Path, flow: &mut PwFlow) -> Result<(Archive, Password)> {
    let mut pw = Password::empty();
    loop {
        match Archive::open_with_password(path, &pw) {
            Ok(a) => {
                if !pw.is_empty() {
                    flow.accepted();
                }
                return Ok((a, pw));
            }
            // 헤더 암호: 암호를 넣었는데 헤더를 못 읽으면 (손상보다는) 암호가 틀린 것이다
            Err(e) if is_pw_error(&e) || (!pw.is_empty() && !matches!(e, SzError::Io(..) | SzError::FileOpen(..))) => {
                pw = Password::from(flow.next()?.as_str());
            }
            Err(e) => return Err(szerr(e)),
        }
    }
}

pub fn list(path: &Path, ctx: &Ctx) -> Result<Vec<Entry>> {
    let mut flow = PwFlow::new(ctx, &display_name(path));
    let (a, _) = open(path, &mut flow)?;
    Ok(a.files
        .iter()
        .enumerate()
        .map(|(i, f)| Entry { name: names::nfc(&f.name), size: f.size, dir: f.is_directory, encrypted: a.is_file_encrypted(i) })
        .collect())
}

pub fn extract(path: &Path, out: &Out, ctx: &Ctx) -> Result<()> {
    let mut flow = PwFlow::new(ctx, &display_name(path));
    let (archive, mut pw) = open(path, &mut flow)?;
    let targets: Vec<Option<PathBuf>> = archive.files.iter().map(|f| out.target(&names::nfc(&f.name))).collect();
    let encrypted = (0..archive.files.len()).any(|i| archive.is_file_encrypted(i));
    if encrypted && pw.is_empty() {
        pw = Password::from(flow.next()?.as_str());
    }
    loop {
        match decode(path, &archive, &pw, &targets, out, ctx) {
            Ok(()) => {
                if !pw.is_empty() {
                    flow.accepted();
                }
                return Ok(());
            }
            Err(Fail::BadPassword) if encrypted => {
                out.clear()?;
                pw = Password::from(flow.next()?.as_str());
            }
            Err(Fail::BadPassword) => return Err(msg("압축 파일이 손상됐어요")),
            Err(Fail::Other(e)) => return Err(e),
        }
    }
}

enum Fail {
    BadPassword,
    Other(Error),
}

fn decode(path: &Path, archive: &Archive, pw: &Password, targets: &[Option<PathBuf>], out: &Out, ctx: &Ctx) -> std::result::Result<(), Fail> {
    let prog = ctx.prog;
    let files = &archive.files;
    prog.reset(files.iter().zip(targets).filter(|(f, t)| t.is_some() && f.has_stream).map(|(f, _)| f.size).sum());

    // 데이터 없는 항목(폴더·빈 파일)
    for (f, t) in files.iter().zip(targets) {
        let Some(t) = t else { continue };
        if f.is_anti_item {
            continue;
        }
        if f.is_directory {
            out.create_dir(t);
        } else if !f.has_stream {
            match out.create_file(t) {
                Ok(h) => util::set_mtime(&h, mtime(f)),
                Err(e) => out.warn(t, &crate::job::io_msg(&e)),
            }
        }
    }

    let blocks = archive.blocks.len();
    if blocks == 0 {
        return Ok(());
    }
    let threads = util::threads().min(blocks).max(1);
    let per_block_threads = if blocks == 1 { util::threads() as u32 } else { 1 };
    let next = AtomicUsize::new(0);
    let fatal: Mutex<Option<Fail>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..threads {
            let (next, fatal) = (&next, &fatal);
            s.spawn(move || {
                let mut src = match File::open(path) {
                    Ok(f) => f,
                    Err(e) => {
                        *fatal.lock().unwrap() = Some(Fail::Other(e.into()));
                        return;
                    }
                };
                loop {
                    if fatal.lock().unwrap().is_some() {
                        return;
                    }
                    let bi = next.fetch_add(1, Ordering::Relaxed);
                    if bi >= blocks {
                        return;
                    }
                    let mut stop: Option<Error> = None;
                    let dec = BlockDecoder::new(per_block_threads, bi, archive, pw, &mut src);
                    let r = dec.for_each_entries(&mut |entry, reader| {
                        // entry는 archive.files 안을 가리킨다 → 위치로 번호를 구한다
                        let idx = (entry as *const _ as usize - files.as_ptr() as usize) / std::mem::size_of_val(entry);
                        let Some(Some(t)) = targets.get(idx) else { return Ok(true) };
                        if entry.is_directory || entry.is_anti_item {
                            return Ok(true);
                        }
                        let mut h = match out.create_file(t) {
                            Ok(h) => h,
                            Err(e) => {
                                out.warn(t, &crate::job::io_msg(&e));
                                return Ok(true); // 나머지는 라이브러리가 읽고 버린다
                            }
                        };
                        match copy(reader, &mut h, prog, true, Some(entry.size)) {
                            Ok(_) => {
                                util::set_mtime(&h, mtime(entry));
                                Ok(true)
                            }
                            Err(e) => {
                                stop = Some(e);
                                Err(SzError::Other("stop".into()))
                            }
                        }
                    });
                    // 암호가 걸린 블록에서 읽기가 깨지면 거의 항상 암호가 틀린 것이다
                    let fail = match (stop, r) {
                        (Some(Error::Cancelled), _) => Some(Fail::Other(Error::Cancelled)),
                        (Some(Error::Msg(m)), _) if !pw.is_empty() && !is_write_problem(&m) => Some(Fail::BadPassword),
                        (Some(e), _) => Some(Fail::Other(e)),
                        (None, Err(e)) if is_pw_error(&e) => Some(Fail::BadPassword),
                        (None, Err(SzError::ChecksumVerificationFailed)) if !pw.is_empty() => Some(Fail::BadPassword),
                        (None, Err(e)) => Some(Fail::Other(szerr(e))),
                        (None, Ok(_)) => None,
                    };
                    if let Some(f) = fail {
                        let mut g = fatal.lock().unwrap();
                        if g.is_none() {
                            *g = Some(f);
                        }
                        return;
                    }
                }
            });
        }
    });
    match fatal.into_inner().unwrap() {
        Some(f) => Err(f),
        None => Ok(()),
    }
}

fn is_write_problem(m: &str) -> bool {
    m.contains("디스크 공간") || m.contains("권한")
}

fn mtime(f: &sevenz_rust2::ArchiveEntry) -> Option<std::time::SystemTime> {
    if !f.has_last_modified_date {
        return None;
    }
    util::from_filetime(u64::from(f.last_modified_date))
}

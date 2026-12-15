//! ZIP 풀기 — 파일마다 따로 압축돼 있으니 CPU 코어 수만큼 동시에 푼다.
//!
//! zip 크레이트의 중앙 디렉터리(목록)는 스레드끼리 공유하고(Arc), 각 스레드는 위치 기반 읽기로
//! 같은 파일 핸들을 함께 쓴다. LZMA(14)·XZ(95) 방식은 zip 크레이트 대신 lzma-rust2로 직접 푼다.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use zip::ZipArchive;
use zip::extra_fields::ExtraField;
use zip::result::ZipError;

use super::{Entry, Out, copy};
use crate::job::{Ctx, Error, PwFlow, Result, msg};
use crate::{names, util};

/// 여러 스레드가 같이 쓰는 위치 기반 리더 (각자 위치만 따로 가진다)
#[derive(Clone)]
struct PosFile {
    f: Arc<File>,
    pos: u64,
    len: u64,
}

impl Read for PosFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.f.seek_read(buf, self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for PosFile {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let p = match to {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if p < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

fn open(archive: &Path) -> Result<ZipArchive<PosFile>> {
    let f = File::open(archive)?;
    let len = f.metadata()?.len();
    ZipArchive::new(PosFile { f: Arc::new(f), pos: 0, len }).map_err(zerr)
}

fn zerr(e: ZipError) -> Error {
    match e {
        ZipError::InvalidPassword => msg("암호가 틀렸어요"),
        ZipError::UnsupportedArchive(m) if m == ZipError::PASSWORD_REQUIRED => msg("암호가 필요해요"),
        ZipError::UnsupportedArchive(m) => msg(format!("지원하지 않는 ZIP이에요 ({m})")),
        ZipError::CompressionMethodNotSupported(id) => msg(format!("지원하지 않는 압축 방식이에요 ({id})")),
        ZipError::Io(e) => e.into(),
        other => msg(format!("ZIP 파일이 손상됐어요 ({other})")),
    }
}

struct Meta {
    path: Option<PathBuf>,
    is_dir: bool,
    size: u64,
    encrypted: bool,
    method: u16,
    flags: u16,
    crc: u32,
    dos: Option<(u16, u16)>,
}

#[allow(deprecated)] // to_u16: 14·95 같은 "지원 안 하는" 방식 번호를 그대로 보려면 이게 필요하다
fn read_meta(za: &ZipArchive<PosFile>, out: Option<&Out>) -> Result<(Vec<Meta>, Vec<String>)> {
    let n = za.len();
    let mut raw = Vec::with_capacity(n);
    let mut metas = Vec::with_capacity(n);
    for i in 0..n {
        let e = za.by_index_data(i).map_err(zerr)?;
        raw.push((e.name_raw().to_vec(), e.flags().as_u16() & 0x0800 != 0));
        metas.push(Meta {
            path: None,
            is_dir: e.is_dir(),
            size: e.size(),
            encrypted: e.encrypted(),
            method: e.compression().to_u16(),
            flags: e.flags().as_u16(),
            crc: e.crc32(),
            dos: e.last_modified().map(|d| (d.datepart(), d.timepart())),
        });
        // 심볼릭 링크는 풀지 않는다 (폴더 밖을 가리킬 수 있다)
        if e.is_symlink() {
            metas.last_mut().unwrap().is_dir = false;
            metas.last_mut().unwrap().method = u16::MAX;
        }
    }
    let items: Vec<(&[u8], bool)> = raw.iter().map(|(b, u)| (b.as_slice(), *u)).collect();
    let names = names::decode_all(&items);
    if let Some(out) = out {
        for (m, name) in metas.iter_mut().zip(&names) {
            m.path = out.target(name);
        }
    }
    Ok((metas, names))
}

pub fn list(archive: &Path) -> Result<Vec<Entry>> {
    let za = open(archive)?;
    let (metas, names) = read_meta(&za, None)?;
    Ok(metas
        .into_iter()
        .zip(names)
        .map(|(m, name)| Entry { name, size: m.size, dir: m.is_dir, encrypted: m.encrypted })
        .collect())
}

pub fn extract(archive: &Path, out: &Out, ctx: &Ctx) -> Result<()> {
    let mut za = open(archive)?;
    let (metas, _) = read_meta(&za, Some(out))?;
    let prog = ctx.prog;

    let work: Vec<usize> = (0..metas.len())
        .filter(|&i| !metas[i].is_dir && metas[i].method != u16::MAX && metas[i].path.is_some())
        .collect();
    prog.reset(work.iter().map(|&i| metas[i].size).sum());

    // 암호: 암호 걸린 첫 파일로 맞는지 확인
    let mut password: Option<String> = None;
    if let Some(&first) = work.iter().find(|&&i| metas[i].encrypted) {
        let mut flow = PwFlow::new(ctx, &super::display_name(archive));
        loop {
            let pw = flow.next()?;
            match za.by_index_decrypt(first, pw.as_bytes()) {
                Ok(_) => {
                    flow.accepted();
                    password = Some(pw);
                    break;
                }
                Err(ZipError::InvalidPassword) => continue,
                Err(e) => return Err(zerr(e)),
            }
        }
    }

    for m in metas.iter().filter(|m| m.is_dir) {
        if let Some(p) = &m.path {
            out.create_dir(p);
        }
    }

    let next = AtomicUsize::new(0);
    let fatal: Mutex<Option<Error>> = Mutex::new(None);
    let threads = util::threads().min(work.len()).max(1);
    std::thread::scope(|s| {
        for _ in 0..threads {
            let mut za = za.clone();
            let (next, fatal, work, metas, password) = (&next, &fatal, &work, &metas, &password);
            s.spawn(move || {
                loop {
                    if fatal.lock().unwrap().is_some() {
                        return;
                    }
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&i) = work.get(k) else { return };
                    let m = &metas[i];
                    let path = m.path.as_ref().unwrap();
                    match one(&mut za, i, m, path, password.as_deref(), out, prog) {
                        Ok(()) => {}
                        Err(Error::Cancelled) => {
                            *fatal.lock().unwrap() = Some(Error::Cancelled);
                            return;
                        }
                        Err(Error::Msg(e)) => {
                            // 디스크가 가득 차면 더 해 봐야 소용없다
                            if e.contains("디스크 공간") {
                                *fatal.lock().unwrap() = Some(msg(e));
                                return;
                            }
                            out.warn(path, &e);
                        }
                    }
                }
            });
        }
    });
    match fatal.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn one(
    za: &mut ZipArchive<PosFile>,
    i: usize,
    m: &Meta,
    path: &Path,
    password: Option<&str>,
    out: &Out,
    prog: &crate::job::Progress,
) -> Result<()> {
    let mut f = out.create_file(path)?;
    let mut mtime = m.dos.and_then(|(d, t)| util::from_dos(d, t));
    if m.method == 14 || m.method == 95 {
        let mut zf = za.by_index_raw(i).map_err(zerr)?;
        if let Some(t) = extra_mtime(zf.extra_data_fields()) {
            mtime = Some(t);
        }
        if m.encrypted {
            return Err(msg("암호 걸린 LZMA·XZ 항목은 지원하지 않아요"));
        }
        let mut crc = CrcReader { inner: lzma_reader(&mut zf, m)?, h: crc32fast::Hasher::new() };
        copy(&mut crc, &mut f, prog, true, Some(m.size))?;
        if crc.h.finalize() != m.crc {
            return Err(msg("CRC가 맞지 않아요 (손상된 파일)"));
        }
    } else {
        let mut zf = match (m.encrypted, password) {
            (true, Some(pw)) => za.by_index_decrypt(i, pw.as_bytes()),
            _ => za.by_index(i),
        }
        .map_err(zerr)?;
        if let Some(t) = extra_mtime(zf.extra_data_fields()) {
            mtime = Some(t);
        }
        copy(&mut zf, &mut f, prog, true, Some(m.size)).map_err(|e| match e {
            Error::Msg(s) if s.to_ascii_lowercase().contains("checksum") => {
                msg(if m.encrypted { "CRC가 맞지 않아요 (암호가 틀렸거나 손상된 파일)" } else { "CRC가 맞지 않아요 (손상된 파일)" })
            }
            e => e,
        })?;
    }
    util::set_mtime(&f, mtime);
    Ok(())
}

/// 확장 타임스탬프(UTC)나 NTFS 시각이 있으면 DOS 시각(2초 단위, 현지)보다 낫다
fn extra_mtime<'a>(fields: impl Iterator<Item = &'a ExtraField>) -> Option<SystemTime> {
    let mut best = None;
    for f in fields {
        match f {
            ExtraField::Ntfs(n) => return util::from_filetime(n.mtime()),
            ExtraField::ExtendedTimestamp(t) => {
                if let Some(s) = t.mod_time() {
                    best = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s as u64));
                }
            }
            _ => {}
        }
    }
    best
}

fn lzma_reader<'r, R: Read + 'r>(r: R, m: &Meta) -> Result<Box<dyn Read + 'r>> {
    if m.method == 95 {
        return Ok(Box::new(lzma_rust2::XzReader::new(r, true)));
    }
    // LZMA: [버전 2][속성 길이 2][속성 5 = lc/lp/pb 바이트 + 사전 크기 4] + 데이터
    let mut r = r;
    let mut head = [0u8; 9];
    r.read_exact(&mut head)?;
    let props = head[4];
    let dict = u32::from_le_bytes([head[5], head[6], head[7], head[8]]);
    // 일반 플래그 1번 비트: 끝 표시(EOS)가 있음 → 크기 모름으로 푼다
    let size = if m.flags & 0x2 != 0 { u64::MAX } else { m.size };
    let rd = lzma_rust2::LzmaReader::new_with_props(r, size, props, dict, None).map_err(Error::from)?;
    Ok(Box::new(rd))
}

struct CrcReader<R> {
    inner: R,
    h: crc32fast::Hasher,
}

impl<R: Read> Read for CrcReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.h.update(&buf[..n]);
        Ok(n)
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// PB_ZIP_BENCH=<zip 경로> cargo test --release -p pb-zip bench -- --ignored --nocapture
    #[test]
    #[ignore]
    fn decode_speed() {
        let Ok(p) = std::env::var("PB_ZIP_BENCH") else { return };
        let mut za = open(Path::new(&p)).unwrap();
        let mut buf = vec![0u8; 256 * 1024];
        let t = std::time::Instant::now();
        let mut zf = za.by_index(0).unwrap();
        let mut n = 0u64;
        loop {
            let k = zf.read(&mut buf).unwrap();
            if k == 0 {
                break;
            }
            n += k as u64;
        }
        drop(zf);
        println!("zip 크레이트 + PosFile: {:.2}s ({:.0} MB/s)", t.elapsed().as_secs_f64(), n as f64 / 1048576.0 / t.elapsed().as_secs_f64());

        // 날 deflate 데이터를 flate2로 직접
        let mut raw = za.by_index_raw(0).unwrap();
        let mut data = Vec::new();
        raw.read_to_end(&mut data).unwrap();
        drop(raw);
        let t = std::time::Instant::now();
        let mut d = flate2::read::DeflateDecoder::new(&data[..]);
        let mut n = 0u64;
        loop {
            let k = d.read(&mut buf).unwrap();
            if k == 0 {
                break;
            }
            n += k as u64;
        }
        println!("flate2 직접(메모리): {:.2}s ({:.0} MB/s)", t.elapsed().as_secs_f64(), n as f64 / 1048576.0 / t.elapsed().as_secs_f64());
    }
}

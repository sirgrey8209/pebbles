//! TAR와 압축 스트림(gz·bz2·xz·zst·lzma·lz)
//!
//! 스트림은 처음부터 끝까지 한 번만 읽는다. 풀린 앞부분 512바이트가 TAR 헤더면 TAR로, 아니면 파일 하나로 푼다.
//! 진행률은 압축된 쪽(원본 파일)을 얼마나 읽었는지로 센다 — 풀린 전체 크기를 미리 알 수 없어서.

use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;

use super::{Entry, Out, copy};
use crate::job::{Ctx, Progress, Result, msg};
use crate::{names, util};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Codec {
    Gz,
    Bz2,
    Xz,
    Zst,
    Lzma,
    Lzip,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::Gz => "gz",
            Codec::Bz2 => "bz2",
            Codec::Xz => "xz",
            Codec::Zst => "zst",
            Codec::Lzma => "lzma",
            Codec::Lzip => "lz",
        }
    }

    pub fn sniff(h: &[u8], ext: &str) -> Option<Codec> {
        Some(if h.starts_with(&[0x1F, 0x8B]) {
            Codec::Gz
        } else if h.len() >= 4 && h.starts_with(b"BZh") && h[3].is_ascii_digit() {
            Codec::Bz2
        } else if h.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
            Codec::Xz
        } else if h.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            Codec::Zst
        } else if h.starts_with(b"LZIP") {
            Codec::Lzip
        } else if (ext == "lzma" || ext == "tlz") && h.first().is_some_and(|&p| p < 225) {
            Codec::Lzma // .lzma(LZMA-alone)는 매직 넘버가 없다
        } else {
            return None;
        })
    }
}

/// 원본 파일을 읽은 만큼 진행률에 더한다
struct Counting<'a> {
    inner: File,
    prog: &'a Progress,
}

impl Read for Counting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // Interrupted로 끊으면 디코더가 다시 읽으려 해서 끝나지 않는다 → 일반 오류로 끊고, 받는 쪽에서 취소 여부를 본다
        if self.prog.check().is_err() {
            return Err(std::io::Error::other("취소"));
        }
        let n = self.inner.read(buf)?;
        self.prog.add(n as u64);
        Ok(n)
    }
}

fn source<'a>(path: &Path, prog: &'a Progress) -> Result<BufReader<Counting<'a>>> {
    let f = File::open(path)?;
    prog.reset(f.metadata()?.len());
    Ok(BufReader::with_capacity(1 << 20, Counting { inner: f, prog }))
}

fn decoder<'a>(c: Codec, r: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    Ok(match c {
        Codec::Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Codec::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new(r, true)),
        Codec::Zst => Box::new(zstd::stream::read::Decoder::new(r)?),
        Codec::Lzma => Box::new(lzma_rust2::LzmaReader::new_mem_limit(r, u32::MAX, None)?),
        Codec::Lzip => Box::new(lzma_rust2::LzipReader::new(r)),
    })
}

/// 앞부분을 읽어 두고, 그 앞부분 + 나머지를 하나로 이어 준다
fn peek<'a>(mut r: Box<dyn Read + 'a>) -> Result<(Vec<u8>, impl Read + 'a)> {
    let mut head = vec![0u8; 512];
    let mut n = 0;
    while n < head.len() {
        match r.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(stream_err(e)),
        }
    }
    head.truncate(n);
    Ok((head.clone(), Cursor::new(head).chain(r)))
}

fn stream_err(e: std::io::Error) -> crate::job::Error {
    msg(format!("압축을 풀지 못했어요: {}", crate::job::io_msg(&e)))
}

fn is_tar(h: &[u8]) -> bool {
    if h.len() < 512 {
        return false;
    }
    if &h[257..262] == b"ustar" {
        return true;
    }
    // 옛 v7 TAR: 헤더 체크섬(148..156은 공백으로 치고 합)이 맞는지
    let field = std::str::from_utf8(&h[148..156]).unwrap_or("").trim_matches(|c: char| c == ' ' || c == '\0');
    let Ok(want) = u32::from_str_radix(field, 8) else { return false };
    let sum: u32 = h[..512].iter().enumerate().map(|(i, &b)| if (148..156).contains(&i) { 32 } else { b as u32 }).sum();
    sum == want && h[0] != 0
}

pub fn extract(path: &Path, c: Codec, stem: &str, out: &Out, ctx: &Ctx) -> Result<()> {
    extract_inner(path, c, stem, out, ctx).map_err(|e| if ctx.prog.check().is_err() { crate::job::Error::Cancelled } else { e })
}

fn extract_inner(path: &Path, c: Codec, stem: &str, out: &Out, ctx: &Ctx) -> Result<()> {
    let dec = decoder(c, source(path, ctx.prog)?)?;
    let (head, mut rest) = peek(dec)?;
    if is_tar(&head) {
        return extract_tar(rest, out, ctx);
    }
    // 파일 하나: 이름은 압축 파일 이름에서 확장자만 뺀 것
    let target = out.target(stem).ok_or_else(|| msg("이름을 만들 수 없어요"))?;
    let mut f = out.create_file(&target)?;
    copy(&mut rest, &mut f, ctx.prog, false, None).map_err(|e| match e {
        crate::job::Error::Msg(m) => msg(format!("압축을 풀지 못했어요: {m}")),
        e => e,
    })?;
    Ok(())
}

pub fn extract_tar_file(path: &Path, out: &Out, ctx: &Ctx) -> Result<()> {
    extract_tar(source(path, ctx.prog)?, out, ctx).map_err(|e| if ctx.prog.check().is_err() { crate::job::Error::Cancelled } else { e })
}

fn extract_tar(r: impl Read, out: &Out, ctx: &Ctx) -> Result<()> {
    let mut ar = tar::Archive::new(r);
    for e in ar.entries().map_err(stream_err)? {
        ctx.prog.check()?;
        let mut e = e.map_err(stream_err)?;
        let ty = e.header().entry_type();
        let name = names::decode_one(&e.path_bytes());
        let Some(target) = out.target(&name) else { continue };
        if ty.is_dir() {
            out.create_dir(&target);
        } else if ty.is_file() || ty == tar::EntryType::Continuous || ty == tar::EntryType::GNUSparse {
            let size = e.size();
            let mtime = e.header().mtime().ok().map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
            let mut f = match out.create_file(&target) {
                Ok(f) => f,
                Err(err) => {
                    out.warn(&target, &crate::job::io_msg(&err));
                    continue; // 데이터는 다음 항목으로 넘어갈 때 tar가 건너뛴다
                }
            };
            copy(&mut e, &mut f, ctx.prog, false, Some(size)).map_err(|err| match err {
                crate::job::Error::Msg(m) if !m.contains("디스크") => msg(format!("TAR를 읽지 못했어요: {m}")),
                err => err,
            })?;
            util::set_mtime(&f, mtime);
        }
        // 링크·장치 파일 등은 풀지 않는다
    }
    Ok(())
}

// ---------- 목록 ----------

pub fn list(path: &Path, c: Codec, stem: &str, ctx: &Ctx) -> Result<Vec<Entry>> {
    let dec = decoder(c, source(path, ctx.prog)?)?;
    let (head, rest) = peek(dec)?;
    if is_tar(&head) {
        return list_tar(rest);
    }
    Ok(vec![Entry { name: stem.to_string(), size: 0, dir: false, encrypted: false }])
}

pub fn list_tar_file(path: &Path, ctx: &Ctx) -> Result<Vec<Entry>> {
    list_tar(source(path, ctx.prog)?)
}

fn list_tar(r: impl Read) -> Result<Vec<Entry>> {
    let mut ar = tar::Archive::new(r);
    let mut v = Vec::new();
    for e in ar.entries().map_err(stream_err)? {
        let e = e.map_err(stream_err)?;
        let ty = e.header().entry_type();
        if !(ty.is_dir() || ty.is_file()) {
            continue;
        }
        v.push(Entry { name: names::decode_one(&e.path_bytes()), size: e.size(), dir: ty.is_dir(), encrypted: false });
    }
    Ok(v)
}

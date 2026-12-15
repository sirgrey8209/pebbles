//! 상주 프로세스 → 편집기 프로세스로 캡처 이미지를 넘기는 임시 파일.
//!
//! 형식: "CMRAW1\0\0" | width u32 LE | height u32 LE | BGRA u32 LE * (w*h)
//! PNG 인코딩 비용을 피하려고 원본 픽셀을 그대로 쓴다. 편집기가 읽은 뒤 지운다.

use std::io::Read;
#[cfg(windows)]
use std::io::Write;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

#[cfg(windows)]
use windows::Win32::Foundation::RECT;

#[cfg(windows)]
use crate::screen::Dib;
#[cfg(windows)]
use crate::util::*;

const MAGIC: &[u8; 8] = b"CMRAW1\0\0";

#[cfg(windows)]
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("pb-capture")
}

pub fn unix_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Dib의 `r` 영역을 임시 파일로 쓴다.
#[cfg(windows)]
pub fn write_rect(src: &Dib, r: &RECT) -> std::io::Result<PathBuf> {
    let dir = temp_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("cap-{}-{}.raw", std::process::id(), unix_ms()));
    let (w, h) = (rect_w(r), rect_h(r));
    let mut buf = Vec::with_capacity(16 + (w * h * 4) as usize);
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&(w as u32).to_le_bytes());
    buf.extend_from_slice(&(h as u32).to_le_bytes());
    let px = src.pixels();
    for y in r.top..r.bottom {
        let row = &px[(y * src.w + r.left) as usize..(y * src.w + r.right) as usize];
        for p in row {
            buf.extend_from_slice(&p.to_le_bytes());
        }
    }
    std::fs::File::create(&path)?.write_all(&buf)?;
    Ok(path)
}

/// (width, height, BGRA 픽셀)
pub fn read(path: &Path) -> std::io::Result<(u32, u32, Vec<u32>)> {
    let mut buf = Vec::new();
    std::fs::File::open(path)?.read_to_end(&mut buf)?;
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "잘못된 캡처 파일");
    if buf.len() < 16 || &buf[..8] != MAGIC {
        return Err(bad());
    }
    let w = u32::from_le_bytes(buf[8..12].try_into().unwrap());
    let h = u32::from_le_bytes(buf[12..16].try_into().unwrap());
    let n = (w as usize) * (h as usize);
    if buf.len() != 16 + n * 4 {
        return Err(bad());
    }
    let px = buf[16..]
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    Ok((w, h, px))
}

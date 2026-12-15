//! 캡처·녹화 히스토리 (최근 20개, 디스크)
//!
//! `%LOCALAPPDATA%\pebbles\capture\history\<id>\`
//! - `entry.txt`  : 종류 · 원본 위치 · 크기 · 편집 상태(표시 객체, 프레임 편집)
//! - `original.png` : 스크린샷·연 PNG 원본 (녹화·연 MP4는 그 파일을 가리킨다)
//! - `<이름>.gif.mp4` : 연 GIF를 바꾼 영상 (항목과 함께 지워진다)
//! - `thumb.png` : 목록 미리보기
//!
//! 21번째가 생기면 가장 오래된 항목 폴더를 지운다. 녹화 원본 mp4는 지우지 않는다.
//! 편집 상태는 텍스트 한 줄 = 한 항목 (탭 구분, 글자는 \t \n \\ 이스케이프).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use egui::{Color32, pos2};

use super::doc::{Annot, Edits, Frames, Shape};

pub const MAX: usize = 20;
pub const THUMB_W: u32 = 160;
pub const THUMB_H: u32 = 90;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Image,
    Video,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub dir: PathBuf,
    pub kind: Kind,
    /// 스크린샷 = original.png, 녹화 = 원본 mp4
    pub src: PathBuf,
    pub w: u32,
    pub h: u32,
}

impl Entry {
    pub fn thumb_path(&self) -> PathBuf {
        self.dir.join("thumb.png")
    }

    fn file(&self) -> PathBuf {
        self.dir.join("entry.txt")
    }

    /// 목록 표시용 시각 `12-13 15:25:03`
    pub fn time_label(&self) -> String {
        let b = self.id.as_bytes();
        if self.id.len() >= 15 && b[8] == b'-' {
            let s = &self.id;
            format!("{}-{} {}:{}:{}", &s[4..6], &s[6..8], &s[9..11], &s[11..13], &s[13..15])
        } else {
            self.id.clone()
        }
    }
}

pub fn root() -> PathBuf {
    crate::metrics::log_path().with_file_name("history")
}

#[cfg(not(windows))]
fn new_id() -> String {
    let (y, mo, d, h, mi, s, ms) = crate::util::local_parts();
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{ms:03}")
}

#[cfg(windows)]
fn new_id() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

/// 새 항목을 만든다. `src`가 None이면 항목 폴더 안의 파일 (그림 = original.png, 영상 = source.mp4, 따로 쓴다).
pub fn create(kind: Kind, src: Option<&Path>, w: u32, h: u32) -> std::io::Result<Entry> {
    let root = root();
    std::fs::create_dir_all(&root)?;
    let mut id = new_id();
    let mut n = 2;
    while root.join(&id).exists() {
        id = format!("{}-{n}", new_id());
        n += 1;
    }
    let dir = root.join(&id);
    std::fs::create_dir_all(&dir)?;
    let src = match src {
        Some(p) => p.to_path_buf(),
        None => dir.join(match kind {
            Kind::Image => "original.png",
            Kind::Video => "source.mp4",
        }),
    };
    let e = Entry { id, dir, kind, src, w, h };
    write_entry(&e, &[], None)?;
    prune();
    Ok(e)
}

/// 최신순 목록 (넘치는 항목은 지운다)
pub fn list() -> Vec<Entry> {
    let mut v: Vec<Entry> = std::fs::read_dir(root())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|d| read_header(&d.path()))
        .collect();
    v.sort_by(|a, b| b.id.cmp(&a.id));
    v
}

fn prune() {
    for e in list().into_iter().skip(MAX) {
        let _ = std::fs::remove_dir_all(&e.dir);
    }
}

fn read_header(dir: &Path) -> Option<Entry> {
    let text = std::fs::read_to_string(dir.join("entry.txt")).ok()?;
    let (mut kind, mut src, mut size) = (None, None, None);
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f.as_slice() {
            ["kind", "image"] => kind = Some(Kind::Image),
            ["kind", "video"] => kind = Some(Kind::Video),
            ["src", p] => src = Some(PathBuf::from(unescape(p))),
            ["size", w, h] => size = Some((w.parse().ok()?, h.parse().ok()?)),
            _ => {}
        }
    }
    let (w, h) = size?;
    Some(Entry {
        id: dir.file_name()?.to_string_lossy().to_string(),
        dir: dir.to_path_buf(),
        kind: kind?,
        src: src?,
        w,
        h,
    })
}

/// 원본 위치를 바꾼다 (편집 상태가 아직 없을 때만)
pub fn set_src(e: &mut Entry, src: PathBuf) -> std::io::Result<()> {
    e.src = src;
    write_entry(e, &[], None)
}

/// 편집 상태 저장 (전체를 다시 쓴다. 임시 파일에 쓰고 바꿔치기)
pub fn save_state(e: &Entry, annots: &[Annot], edits: &Edits) -> std::io::Result<()> {
    write_entry(e, annots, Some(edits))
}

fn write_entry(e: &Entry, annots: &[Annot], edits: Option<&Edits>) -> std::io::Result<()> {
    let mut s = String::new();
    s += &format!("kind\t{}\n", if e.kind == Kind::Image { "image" } else { "video" });
    s += &format!("src\t{}\n", escape(&e.src.to_string_lossy()));
    s += &format!("size\t{}\t{}\n", e.w, e.h);
    if let Some(ed) = edits {
        s += &format!("speed\t{}\nscale\t{}\n", ed.speed, ed.scale);
        s += &format!("seq\t{}\n", ranges_to_str(&Frames::from_iter(ed.seq.iter().copied()), Some(&ed.seq)));
    }
    for a in annots {
        let [r, g, b, al] = a.color.to_array();
        let head = format!(
            "annot\t{}\t{:02x}{:02x}{:02x}{:02x}\t{}\t{}",
            a.id,
            r,
            g,
            b,
            al,
            a.width,
            ranges_to_str(&a.frames, None)
        );
        let body = match &a.shape {
            Shape::Arrow { a, b } => format!("arrow\t{}\t{}\t{}\t{}", a.x, a.y, b.x, b.y),
            Shape::Line { a, b } => format!("line\t{}\t{}\t{}\t{}", a.x, a.y, b.x, b.y),
            Shape::Ellipse { a, b } => format!("ellipse\t{}\t{}\t{}\t{}", a.x, a.y, b.x, b.y),
            Shape::Rect { a, b } => format!("rect\t{}\t{}\t{}\t{}", a.x, a.y, b.x, b.y),
            Shape::Text { pos, text, size, bg } => {
                format!("text\t{}\t{}\t{}\t{}\t{}", pos.x, pos.y, size, *bg as u8, escape(text))
            }
        };
        s += &format!("{head}\t{body}\n");
    }
    let tmp = e.dir.join("entry.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(s.as_bytes())?;
    }
    std::fs::rename(&tmp, e.file())
}

/// 저장해 둔 편집 상태. 프레임 편집은 녹화만 (없으면 None).
pub fn load_state(e: &Entry) -> (Vec<Annot>, Option<Edits>) {
    let Ok(text) = std::fs::read_to_string(e.file()) else { return (Vec::new(), None) };
    let mut annots = Vec::new();
    let (mut speed, mut scale, mut seq) = (None, None, None);
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f.first().copied() {
            Some("speed") => speed = f.get(1).and_then(|v| v.parse::<f32>().ok()),
            Some("scale") => scale = f.get(1).and_then(|v| v.parse::<f32>().ok()),
            Some("seq") => seq = f.get(1).map(|v| seq_from_str(v)),
            Some("annot") => {
                if let Some(a) = parse_annot(&f) {
                    annots.push(a);
                }
            }
            _ => {}
        }
    }
    let edits = seq.map(|seq| Edits {
        seq,
        speed: speed.unwrap_or(1.0),
        scale: scale.unwrap_or(1.0),
    });
    (annots, edits)
}

fn parse_annot(f: &[&str]) -> Option<Annot> {
    let num = |i: usize| f.get(i).and_then(|v| v.parse::<f32>().ok());
    let id = f.get(1)?.parse().ok()?;
    let c = u32::from_str_radix(f.get(2)?, 16).ok()?;
    let color = Color32::from_rgba_premultiplied((c >> 24) as u8, (c >> 16) as u8, (c >> 8) as u8, c as u8);
    let width = num(3)?;
    let frames = Frames::from_ranges(ranges_from_str(f.get(4)?));
    let p = |i: usize| Some(pos2(num(i)?, num(i + 1)?));
    let shape = match *f.get(5)? {
        "arrow" => Shape::Arrow { a: p(6)?, b: p(8)? },
        "line" => Shape::Line { a: p(6)?, b: p(8)? },
        "ellipse" => Shape::Ellipse { a: p(6)?, b: p(8)? },
        "rect" => Shape::Rect { a: p(6)?, b: p(8)? },
        "text" => Shape::Text {
            pos: p(6)?,
            size: num(8)?,
            bg: f.get(9)? == &"1",
            text: unescape(f.get(10)?),
        },
        _ => return None,
    };
    Some(Annot { id, shape, color, width, frames })
}

/// 구간 목록 `a-b,c,...`. `order`가 있으면 그 순서대로 이어지는 구간으로 쓴다 (프레임 순서를 바꾼 경우).
fn ranges_to_str(f: &Frames, order: Option<&Vec<usize>>) -> String {
    let runs: Vec<(usize, usize)> = match order {
        None => f.ranges().to_vec(),
        Some(seq) => {
            let mut out: Vec<(usize, usize)> = Vec::new();
            for &i in seq {
                match out.last_mut() {
                    Some(r) if r.1 + 1 == i => r.1 = i,
                    _ => out.push((i, i)),
                }
            }
            out
        }
    };
    runs.iter()
        .map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") })
        .collect::<Vec<_>>()
        .join(",")
}

fn ranges_from_str(s: &str) -> Vec<(usize, usize)> {
    s.split(',')
        .filter_map(|p| match p.split_once('-') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => p.parse().ok().map(|a| (a, a)),
        })
        .collect()
}

/// 순서를 지키며 펼친다
fn seq_from_str(s: &str) -> Vec<usize> {
    ranges_from_str(s).into_iter().flat_map(|(a, b)| a..=b).collect()
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ---------- 그림 파일 ----------

/// BGRA(0xAARRGGBB) → PNG (빠른 압축)
pub fn write_png(path: &Path, w: u32, h: u32, px: &[u32]) -> Result<(), String> {
    let mut rgba = Vec::with_capacity(px.len() * 4);
    for p in px {
        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
    }
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&rgba).map_err(|e| e.to_string())
}

/// PNG → (w, h, BGRA). 투명한 부분은 흰 바탕 위에 합친다.
pub fn read_png(path: &Path) -> Result<(u32, u32, Vec<u32>), String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut dec = png::Decoder::new(std::io::BufReader::new(f));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("PNG 크기 오류")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width, info.height);
    let (ch, alpha) = match info.color_type {
        png::ColorType::Rgba => (4, true),
        png::ColorType::Rgb => (3, false),
        png::ColorType::GrayscaleAlpha => (2, true),
        _ => (1, false),
    };
    let px = buf[..info.buffer_size()]
        .chunks_exact(ch)
        .map(|c| {
            let (r, g, b) = if ch >= 3 { (c[0], c[1], c[2]) } else { (c[0], c[0], c[0]) };
            let a = if alpha { c[ch - 1] as u32 } else { 255 };
            // 흰 바탕 위에 합치기
            let over = |v: u8| (v as u32 * a + 255 * (255 - a) + 127) / 255;
            0xFF00_0000 | over(r) << 16 | over(g) << 8 | over(b)
        })
        .collect();
    Ok((w, h, px))
}

/// 미리보기 크기로 줄여 저장
pub fn write_thumb(e: &Entry, w: u32, h: u32, px: &[u32]) -> Result<(), String> {
    let k = (THUMB_W as f32 / w as f32).min(THUMB_H as f32 / h as f32).min(1.0);
    let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    let small = super::export::resize(px, w, h, tw, th);
    write_png(&e.thumb_path(), tw, th, &small)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_roundtrip() {
        let dir = std::env::temp_dir().join(format!("cm-hist-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let e = Entry {
            id: "20261213-152503-123".into(),
            dir: dir.clone(),
            kind: Kind::Video,
            src: PathBuf::from("C:\\x\\rec\ttab.mp4"),
            w: 640,
            h: 360,
        };
        let annots = vec![
            Annot {
                id: 3,
                shape: Shape::Arrow { a: pos2(1.5, 2.0), b: pos2(30.0, 40.25) },
                color: Color32::from_rgb(255, 59, 48),
                width: 6.0,
                frames: Frames::from_iter([1, 2, 3, 9]),
            },
            Annot {
                id: 7,
                shape: Shape::Text { pos: pos2(10.0, 20.0), text: "자막\t탭\\역슬래시".into(), size: 28.0, bg: true },
                color: Color32::WHITE,
                width: 4.0,
                frames: Frames::one(5),
            },
        ];
        let edits = Edits { seq: vec![5, 6, 7, 0, 1, 2, 10], speed: 2.0, scale: 0.5 };
        save_state(&e, &annots, &edits).unwrap();
        let h = read_header(&dir).unwrap();
        assert_eq!(h.src, e.src);
        assert_eq!((h.kind, h.w, h.h), (Kind::Video, 640, 360));
        let (a2, ed2) = load_state(&e);
        assert_eq!(ed2.unwrap(), edits);
        assert_eq!(a2.len(), 2);
        assert_eq!(a2[0].shape, annots[0].shape);
        assert_eq!(a2[0].frames, annots[0].frames);
        assert_eq!(a2[0].color, annots[0].color);
        assert_eq!(a2[1].shape, annots[1].shape);
        assert_eq!(e.time_label(), "12-13 15:25:03");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

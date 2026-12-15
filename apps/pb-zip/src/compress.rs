//! ZIP 만들기 — 모든 코어로 동시에 압축한다
//!
//! 파일을 2MB 조각으로 나눠 조각마다 따로 deflate한다(pigz 방식). 조각 끝을 sync flush로 맞추면
//! 조각들을 그대로 이어 붙인 것이 올바른 deflate 스트림이 되고, CRC는 조각별 값을 합친다.
//! 그래서 작은 파일 여러 개든 큰 파일 하나든 코어 수만큼 빨라진다. 사전을 조각마다 새로 시작해서
//! 압축률 손해는 보통 1% 안쪽이다.
//!
//! - 쓰는 스레드는 하나(이 함수를 부른 스레드). 일꾼은 앞서 나가되 `WINDOW` 조각까지만 → 메모리 상한.
//! - 이미 압축된 형식(jpg·mp4·zip …)은 다시 압축하지 않고 저장만 한다.
//! - 이름은 UTF-8(플래그 11번), 시각은 DOS 시각 + 확장 타임스탬프(UTC). 4GB가 넘으면 ZIP64.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::SystemTime;

use flate2::{Compress, Compression, FlushCompress, Status};

use crate::job::{Ctx, Error, Result, io_msg, msg};
use crate::util;

const CHUNK: u64 = 2 << 20;
const ZIP64_LOCAL: u64 = 0xFFFF_0000;
const U32_MAX: u64 = 0xFFFF_FFFF;

/// 다시 압축해도 거의 안 줄어드는 형식
const STORE_EXT: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "jxl", "mp3", "m4a", "aac", "ogg", "opus", "flac", "wma",
    "mp4", "m4v", "mkv", "mov", "avi", "webm", "wmv", "flv", "zip", "zipx", "7z", "rar", "gz", "tgz", "bz2", "xz", "txz",
    "zst", "lz4", "lz", "lzma", "cab", "jar", "apk", "docx", "xlsx", "pptx", "hwpx", "epub", "woff", "woff2",
];

struct Item {
    abs: PathBuf,
    name: String,
    dir: bool,
    size: u64,
    dos: (u16, u16),
    unix: u32,
    store: bool,
}

struct Job {
    item: usize,
    off: u64,
    len: u64,
    first: bool,
    last: bool,
}

enum Chunk {
    Data { crc: crc32fast::Hasher, data: Vec<u8>, raw_len: u64, stored: bool },
    Fail(String),
}

struct Shared {
    next: usize,
    written: usize,
    results: HashMap<usize, Chunk>,
    abort: bool,
}

pub struct Outcome {
    pub path: PathBuf,
    pub files: u64,
    pub warnings: Vec<String>,
}

/// 압축 결과 파일 기본 이름: 하나면 그 이름, 여러 개면 부모 폴더 이름
pub fn default_output(inputs: &[PathBuf]) -> Result<PathBuf> {
    let first = inputs.first().ok_or_else(|| msg("압축할 파일이 없어요"))?;
    let parent = first.parent().ok_or_else(|| msg("폴더를 알 수 없어요"))?;
    let base = if inputs.len() == 1 {
        let name = first.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match name.rfind('.') {
            Some(i) if i > 0 && first.is_file() => name[..i].to_string(),
            _ => name,
        }
    } else {
        parent
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| first.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "압축".into()))
    };
    let base = if base.is_empty() { "압축".to_string() } else { base };
    Ok(crate::extract::unique(parent.join(format!("{base}.zip")), false))
}

pub fn compress(inputs: &[PathBuf], output: Option<PathBuf>, level: u32, ctx: &Ctx) -> Result<Outcome> {
    let prog = ctx.prog;
    let out_path = match output {
        Some(p) => p,
        None => default_output(inputs)?,
    };
    let dir = out_path.parent().map(Path::to_path_buf).unwrap_or_default();
    crate::extract::clean_stale(&dir);
    let tmp = dir.join(format!(".pb-zip-{}.tmp", std::process::id()));
    let mut warnings = Vec::new();
    let items = walk(inputs, &[&out_path, &tmp], &mut warnings);
    if items.is_empty() {
        return Err(msg("압축할 파일이 없어요"));
    }
    prog.reset(items.iter().map(|i| i.size).sum());

    // 조각 목록
    let mut jobs = Vec::new();
    let mut ranges: Vec<Range<usize>> = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let start = jobs.len();
        if !it.dir {
            let n = it.size.div_ceil(CHUNK).max(1);
            for k in 0..n {
                let off = k * CHUNK;
                jobs.push(Job { item: i, off, len: (it.size - off).min(CHUNK), first: k == 0, last: k == n - 1 });
            }
        }
        ranges.push(start..jobs.len());
    }

    let file = File::create(&tmp).map_err(|e| msg(format!("ZIP 파일을 만들지 못했어요: {}\n{}", tmp.display(), io_msg(&e))))?;
    let shared = Mutex::new(Shared { next: 0, written: 0, results: HashMap::new(), abort: false });
    let cv = Condvar::new();
    let threads = util::threads().min(jobs.len()).max(1);
    let window = threads * 3;

    let r = std::thread::scope(|s| {
        for _ in 0..threads {
            let (shared, cv, jobs, items) = (&shared, &cv, &jobs, &items);
            s.spawn(move || worker(shared, cv, jobs, items, level, window));
        }
        let r = write_all(file, &items, &jobs, &ranges, &shared, &cv, ctx, &mut warnings);
        // 일꾼이 기다리고 있으면 깨워서 끝낸다
        shared.lock().unwrap().abort = true;
        cv.notify_all();
        r
    });
    let files = match r {
        Ok(n) => n,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    let final_path = crate::extract::unique(out_path, false);
    if let Err(e) = std::fs::rename(&tmp, &final_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(msg(format!("ZIP 파일 이름을 바꾸지 못했어요: {}\n{}", final_path.display(), io_msg(&e))));
    }
    Ok(Outcome { path: final_path, files, warnings })
}

// ---------- 파일 목록 ----------

fn walk(inputs: &[PathBuf], exclude: &[&Path], warnings: &mut Vec<String>) -> Vec<Item> {
    let mut items = Vec::new();
    for p in inputs {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        add(p, &name, exclude, &mut items, warnings);
    }
    items
}

fn add(p: &Path, name: &str, exclude: &[&Path], items: &mut Vec<Item>, warnings: &mut Vec<String>) {
    if exclude.iter().any(|x| util::same_path(x, p)) {
        return;
    }
    let meta = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(e) => {
            warnings.push(format!("{name}: {}", io_msg(&e)));
            return;
        }
    };
    let mtime = meta.modified().unwrap_or(SystemTime::now());
    if meta.is_dir() {
        items.push(item(p, format!("{name}/"), true, 0, mtime));
        // 폴더 링크(정션·심볼릭 링크)는 따라가지 않는다 (무한 반복 방지)
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            return;
        }
        let mut children: Vec<_> = match std::fs::read_dir(p) {
            Ok(rd) => rd.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect(),
            Err(e) => {
                warnings.push(format!("{name}: {}", io_msg(&e)));
                return;
            }
        };
        children.sort_by_key(|(n, _)| n.to_lowercase());
        for (n, path) in children {
            add(&path, &format!("{name}/{n}"), exclude, items, warnings);
        }
    } else {
        items.push(item(p, name.to_string(), false, meta.len(), mtime));
    }
}

fn item(p: &Path, name: String, dir: bool, size: u64, mtime: SystemTime) -> Item {
    let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    Item {
        abs: p.to_path_buf(),
        store: STORE_EXT.contains(&ext.as_str()),
        name,
        dir,
        size,
        dos: util::to_dos(mtime),
        unix: util::unix_secs(mtime),
    }
}

// ---------- 일꾼 ----------

fn worker(shared: &Mutex<Shared>, cv: &Condvar, jobs: &[Job], items: &[Item], level: u32, window: usize) {
    let mut comp = Compress::new(Compression::new(level), false);
    loop {
        let j = {
            let mut st = shared.lock().unwrap();
            while !st.abort && st.next < jobs.len() && st.next >= st.written + window {
                st = cv.wait(st).unwrap();
            }
            if st.abort || st.next >= jobs.len() {
                return;
            }
            st.next += 1;
            st.next - 1
        };
        let c = run_job(&jobs[j], items, &mut comp);
        shared.lock().unwrap().results.insert(j, c);
        cv.notify_all();
    }
}

fn run_job(job: &Job, items: &[Item], comp: &mut Compress) -> Chunk {
    let it = &items[job.item];
    let mut raw = Vec::with_capacity(job.len as usize);
    let read = (|| -> std::io::Result<()> {
        let mut f = File::open(&it.abs)?;
        if job.first && job.last {
            // 조각 하나짜리: 크기가 바뀌었어도 지금 있는 그대로 담는다
            f.read_to_end(&mut raw)?;
        } else {
            f.seek(SeekFrom::Start(job.off))?;
            (&mut f).take(job.len).read_to_end(&mut raw)?;
            if raw.len() as u64 != job.len {
                return Err(std::io::Error::other("압축하는 동안 파일이 바뀌었어요"));
            }
        }
        Ok(())
    })();
    if let Err(e) = read {
        return Chunk::Fail(io_msg(&e));
    }
    let mut crc = crc32fast::Hasher::new();
    crc.update(&raw);
    let raw_len = raw.len() as u64;
    if it.store {
        return Chunk::Data { crc, data: raw, raw_len, stored: true };
    }
    let data = deflate(comp, &raw, job.last);
    // 조각 하나짜리인데 오히려 커지면 그냥 저장
    if job.first && job.last && data.len() >= raw.len() {
        return Chunk::Data { crc, data: raw, raw_len, stored: true };
    }
    Chunk::Data { crc, data, raw_len, stored: false }
}

/// 날 deflate. 마지막 조각이 아니면 sync flush로 끝내 다음 조각을 그대로 이어 붙일 수 있게 한다.
fn deflate(c: &mut Compress, input: &[u8], last: bool) -> Vec<u8> {
    c.reset();
    let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
    let mut out = Vec::with_capacity(input.len() / 2 + 1024);
    loop {
        let consumed = c.total_in() as usize;
        if out.capacity() - out.len() < 1024 {
            out.reserve(out.capacity().max(64 * 1024));
        }
        let st = c.compress_vec(&input[consumed..], &mut out, flush).unwrap_or(Status::BufError);
        let all_in = c.total_in() as usize == input.len();
        let room_left = out.len() < out.capacity();
        match st {
            Status::StreamEnd => break,
            _ if !last && all_in && room_left => break,
            Status::BufError if all_in && room_left => break,
            _ => {}
        }
    }
    out
}

// ---------- 쓰기 ----------

struct Cd {
    name: Vec<u8>,
    dir: bool,
    method: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    offset: u64,
    dos: (u16, u16),
    unix: u32,
}

struct Writer {
    w: BufWriter<File>,
    pos: u64,
}

impl Writer {
    fn put(&mut self, b: &[u8]) -> Result<()> {
        self.w.write_all(b).map_err(Error::from)?;
        self.pos += b.len() as u64;
        Ok(())
    }
    fn patch(&mut self, at: u64, b: &[u8]) -> Result<()> {
        self.w.seek(SeekFrom::Start(at))?;
        self.w.write_all(b)?;
        self.w.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }
    fn truncate(&mut self, at: u64) -> Result<()> {
        self.w.flush()?;
        self.w.get_ref().set_len(at)?;
        self.w.seek(SeekFrom::Start(at))?;
        self.pos = at;
        Ok(())
    }
}

fn take(shared: &Mutex<Shared>, cv: &Condvar, j: usize, ctx: &Ctx) -> Result<Chunk> {
    let mut st = shared.lock().unwrap();
    loop {
        ctx.prog.check()?;
        if let Some(c) = st.results.remove(&j) {
            st.written = j + 1;
            drop(st);
            cv.notify_all();
            return Ok(c);
        }
        st = cv.wait_timeout(st, std::time::Duration::from_millis(100)).unwrap().0;
    }
}

#[allow(clippy::too_many_arguments)]
fn write_all(
    file: File,
    items: &[Item],
    jobs: &[Job],
    ranges: &[Range<usize>],
    shared: &Mutex<Shared>,
    cv: &Condvar,
    ctx: &Ctx,
    warnings: &mut Vec<String>,
) -> Result<u64> {
    let mut w = Writer { w: BufWriter::with_capacity(1 << 20, file), pos: 0 };
    let mut cd: Vec<Cd> = Vec::with_capacity(items.len());
    let mut files = 0u64;
    for (i, it) in items.iter().enumerate() {
        let name = it.name.as_bytes().to_vec();
        let offset = w.pos;
        if it.dir {
            w.put(&local_header(&name, 0, it.dos, 0, 0, 0, false, it.unix))?;
            cd.push(Cd { name, dir: true, method: 0, crc: 0, csize: 0, usize: 0, offset, dos: it.dos, unix: it.unix });
            continue;
        }
        let range = ranges[i].clone();
        let single = range.len() == 1;
        let mut crc = crc32fast::Hasher::new();
        let (mut csize, mut usize) = (0u64, 0u64);
        let mut method = 8u16;
        let zip64_local = !single && it.size >= ZIP64_LOCAL;
        let mut failed: Option<String> = None;
        for j in range.clone() {
            let c = take(shared, cv, j, ctx)?;
            if failed.is_some() {
                continue; // 실패한 파일의 남은 조각은 버린다
            }
            let job = &jobs[j];
            match c {
                Chunk::Fail(e) => {
                    if !job.first {
                        w.truncate(offset)?; // 쓰다 만 항목 되돌리기
                    }
                    failed = Some(e);
                }
                Chunk::Data { crc: h, data, raw_len, stored } => {
                    if job.first {
                        method = if stored { 0 } else { 8 };
                        if single {
                            // 크기·CRC를 미리 아니까 헤더를 한 번에 쓴다
                            w.put(&local_header(&name, method, it.dos, h.clone().finalize(), data.len() as u64, raw_len, false, it.unix))?;
                        } else {
                            w.put(&local_header(&name, method, it.dos, 0, 0, 0, zip64_local, it.unix))?;
                        }
                    }
                    crc.combine(&h);
                    csize += data.len() as u64;
                    usize += raw_len;
                    w.put(&data)?;
                    ctx.prog.add(raw_len);
                }
            }
        }
        if let Some(e) = failed {
            warnings.push(format!("{}: {e} (빼고 압축했어요)", it.name));
            continue;
        }
        let crc = crc.finalize();
        if !single {
            // 헤더 자리에 실제 CRC·크기 채우기
            if zip64_local {
                w.patch(offset + 14, &crc.to_le_bytes())?;
                let mut b = Vec::with_capacity(16);
                b.extend_from_slice(&usize.to_le_bytes());
                b.extend_from_slice(&csize.to_le_bytes());
                w.patch(offset + 30 + name.len() as u64 + 4, &b)?;
            } else {
                if csize >= U32_MAX || usize >= U32_MAX {
                    return Err(msg(format!("{}: 파일 크기가 압축 중에 4GB를 넘었어요", it.name)));
                }
                let mut b = Vec::with_capacity(12);
                b.extend_from_slice(&crc.to_le_bytes());
                b.extend_from_slice(&(csize as u32).to_le_bytes());
                b.extend_from_slice(&(usize as u32).to_le_bytes());
                w.patch(offset + 14, &b)?;
            }
        }
        files += 1;
        cd.push(Cd { name, dir: false, method, crc, csize, usize, offset, dos: it.dos, unix: it.unix });
    }

    let cd_start = w.pos;
    for e in &cd {
        w.put(&central_header(e))?;
    }
    let cd_size = w.pos - cd_start;
    let n = cd.len() as u64;
    if n >= 0xFFFF || cd_start >= U32_MAX || cd_size >= U32_MAX {
        let eocd64 = w.pos;
        let mut b = Vec::with_capacity(76);
        b.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
        b.extend_from_slice(&44u64.to_le_bytes());
        b.extend_from_slice(&45u16.to_le_bytes());
        b.extend_from_slice(&45u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&n.to_le_bytes());
        b.extend_from_slice(&n.to_le_bytes());
        b.extend_from_slice(&cd_size.to_le_bytes());
        b.extend_from_slice(&cd_start.to_le_bytes());
        b.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&eocd64.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        w.put(&b)?;
    }
    let mut b = Vec::with_capacity(22);
    b.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&(n.min(0xFFFF) as u16).to_le_bytes());
    b.extend_from_slice(&(n.min(0xFFFF) as u16).to_le_bytes());
    b.extend_from_slice(&(cd_size.min(U32_MAX) as u32).to_le_bytes());
    b.extend_from_slice(&(cd_start.min(U32_MAX) as u32).to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes());
    w.put(&b)?;
    w.w.flush()?;
    Ok(files)
}

fn utf8_flag(name: &[u8]) -> u16 {
    if name.is_ascii() { 0 } else { 0x0800 }
}

fn ext_timestamp(b: &mut Vec<u8>, unix: u32) {
    b.extend_from_slice(&0x5455u16.to_le_bytes());
    b.extend_from_slice(&5u16.to_le_bytes());
    b.push(1); // 수정 시각만
    b.extend_from_slice(&unix.to_le_bytes());
}

#[allow(clippy::too_many_arguments)]
fn local_header(name: &[u8], method: u16, dos: (u16, u16), crc: u32, csize: u64, usize: u64, zip64: bool, unix: u32) -> Vec<u8> {
    let mut extra = Vec::new();
    if zip64 {
        extra.extend_from_slice(&1u16.to_le_bytes());
        extra.extend_from_slice(&16u16.to_le_bytes());
        extra.extend_from_slice(&usize.to_le_bytes());
        extra.extend_from_slice(&csize.to_le_bytes());
    }
    ext_timestamp(&mut extra, unix);
    let mut b = Vec::with_capacity(30 + name.len() + extra.len());
    b.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    b.extend_from_slice(&(if zip64 { 45u16 } else { 20 }).to_le_bytes());
    b.extend_from_slice(&utf8_flag(name).to_le_bytes());
    b.extend_from_slice(&method.to_le_bytes());
    b.extend_from_slice(&dos.1.to_le_bytes());
    b.extend_from_slice(&dos.0.to_le_bytes());
    b.extend_from_slice(&crc.to_le_bytes());
    let (c32, u32_) = if zip64 { (U32_MAX as u32, U32_MAX as u32) } else { (csize as u32, usize as u32) };
    b.extend_from_slice(&c32.to_le_bytes());
    b.extend_from_slice(&u32_.to_le_bytes());
    b.extend_from_slice(&(name.len() as u16).to_le_bytes());
    b.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    b.extend_from_slice(name);
    b.extend_from_slice(&extra);
    b
}

fn central_header(e: &Cd) -> Vec<u8> {
    let mut z64 = Vec::new();
    let u_big = e.usize >= U32_MAX;
    let c_big = e.csize >= U32_MAX;
    let o_big = e.offset >= U32_MAX;
    if u_big {
        z64.extend_from_slice(&e.usize.to_le_bytes());
    }
    if c_big {
        z64.extend_from_slice(&e.csize.to_le_bytes());
    }
    if o_big {
        z64.extend_from_slice(&e.offset.to_le_bytes());
    }
    let mut extra = Vec::new();
    if !z64.is_empty() {
        extra.extend_from_slice(&1u16.to_le_bytes());
        extra.extend_from_slice(&(z64.len() as u16).to_le_bytes());
        extra.extend_from_slice(&z64);
    }
    ext_timestamp(&mut extra, e.unix);
    let need = if z64.is_empty() { 20u16 } else { 45 };
    let mut b = Vec::with_capacity(46 + e.name.len() + extra.len());
    b.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    b.extend_from_slice(&63u16.to_le_bytes()); // 만든 곳: MS-DOS(Windows), 사양 6.3
    b.extend_from_slice(&need.to_le_bytes());
    b.extend_from_slice(&utf8_flag(&e.name).to_le_bytes());
    b.extend_from_slice(&e.method.to_le_bytes());
    b.extend_from_slice(&e.dos.1.to_le_bytes());
    b.extend_from_slice(&e.dos.0.to_le_bytes());
    b.extend_from_slice(&e.crc.to_le_bytes());
    b.extend_from_slice(&(if c_big { U32_MAX } else { e.csize } as u32).to_le_bytes());
    b.extend_from_slice(&(if u_big { U32_MAX } else { e.usize } as u32).to_le_bytes());
    b.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
    b.extend_from_slice(&(extra.len() as u16).to_le_bytes());
    b.extend_from_slice(&0u16.to_le_bytes()); // 주석
    b.extend_from_slice(&0u16.to_le_bytes()); // 디스크
    b.extend_from_slice(&0u16.to_le_bytes()); // 내부 속성
    b.extend_from_slice(&(if e.dir { 0x10u32 } else { 0x20 }).to_le_bytes());
    b.extend_from_slice(&(if o_big { U32_MAX } else { e.offset } as u32).to_le_bytes());
    b.extend_from_slice(&e.name);
    b.extend_from_slice(&extra);
    b
}

#[cfg(test)]
mod bench {
    /// PB_ZIP_BENCH_SRC=<파일> cargo test --release -p pb-zip level_ratio -- --ignored --nocapture
    #[test]
    #[ignore]
    fn level_ratio() {
        let Ok(p) = std::env::var("PB_ZIP_BENCH_SRC") else { return };
        let mut data = vec![0u8; super::CHUNK as usize];
        use std::io::Read;
        std::fs::File::open(p).unwrap().read_exact(&mut data).unwrap();
        for lv in [1, 2, 3, 6, 9] {
            let mut c = flate2::Compress::new(flate2::Compression::new(lv), false);
            let t = std::time::Instant::now();
            let out = super::deflate(&mut c, &data, true);
            println!("수준 {lv}: {:.1}% {:.0} MB/s", out.len() as f64 / data.len() as f64 * 100.0, 2.0 / t.elapsed().as_secs_f64());
        }
    }
}

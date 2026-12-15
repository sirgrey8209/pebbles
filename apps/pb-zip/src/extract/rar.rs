//! RAR 풀기 — 공식 unrar 소스(unrar_sys가 함께 빌드)를 직접 부른다.
//!
//! 라이브러리가 파일을 쓰게 두지 않고 "검사(TEST)" 모드로 돌리면서 콜백으로 받은 데이터를 우리가 쓴다.
//! 그래야 이름 정리·진행률·취소를 다른 형식과 똑같이 처리할 수 있다.
//! 분할 압축(part1, part2 …)은 라이브러리가 다음 파일을 알아서 연다.

use std::ffi::c_int;
use std::fs::File;
use std::io::Write;
use std::path::Path;

use unrar_sys::*;

use super::{Entry, Out, display_name};
use crate::job::{Ctx, Error, Progress, PwFlow, Result, msg};
use crate::{names, util};

enum Fail {
    /// 암호가 필요하거나 틀렸다
    BadPassword,
    Other(Error),
}

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        Fail::Other(e)
    }
}

struct Cb<'a> {
    file: Option<File>,
    prog: &'a Progress,
    password: Option<Vec<u16>>,
    need_pw: bool,
    err: Option<Error>,
    missing_volume: bool,
}

extern "C" fn callback(m: UINT, user: LPARAM, p1: LPARAM, p2: LPARAM) -> c_int {
    let cb = unsafe { &mut *(user as *mut Cb) };
    match m {
        UCM_PROCESSDATA => {
            if cb.prog.check().is_err() {
                cb.err = Some(Error::Cancelled);
                return -1;
            }
            let data = unsafe { std::slice::from_raw_parts(p1 as *const u8, p2 as usize) };
            if let Some(f) = &mut cb.file
                && let Err(e) = f.write_all(data)
            {
                cb.err = Some(e.into());
                return -1;
            }
            cb.prog.add(data.len() as u64);
            1
        }
        UCM_NEEDPASSWORDW => match &cb.password {
            Some(pw) if p2 > 1 => {
                let buf = unsafe { std::slice::from_raw_parts_mut(p1 as *mut u16, p2 as usize) };
                let n = pw.len().min(buf.len() - 1);
                buf[..n].copy_from_slice(&pw[..n]);
                buf[n] = 0;
                1
            }
            _ => {
                cb.need_pw = true;
                -1
            }
        },
        UCM_NEEDPASSWORD => {
            cb.need_pw = cb.password.is_none();
            -1 // 와이드 버전(위)으로만 넘긴다
        }
        UCM_CHANGEVOLUME | UCM_CHANGEVOLUMEW => {
            if p2 == RAR_VOL_ASK {
                cb.missing_volume = true;
                -1
            } else {
                1
            }
        }
        _ => 0,
    }
}

fn wstr(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// 옛 RAR(1.5~4.x)에서 유니코드 표시가 없는 이름은 만든 PC의 코드 페이지 바이트 그대로다
/// (일본어 WinRAR 3.x → Shift-JIS, macOS·Linux rar → UTF-8). unrar는 이걸 지금 PC의 코드 페이지로
/// 읽어 버리고 원래 바이트를 돌려주지 않으므로, 헤더를 직접 훑어 이름 바이트를 얻어 ZIP과 같은 방식으로 판별한다.
/// 분할 압축은 조각(볼륨)마다 따로 훑는다 — unrar가 헤더마다 어느 조각에서 읽었는지 알려 준다.
#[derive(Default)]
struct RawNames {
    /// 조각 경로 → (그 조각에서 시작하는 항목들의 이름 바이트(유니코드 이름이면 None), 코드 페이지, 다음 순번)
    vols: std::collections::HashMap<String, (Vec<Option<Vec<u8>>>, Option<u32>, usize)>,
}

impl RawNames {
    fn name(&mut self, hd: &HeaderDataEx) -> String {
        let wide = names::nfc(&wstr(&hd.filename_w.map(|c| c as u16)));
        let vol = wstr(&hd.archive_name_w.map(|c| c as u16));
        let entry = self.vols.entry(vol.clone()).or_insert_with(|| {
            let raws = rar3_raw_names(Path::new(&vol)).unwrap_or_default();
            let refs: Vec<&[u8]> = raws.iter().flatten().map(Vec::as_slice).collect();
            let cp = names::guess(&refs);
            (raws, cp, 0)
        });
        let i = entry.2;
        entry.2 += 1;
        match entry.0.get(i) {
            Some(Some(raw)) => names::decode_with(entry.1, raw),
            _ => wide,
        }
    }
}

/// RAR 1.5~4.x 헤더에서 파일 이름 바이트만 순서대로. RAR5·헤더 암호·형식 오류면 None.
fn rar3_raw_names(path: &Path) -> Option<Vec<Option<Vec<u8>>>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut sig = [0u8; 7];
    f.read_exact(&mut sig).ok()?;
    if &sig != b"Rar!\x1A\x07\x00" {
        return None;
    }
    let mut out = Vec::new();
    let mut pos = 7u64;
    while pos + 7 <= len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 7];
        f.read_exact(&mut h).ok()?;
        let typ = h[2];
        let flags = u16::from_le_bytes([h[3], h[4]]);
        let size = u16::from_le_bytes([h[5], h[6]]) as u64;
        if size < 7 {
            return None;
        }
        let mut body = vec![0u8; size as usize - 7];
        f.read_exact(&mut body).ok()?;
        let u32_at = |i: usize| body.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64);
        let mut add = 0u64;
        match typ {
            0x73 if flags & 0x0080 != 0 => return None, // 헤더 암호
            0x74 => {
                let name_size = u16::from_le_bytes([*body.get(19)?, *body.get(20)?]) as usize;
                let large = flags & 0x0100 != 0;
                let name_at = if large { 33 } else { 25 };
                add = u32_at(0)? | if large { u32_at(25)? << 32 } else { 0 };
                let name = body.get(name_at..name_at + name_size)?.to_vec();
                // 앞 조각에서 이어지는 항목(SPLIT_BEFORE)은 unrar가 따로 알려 주지 않는다
                if flags & 0x0001 == 0 {
                    out.push(if flags & 0x0200 != 0 { None } else { Some(name) });
                }
            }
            0x7B => break, // 끝
            _ if flags & 0x8000 != 0 => add = u32_at(0)?,
            _ => {}
        }
        pos += size + add;
    }
    Some(out)
}

fn open_error(code: u32) -> Fail {
    match code as c_int {
        ERAR_MISSING_PASSWORD | ERAR_BAD_PASSWORD => Fail::BadPassword,
        ERAR_EOPEN => Fail::Other(msg("RAR 파일을 열 수 없어요")),
        ERAR_NO_MEMORY => Fail::Other(msg("메모리가 부족해요")),
        ERAR_BAD_ARCHIVE | ERAR_UNKNOWN_FORMAT => Fail::Other(msg("RAR 파일이 아니거나 손상됐어요")),
        c => Fail::Other(msg(format!("RAR 파일을 열지 못했어요 (오류 {c})"))),
    }
}

/// 한 번 훑는다. `out`이 없으면 목록만 모은다.
fn pass(path: &Path, out: Option<&Out>, prog: &Progress, pw: Option<&str>, list: &mut Vec<Entry>) -> std::result::Result<(), Fail> {
    let wpath = util::wide(path);
    let mut cb = Cb {
        file: None,
        prog,
        password: pw.map(|p| p.encode_utf16().collect()),
        need_pw: false,
        err: None,
        missing_volume: false,
    };
    let mode = if out.is_some() { RAR_OM_EXTRACT } else { RAR_OM_LIST };
    let mut data = OpenArchiveDataEx::new(wpath.as_ptr() as *const _, mode);
    data.callback = Some(callback);
    data.user_data = &mut cb as *mut Cb as LPARAM;
    let h = unsafe { RAROpenArchiveEx(&mut data) };
    if h.is_null() || data.open_result != 0 {
        if !h.is_null() {
            unsafe { RARCloseArchive(h) };
        }
        return Err(if cb.need_pw { Fail::BadPassword } else { open_error(data.open_result) });
    }
    let encrypted_headers = data.flags & ROADF_ENCHEADERS != 0;
    let r = walk(h, out, &mut cb, encrypted_headers, list);
    unsafe { RARCloseArchive(h) };
    r
}

fn walk(h: *const Handle, out: Option<&Out>, cb: &mut Cb, encrypted_headers: bool, list: &mut Vec<Entry>) -> std::result::Result<(), Fail> {
    let mut hd: Box<HeaderDataEx> = Box::new(unsafe { std::mem::zeroed() });
    let mut raw_names = RawNames::default();
    loop {
        let r = unsafe { RARReadHeaderEx(h, &mut *hd) };
        if r == ERAR_END_ARCHIVE {
            return Ok(());
        }
        if r != ERAR_SUCCESS {
            if cb.missing_volume {
                return Err(Fail::Other(msg("다음 분할 압축 파일이 없어요")));
            }
            return Err(match r {
                ERAR_MISSING_PASSWORD | ERAR_BAD_PASSWORD => Fail::BadPassword,
                ERAR_BAD_DATA if encrypted_headers || cb.need_pw => Fail::BadPassword,
                ERAR_BAD_DATA | ERAR_BAD_ARCHIVE => Fail::Other(msg("RAR 파일이 손상됐어요")),
                c => Fail::Other(msg(format!("RAR 헤더를 읽지 못했어요 (오류 {c})"))),
            });
        }
        let name = raw_names.name(&hd);
        let is_dir = hd.flags & RHDF_DIRECTORY != 0;
        let encrypted = hd.flags & RHDF_ENCRYPTED != 0;
        let size = ((hd.unp_size_high as u64) << 32) | hd.unp_size as u64;
        let target = out.and_then(|o| o.target(&name));

        let Some(out) = out else {
            list.push(Entry { name, size, dir: is_dir, encrypted });
            unsafe { RARProcessFileW(h, RAR_SKIP, std::ptr::null(), std::ptr::null()) };
            continue;
        };
        // 이름이 쓸모없거나, 링크(redir)거나, 폴더면 데이터는 건너뛴다
        let Some(target) = target.filter(|_| hd.redir_type == 0) else {
            unsafe { RARProcessFileW(h, RAR_SKIP, std::ptr::null(), std::ptr::null()) };
            continue;
        };
        if is_dir {
            out.create_dir(&target);
            unsafe { RARProcessFileW(h, RAR_SKIP, std::ptr::null(), std::ptr::null()) };
            continue;
        }
        match out.create_file(&target) {
            Ok(f) => {
                if size >= 1 << 20 {
                    let _ = f.set_len(size);
                }
                cb.file = Some(f);
            }
            Err(e) => {
                out.warn(&target, &crate::job::io_msg(&e));
                unsafe { RARProcessFileW(h, RAR_SKIP, std::ptr::null(), std::ptr::null()) };
                continue;
            }
        }
        // 검사 모드: 풀린 데이터가 콜백(UCM_PROCESSDATA)으로 온다
        let r = unsafe { RARProcessFileW(h, RAR_TEST, std::ptr::null(), std::ptr::null()) };
        let f = cb.file.take();
        if let Some(e) = cb.err.take() {
            return Err(Fail::Other(e));
        }
        if cb.missing_volume {
            return Err(Fail::Other(msg("다음 분할 압축 파일이 없어요")));
        }
        match r {
            ERAR_SUCCESS => {
                if let Some(f) = f {
                    let ft = ((hd.mtime_high as u64) << 32) | hd.mtime_low as u64;
                    util::set_mtime(&f, util::from_filetime(ft));
                }
            }
            ERAR_MISSING_PASSWORD | ERAR_BAD_PASSWORD => return Err(Fail::BadPassword),
            _ if cb.need_pw => return Err(Fail::BadPassword),
            // RAR4 이하는 암호 확인값이 없어서 틀린 암호가 CRC 오류로 드러난다
            ERAR_BAD_DATA if encrypted => return Err(Fail::BadPassword),
            ERAR_BAD_DATA => out.warn(&target, "CRC가 맞지 않아요 (손상된 파일)"),
            ERAR_EREAD => return Err(Fail::Other(msg("RAR 파일을 읽지 못했어요"))),
            c => out.warn(&target, &format!("풀지 못했어요 (오류 {c})")),
        }
    }
}

fn run<T>(path: &Path, ctx: &Ctx, mut f: impl FnMut(Option<&str>) -> std::result::Result<T, Fail>, on_retry: impl Fn() -> Result<()>) -> Result<T> {
    let mut flow = PwFlow::new(ctx, &display_name(path));
    let mut pw: Option<String> = None;
    loop {
        match f(pw.as_deref()) {
            Ok(v) => {
                if pw.is_some() {
                    flow.accepted();
                }
                return Ok(v);
            }
            Err(Fail::BadPassword) => {
                on_retry()?;
                pw = Some(flow.next()?);
            }
            Err(Fail::Other(e)) => return Err(e),
        }
    }
}

pub fn list(path: &Path, ctx: &Ctx) -> Result<Vec<Entry>> {
    run(
        path,
        ctx,
        |pw| {
            let mut v = Vec::new();
            pass(path, None, ctx.prog, pw, &mut v)?;
            Ok(v)
        },
        || Ok(()),
    )
}

pub fn extract(path: &Path, out: &Out, ctx: &Ctx) -> Result<()> {
    run(
        path,
        ctx,
        |pw| {
            // 먼저 목록으로 전체 크기를 알아 둔다 (헤더만 읽어서 빠르다)
            let mut v = Vec::new();
            pass(path, None, ctx.prog, pw, &mut v)?;
            ctx.prog.reset(v.iter().filter(|e| !e.dir).map(|e| e.size).sum());
            pass(path, Some(out), ctx.prog, pw, &mut v)
        },
        || out.clear().map_err(Error::from),
    )
}

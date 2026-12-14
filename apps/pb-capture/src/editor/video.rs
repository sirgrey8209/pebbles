//! 녹화 파일 읽기 (Media Foundation Source Reader)
//!
//! - `build_index`: 압축된 샘플만 훑어 프레임 목록(시각·키프레임)을 만든다. 디코딩하지 않아 빠르다.
//! - `Decoder`: 필요한 프레임만 디코딩한다. 녹화가 0.5초마다 키프레임을 넣으므로
//!   임의 프레임으로 가려면 앞 키프레임으로 이동해 최대 0.5초 분량만 디코딩하면 된다.
//! - `FrameServer`: 디코딩 전용 스레드. UI는 "이 프레임 보여 줘"만 보내고 결과가 오면 그린다.
//!   최근 프레임은 메모리 한도 안에서 캐시한다.
//!
//! 영상 전체를 메모리에 풀지 않는다 (720p 60fps 30초면 6GB가 넘는다 → 성능 최우선 원칙).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_I8;
use windows::core::*;

use crate::metrics;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
/// 디코딩한 프레임 캐시 한도
const CACHE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    /// 표시 시각 (100ns, 녹화 시작 기준)
    pub ts: i64,
    pub key: bool,
}

pub struct Index {
    pub w: u32,
    pub h: u32,
    pub frames: Vec<FrameMeta>,
    /// 파일 전체 길이 (100ns). 소리가 영상보다 길 수 있다.
    pub duration: i64,
    pub has_audio: bool,
}

impl Index {
    /// 프레임이 화면에 머무는 시간 (100ns). 마지막 프레임은 파일 끝까지.
    pub fn dur(&self, i: usize) -> i64 {
        let n = self.frames.len();
        let end = if i + 1 < n {
            self.frames[i + 1].ts
        } else {
            self.duration.max(self.frames[i].ts + 166_667)
        };
        (end - self.frames[i].ts).max(1)
    }

    /// 시각에 가장 가까운 프레임
    pub fn nearest(&self, ts: i64) -> usize {
        match self.frames.binary_search_by_key(&ts, |f| f.ts) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) if i >= self.frames.len() => self.frames.len() - 1,
            Err(i) => {
                if ts - self.frames[i - 1].ts <= self.frames[i].ts - ts {
                    i - 1
                } else {
                    i
                }
            }
        }
    }

    pub fn key_before(&self, i: usize) -> usize {
        let i = i.min(self.frames.len().saturating_sub(1));
        (0..=i).rev().find(|&k| self.frames[k].key).unwrap_or(0)
    }
}

fn pv_i64(v: i64) -> PROPVARIANT {
    let mut p = PROPVARIANT::default();
    unsafe {
        (*p.Anonymous.Anonymous).vt = VT_I8;
        (*p.Anonymous.Anonymous).Anonymous.hVal = v;
    }
    p
}

fn open_reader(path: &Path, processing: bool) -> Result<IMFSourceReader> {
    crate::recorder::mf_startup();
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        if processing {
            // RGB32로 받기 위해 색 변환을 켠다
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        }
        MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)
    }
}

/// 화면에 보일 크기 (디코더 출력은 16의 배수로 커질 수 있다)
fn display_size(t: &IMFMediaType) -> Result<(u32, u32)> {
    unsafe {
        let mut area = [0u8; 16];
        if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok() {
            let cx = i32::from_le_bytes(area[8..12].try_into().unwrap());
            let cy = i32::from_le_bytes(area[12..16].try_into().unwrap());
            if cx > 0 && cy > 0 {
                return Ok((cx as u32, cy as u32));
            }
        }
        let v = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
        Ok(((v >> 32) as u32, v as u32))
    }
}

/// 영상 크기만 빨리 알아낸다 (편집기 창 크기용)
pub fn probe_size(path: &Path) -> Result<(u32, u32)> {
    let r = open_reader(path, false)?;
    unsafe { display_size(&r.GetNativeMediaType(VIDEO, 0)?) }
}

pub fn build_index(path: &Path) -> Result<Index> {
    let r = open_reader(path, false)?;
    unsafe {
        let (w, h) = display_size(&r.GetNativeMediaType(VIDEO, 0)?)?;
        let has_audio = r.GetNativeMediaType(AUDIO, 0).is_ok();
        let duration = r
            .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
            .map(|p| p.Anonymous.Anonymous.Anonymous.hVal)
            .unwrap_or(0);
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        r.SetStreamSelection(VIDEO, true)?;
        let mut frames = Vec::new();
        loop {
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            r.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
            if let Some(s) = sample {
                let key = s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                frames.push(FrameMeta { ts, key });
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        if frames.is_empty() {
            return Err(Error::new(windows::Win32::Foundation::E_FAIL, "영상 프레임이 없어요"));
        }
        // 컨테이너 순서 = 디코딩 순서. B-프레임이 없으면 표시 순서와 같지만, 안전하게 정렬
        frames.sort_by_key(|f| f.ts);
        frames[0].key = true;
        Ok(Index {
            w,
            h,
            frames,
            duration,
            has_audio,
        })
    }
}

/// 소리 전체를 48kHz 스테레오 16비트로 읽는다 (내보내기용). 0번 샘플 = 녹화 시작.
pub fn read_audio(path: &Path) -> Result<Vec<i16>> {
    let r = open_reader(path, false)?;
    unsafe {
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        r.SetStreamSelection(AUDIO, true)?;
        r.SetCurrentMediaType(AUDIO, None, &crate::recorder::pcm_type()?)?;
        let mut out: Vec<i16> = Vec::new();
        let ch = crate::audio::CHANNELS as usize;
        loop {
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            r.ReadSample(AUDIO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
            if let Some(s) = sample {
                // 시각에 맞춰 놓는다 (앞이 비면 무음)
                let at = crate::audio::hns_to_samples(ts).max(0) as usize * ch;
                if at > out.len() {
                    out.resize(at, 0);
                }
                let buf = s.ConvertToContiguousBuffer()?;
                let mut p: *mut u8 = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut p, None, Some(&mut len))?;
                let pcm = std::slice::from_raw_parts(p as *const i16, len as usize / 2);
                out.extend_from_slice(pcm);
                buf.Unlock()?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        Ok(out)
    }
}

/// 프레임 디코더. 내부 위치를 기억해서 앞으로 가는 요청은 이어서 디코딩한다.
pub struct Decoder {
    reader: IMFSourceReader,
    index: Arc<Index>,
    out_w: u32,
    out_h: u32,
    stride: i32,
    /// 다음 ReadSample이 돌려줄 것으로 기대하는 프레임 (모르면 None)
    pub next: Option<usize>,
}

// SAFETY: Source Reader는 free-threaded이고, Decoder는 한 스레드에서만 쓴다.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn open(path: &Path, index: Arc<Index>) -> Result<Decoder> {
        let reader = open_reader(path, true)?;
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            reader.SetCurrentMediaType(VIDEO, None, &t)?;
        }
        let mut d = Decoder {
            reader,
            index,
            out_w: 0,
            out_h: 0,
            stride: 0,
            next: Some(0),
        };
        d.refresh_type()?;
        Ok(d)
    }

    fn refresh_type(&mut self) -> Result<()> {
        unsafe {
            let t = self.reader.GetCurrentMediaType(VIDEO)?;
            let v = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
            self.out_w = (v >> 32) as u32;
            self.out_h = v as u32;
            self.stride = t
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|s| s as i32)
                .unwrap_or(self.out_w as i32 * 4);
        }
        Ok(())
    }

    pub fn seek_to(&mut self, i: usize) -> Result<()> {
        let k = self.index.key_before(i);
        unsafe {
            self.reader.SetCurrentPosition(&GUID::zeroed(), &pv_i64(self.index.frames[k].ts))?;
        }
        self.next = None;
        Ok(())
    }

    /// 다음 프레임을 디코딩한다. 끝이면 None.
    pub fn read_next(&mut self) -> Result<Option<(usize, Vec<u32>)>> {
        loop {
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            unsafe {
                self.reader
                    .ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.refresh_type()?;
            }
            if let Some(s) = sample {
                let i = self.index.nearest(ts);
                let px = self.copy_pixels(&s)?;
                self.next = Some(i + 1);
                return Ok(Some((i, px)));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                self.next = None;
                return Ok(None);
            }
        }
    }

    fn copy_pixels(&self, s: &IMFSample) -> Result<Vec<u32>> {
        let (w, h) = (self.index.w.min(self.out_w) as usize, self.index.h.min(self.out_h) as usize);
        let mut out = vec![0u32; self.index.w as usize * self.index.h as usize];
        unsafe {
            let buf = s.ConvertToContiguousBuffer()?;
            let (p, pitch, locked2d) = match buf.cast::<IMF2DBuffer>() {
                Ok(b2) => {
                    let mut p: *mut u8 = std::ptr::null_mut();
                    let mut pitch = 0i32;
                    b2.Lock2D(&mut p, &mut pitch)?;
                    (p, pitch, Some(b2))
                }
                Err(_) => {
                    let mut p: *mut u8 = std::ptr::null_mut();
                    buf.Lock(&mut p, None, None)?;
                    // 음수 stride = 아래에서 위로 저장됨 → 마지막 줄부터
                    let p = if self.stride < 0 {
                        p.offset((-self.stride) as isize * (self.out_h as isize - 1))
                    } else {
                        p
                    };
                    (p, self.stride, None)
                }
            };
            let iw = self.index.w as usize;
            for y in 0..h {
                let row = p.offset(pitch as isize * y as isize) as *const u32;
                let src = std::slice::from_raw_parts(row, w);
                let dst = &mut out[y * iw..y * iw + w];
                for (d, s) in dst.iter_mut().zip(src) {
                    *d = s | 0xFF00_0000;
                }
            }
            match locked2d {
                Some(b2) => b2.Unlock2D()?,
                None => buf.Unlock()?,
            }
        }
        Ok(out)
    }
}

pub enum Msg {
    Index(Arc<Index>),
    Frame(usize, Arc<Vec<u32>>),
    Error(String),
}

/// 디코딩 스레드. 편집기 창을 만들기 전에 시작해서 창 초기화와 동시에 첫 프레임을 준비한다.
pub struct FrameServer {
    req: Sender<usize>,
    pub rx: Receiver<Msg>,
    ctx: Arc<OnceLock<egui::Context>>,
}

impl FrameServer {
    pub fn spawn(path: PathBuf) -> FrameServer {
        let (req_tx, req_rx) = channel::<usize>();
        let (tx, rx) = channel::<Msg>();
        let ctx_slot: Arc<OnceLock<egui::Context>> = Arc::new(OnceLock::new());
        let ctx = Repaint(ctx_slot.clone());
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            if let Err(e) = serve(&path, &req_rx, &tx, &ctx) {
                metrics::log(&format!("editor 디코더 오류: {e}"));
                let _ = tx.send(Msg::Error(e.to_string()));
                ctx.request_repaint();
            }
        });
        FrameServer {
            req: req_tx,
            rx,
            ctx: ctx_slot,
        }
    }

    /// 창이 생기면 연결 (결과가 오면 다시 그리게)
    pub fn set_ctx(&self, ctx: &egui::Context) {
        let _ = self.ctx.set(ctx.clone());
    }

    pub fn request(&self, i: usize) {
        let _ = self.req.send(i);
    }
}

/// 창이 아직 없을 수 있는 다시 그리기 요청
struct Repaint(Arc<OnceLock<egui::Context>>);

impl Repaint {
    fn request_repaint(&self) {
        if let Some(c) = self.0.get() {
            c.request_repaint();
        }
    }
}

fn serve(path: &Path, req: &Receiver<usize>, tx: &Sender<Msg>, ctx: &Repaint) -> Result<()> {
    let t = std::time::Instant::now();
    let index = Arc::new(build_index(path)?);
    metrics::log(&format!(
        "editor index: {} frames ({} key), {:.2}s, audio {}, {:.1}ms",
        index.frames.len(),
        index.frames.iter().filter(|f| f.key).count(),
        index.duration as f64 / 1e7,
        index.has_audio,
        metrics::ms(t)
    ));
    let _ = tx.send(Msg::Index(index.clone()));
    let mut dec = Decoder::open(path, index.clone())?;
    let frame_bytes = index.w as usize * index.h as usize * 4;
    let cap = (CACHE_BYTES / frame_bytes.max(1)).clamp(4, 64);
    let mut cache: VecDeque<(usize, Arc<Vec<u32>>)> = VecDeque::with_capacity(cap);
    let mut first = true;

    let mut want = 0usize;
    loop {
        if !first {
            want = match req.recv() {
                Ok(i) => i,
                Err(_) => return Ok(()), // 편집기가 닫힘
            };
        }
        while let Ok(i) = req.try_recv() {
            want = i;
        }
        let want_i = want.min(index.frames.len() - 1);
        let t = std::time::Instant::now();

        if let Some(pos) = cache.iter().position(|(i, _)| *i == want_i) {
            let e = cache.remove(pos).unwrap();
            let _ = tx.send(Msg::Frame(e.0, e.1.clone()));
            cache.push_back(e);
        } else {
            // 앞으로 조금만 가면 이어서 디코딩, 아니면 앞 키프레임으로 이동
            let near = dec
                .next
                .is_some_and(|n| n <= want_i && index.key_before(want_i) <= n);
            if !near {
                dec.seek_to(want_i)?;
            }
            let mut decoded = 0;
            let mut got = None;
            while let Some((i, px)) = dec.read_next()? {
                decoded += 1;
                let px = Arc::new(px);
                if cache.len() >= cap {
                    cache.pop_front();
                }
                cache.push_back((i, px.clone()));
                if i >= want_i {
                    got = Some((i, px));
                    break;
                }
            }
            if let Some((i, px)) = got {
                let _ = tx.send(Msg::Frame(i, px));
            }
            if first || decoded > 8 {
                metrics::log(&format!(
                    "editor decode frame {want_i}: {decoded} decoded, {:.1}ms{}",
                    metrics::ms(t),
                    if near { "" } else { " (seek)" }
                ));
            }
        }
        first = false;
        ctx.request_repaint();
    }
}

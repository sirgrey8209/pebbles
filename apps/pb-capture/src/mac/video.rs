//! 녹화 파일 읽기 — macOS용 `editor::video` (Windows는 `src/editor/video.rs`, Media Foundation Source Reader)
//!
//! AVAssetReader로 Windows와 같은 일을 한다. 편집기 쪽 코드는 그대로 쓴다.
//! - `build_index`: 압축된 샘플만 훑어 프레임 목록(시각·키프레임)을 만든다 (디코딩 없음).
//! - `Decoder`: 필요한 프레임만 BGRA로 디코딩한다. 녹화가 0.5초마다 키프레임을 넣으므로
//!   임의 프레임은 앞 키프레임부터 읽기를 새로 시작해 최대 0.5초 분량만 디코딩한다.
//!   (AVAssetReader는 한 번 시작하면 위치를 못 바꾸므로, 이동할 때마다 시작 시각을 정해 새로 만든다)
//! - `FrameServer`: 디코딩 전용 스레드 + 최근 프레임 캐시. Windows와 같은 코드.
//!
//! 시각은 Windows와 같은 100ns 단위 (0 = 녹화 시작).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};

use objc2::rc::Retained;
use objc2_av_foundation::{
    AVAsset, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVAssetTrack, AVMediaTypeAudio, AVMediaTypeVideo,
    AVURLAsset,
};
use objc2_core_media::{CMSampleBuffer, CMTimeRange};
use objc2_foundation::{NSDictionary, NSString};

use crate::mac::av::{self, err_text};
use crate::metrics;

type Result<T> = std::result::Result<T, String>;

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
        let end = if i + 1 < n { self.frames[i + 1].ts } else { self.duration.max(self.frames[i].ts + 166_667) };
        (end - self.frames[i].ts).max(1)
    }

    /// 시각에 가장 가까운 프레임
    pub fn nearest(&self, ts: i64) -> usize {
        match self.frames.binary_search_by_key(&ts, |f| f.ts) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) if i >= self.frames.len() => self.frames.len() - 1,
            Err(i) => {
                if ts - self.frames[i - 1].ts <= self.frames[i].ts - ts { i - 1 } else { i }
            }
        }
    }

    pub fn key_before(&self, i: usize) -> usize {
        let i = i.min(self.frames.len().saturating_sub(1));
        (0..=i).rev().find(|&k| self.frames[k].key).unwrap_or(0)
    }
}

// ---------- AVFoundation ----------

fn open_asset(path: &Path) -> Result<Retained<AVURLAsset>> {
    if !path.exists() {
        return Err(format!("파일이 없어요: {}", path.display()));
    }
    Ok(unsafe { AVURLAsset::URLAssetWithURL_options(&av::file_url(path), None) })
}

/// 첫 영상(또는 소리) 트랙. 로컬 파일이라 동기 API로 충분하다.
#[allow(deprecated)]
fn first_track(asset: &AVAsset, video: bool) -> Option<Retained<AVAssetTrack>> {
    let kind = if video { unsafe { AVMediaTypeVideo } } else { unsafe { AVMediaTypeAudio } }?;
    unsafe { asset.tracksWithMediaType(kind) }.firstObject()
}

fn video_track(asset: &AVAsset) -> Result<Retained<AVAssetTrack>> {
    first_track(asset, true).ok_or_else(|| "영상 트랙이 없어요".to_string())
}

/// 트랙 하나를 읽는 리더. `from`: 이 시각(100ns)부터 읽는다.
fn reader(
    asset: &AVAsset,
    track: &AVAssetTrack,
    settings: Option<&NSDictionary<NSString, objc2::runtime::AnyObject>>,
    from: Option<i64>,
) -> Result<(Retained<AVAssetReader>, Retained<AVAssetReaderTrackOutput>)> {
    unsafe {
        let r = AVAssetReader::assetReaderWithAsset_error(asset).map_err(|e| format!("파일을 읽지 못했어요: {}", err_text(Some(&e))))?;
        let out = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(track, settings);
        out.setAlwaysCopiesSampleData(false);
        if !r.canAddOutput(&out) {
            return Err("이 파일 형식은 읽을 수 없어요".into());
        }
        r.addOutput(&out);
        if let Some(t) = from {
            r.setTimeRange(CMTimeRange { start: av::cm(t.max(0)), duration: av::cm_infinity() });
        }
        if !r.startReading() {
            return Err(format!("읽기를 시작하지 못했어요: {}", err_text(r.error().as_deref())));
        }
        Ok((r, out))
    }
}

/// 다음 샘플. 끝이면 None, 읽다 실패하면 오류.
fn next_sample(r: &AVAssetReader, out: &AVAssetReaderTrackOutput) -> Result<Option<Retained<CMSampleBuffer>>> {
    match unsafe { out.copyNextSampleBuffer() } {
        Some(s) => Ok(Some(s)),
        None => {
            if unsafe { r.status() } == AVAssetReaderStatus::Failed {
                Err(format!("읽다가 실패했어요: {}", err_text(unsafe { r.error() }.as_deref())))
            } else {
                Ok(None)
            }
        }
    }
}

fn track_size(track: &AVAssetTrack) -> Result<(u32, u32)> {
    let s = unsafe { track.naturalSize() };
    let (w, h) = (s.width.round() as u32, s.height.round() as u32);
    if w == 0 || h == 0 {
        return Err("영상 크기를 알 수 없어요".into());
    }
    Ok((w, h))
}

/// 영상 크기만 빨리 알아낸다 (편집기 창 크기용)
pub fn probe_size(path: &Path) -> Result<(u32, u32)> {
    let asset = open_asset(path)?;
    let track = video_track(&asset)?;
    track_size(&track)
}

pub fn build_index(path: &Path) -> Result<Index> {
    let asset = open_asset(path)?;
    let track = video_track(&asset)?;
    let (w, h) = track_size(&track)?;
    let has_audio = first_track(&asset, false).is_some();
    let duration = av::hns(unsafe { asset.duration() });
    let to_track = segment_map(&track);
    // 출력 설정 없음 = 압축된 그대로 (디코딩하지 않음)
    let (r, out) = reader(&asset, &track, None, None)?;
    let mut frames = Vec::new();
    while let Some(s) = next_sample(&r, &out)? {
        if unsafe { av::CMSampleBufferGetNumSamples(&s) } <= 0 {
            continue;
        }
        let ts = to_track(av::hns(unsafe { av::CMSampleBufferGetPresentationTimeStamp(&s) }));
        frames.push(FrameMeta { ts, key: av::is_sync(&s) });
    }
    if frames.is_empty() {
        return Err("영상 프레임이 없어요".into());
    }
    // 컨테이너 순서 = 디코딩 순서. B-프레임이 없으면 표시 순서와 같지만, 안전하게 정렬
    frames.sort_by_key(|f| f.ts);
    frames[0].key = true;
    let duration = duration.max(frames_end(&frames));
    Ok(Index { w, h, frames, duration, has_audio })
}

/// 압축 샘플 시각(미디어 시각) → 트랙 시각.
/// 인코더가 시각을 몇 프레임 밀어 두고 편집 목록으로 되돌리는 경우가 있어서 (H.264 구성 시각 오프셋),
/// 압축된 그대로 읽은 시각은 디코딩한 시각과 다를 수 있다. 디코더는 트랙 시각을 주므로 그쪽에 맞춘다.
fn segment_map(track: &AVAssetTrack) -> impl Fn(i64) -> i64 {
    // (미디어 시작, 미디어 끝, 트랙 시작)
    let segs: Vec<(i64, i64, i64)> = unsafe { track.segments() }
        .iter()
        .filter(|s| !unsafe { s.isEmpty() })
        .map(|s| {
            let m = unsafe { s.timeMapping() };
            let a = av::hns(m.source.start);
            (a, a + av::hns(m.source.duration), av::hns(m.target.start))
        })
        .collect();
    move |t| match segs.iter().find(|(a, b, _)| *a <= t && t < *b).or_else(|| segs.iter().rev().find(|(a, _, _)| *a <= t)).or(segs.first()) {
        Some((a, _, target)) => t - a + target,
        None => t,
    }
}

/// 파일 길이를 못 읽었을 때를 위한 최소 길이 (마지막 프레임 시각)
fn frames_end(frames: &[FrameMeta]) -> i64 {
    frames.last().map_or(0, |f| f.ts)
}

/// 소리 전체를 48kHz 스테레오 16비트로 읽는다 (내보내기용). 0번 샘플 = 녹화 시작.
pub fn read_audio(path: &Path) -> Result<Vec<i16>> {
    let asset = open_asset(path)?;
    let track = first_track(&asset, false).ok_or("소리 트랙이 없어요")?;
    let (r, out) = reader(&asset, &track, Some(&av::pcm_settings()), None)?;
    let ch = crate::audio::CHANNELS as usize;
    let mut pcm: Vec<i16> = Vec::new();
    while let Some(s) = next_sample(&r, &out)? {
        let bb = unsafe { av::CMSampleBufferGetDataBuffer(&s) };
        if bb.is_null() {
            continue;
        }
        // 시각에 맞춰 놓는다 (앞이 비면 무음)
        let ts = av::hns(unsafe { av::CMSampleBufferGetPresentationTimeStamp(&s) });
        let at = crate::audio::hns_to_samples(ts).max(0) as usize * ch;
        if at > pcm.len() {
            pcm.resize(at, 0);
        }
        let len = unsafe { av::CMBlockBufferGetDataLength(bb) } / 2;
        let start = pcm.len();
        pcm.resize(start + len, 0);
        let rc = unsafe { av::CMBlockBufferCopyDataBytes(bb, 0, len * 2, pcm[start..].as_mut_ptr().cast()) };
        if rc != 0 {
            return Err(format!("소리 데이터를 읽지 못했어요 ({rc})"));
        }
    }
    Ok(pcm)
}

/// 프레임 디코더. 내부 위치를 기억해서 앞으로 가는 요청은 이어서 디코딩한다.
pub struct Decoder {
    asset: Retained<AVURLAsset>,
    track: Retained<AVAssetTrack>,
    reader: Retained<AVAssetReader>,
    out: Retained<AVAssetReaderTrackOutput>,
    index: Arc<Index>,
    /// 다음 read_next가 돌려줄 것으로 기대하는 프레임 (모르면 None)
    pub next: Option<usize>,
}

// SAFETY: AVAsset·AVAssetReader는 스레드를 가리지 않고, Decoder는 한 번에 한 스레드에서만 쓴다.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn open(path: &Path, index: Arc<Index>) -> Result<Decoder> {
        let asset = open_asset(path)?;
        let track = video_track(&asset)?;
        let (reader, out) = reader(&asset, &track, Some(&av::bgra_settings(None)), None)?;
        Ok(Decoder { asset, track, reader, out, index, next: Some(0) })
    }

    pub fn seek_to(&mut self, i: usize) -> Result<()> {
        let k = self.index.key_before(i);
        unsafe { self.reader.cancelReading() };
        let (reader, out) = reader(&self.asset, &self.track, Some(&av::bgra_settings(None)), Some(self.index.frames[k].ts))?;
        self.reader = reader;
        self.out = out;
        self.next = None;
        Ok(())
    }

    /// 다음 프레임을 디코딩한다. 끝이면 None.
    pub fn read_next(&mut self) -> Result<Option<(usize, Vec<u32>)>> {
        loop {
            let Some(s) = next_sample(&self.reader, &self.out)? else {
                self.next = None;
                return Ok(None);
            };
            let pb = unsafe { av::CMSampleBufferGetImageBuffer(&s) };
            if pb.is_null() {
                continue;
            }
            let ts = av::hns(unsafe { av::CMSampleBufferGetPresentationTimeStamp(&s) });
            let i = self.index.nearest(ts);
            let px = self.copy_pixels(pb)?;
            self.next = Some(i + 1);
            return Ok(Some((i, px)));
        }
    }

    fn copy_pixels(&self, pb: *mut std::ffi::c_void) -> Result<Vec<u32>> {
        let iw = self.index.w as usize;
        let mut out = vec![0u32; iw * self.index.h as usize];
        unsafe {
            // 1 = kCVPixelBufferLock_ReadOnly
            if av::CVPixelBufferLockBaseAddress(pb, 1) != 0 {
                return Err("프레임을 읽지 못했어요".into());
            }
            let base = av::CVPixelBufferGetBaseAddress(pb);
            let pitch = av::CVPixelBufferGetBytesPerRow(pb);
            let w = av::CVPixelBufferGetWidth(pb).min(iw);
            let h = av::CVPixelBufferGetHeight(pb).min(self.index.h as usize);
            if !base.is_null() {
                for y in 0..h {
                    let src = std::slice::from_raw_parts(base.add(pitch * y) as *const u32, w);
                    for (d, s) in out[y * iw..y * iw + w].iter_mut().zip(src) {
                        *d = s | 0xFF00_0000;
                    }
                }
            }
            av::CVPixelBufferUnlockBaseAddress(pb, 1);
        }
        Ok(out)
    }
}

pub enum Msg {
    Index(Arc<Index>),
    Frame(usize, Arc<Vec<u32>>),
    Error(String),
}

// ---------- 디코딩 스레드 (Windows `editor/video.rs`와 같은 코드) ----------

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
            if let Err(e) = serve(&path, &req_rx, &tx, &ctx) {
                metrics::log(&format!("editor 디코더 오류: {e}"));
                let _ = tx.send(Msg::Error(e));
                ctx.request_repaint();
            }
        });
        FrameServer { req: req_tx, rx, ctx: ctx_slot }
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
            let near = dec.next.is_some_and(|n| n <= want_i && index.key_before(want_i) <= n);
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

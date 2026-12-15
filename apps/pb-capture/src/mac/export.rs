//! 내보내기 (MP4 / GIF) — macOS용 `editor::export` (Windows는 `src/editor/export.rs`, Media Foundation)
//!
//! 순서·속도·크기·표시 객체 처리와 GIF는 Windows와 같은 코드다. MP4 쓰기만 AVAssetWriter로 바꿨다.
//! - 남긴 프레임을 편집기 목록 순서대로 (삭제한 프레임의 시간은 빠지고, 옮긴 프레임은 자기 표시 시간을 그대로 가진다).
//! - 속도: 프레임 표시 시간을 나눈다. 속도를 바꾸면 소리는 넣지 않는다 (음 높이가 바뀌므로).
//! - 크기: 면적 평균으로 줄인다 (확대는 하지 않음).
//! - 표시 객체: 화면과 같은 스프라이트를 원본 크기에서 합성한 뒤 줄인다.
//! - GIF: 0.02초보다 촘촘한 프레임은 합치고 (GIF 최소 간격), 바뀐 영역만 저장한다.
//! - MP4: H.264 High, 키프레임 0.5초, B-프레임 없음 (다시 열었을 때 프레임 이동이 빠르게). 가변 프레임 길이 그대로.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus, AVFileTypeMPEG4,
    AVMediaTypeAudio, AVMediaTypeVideo,
};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::CVPixelBuffer;

use super::doc::Annot;
use super::raster::{self, Sprite};
use super::video::{Decoder, Index, read_audio};
use crate::mac::av::{self, err_text};
use crate::{audio, metrics, util};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Mp4,
    Gif,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Mp4 => "MP4",
            Kind::Gif => "GIF",
        }
    }
}

pub struct Plan {
    pub src: PathBuf,
    pub kind: Kind,
    pub index: Arc<Index>,
    /// 출력할 원본 프레임 (출력 순서. 순서를 바꿨을 수 있음)
    pub keep: Vec<usize>,
    pub speed: f32,
    /// 소리를 넣을지 (MP4이고 속도 ×1일 때만 들어간다)
    pub with_audio: bool,
    pub out_w: u32,
    pub out_h: u32,
    pub annots: Vec<Annot>,
}

pub struct Job {
    pub kind: Kind,
    /// 0..=1000
    pub progress: Arc<AtomicU32>,
    pub cancel: Arc<AtomicBool>,
    pub done: Receiver<Result<PathBuf, String>>,
}

pub fn start(plan: Plan, ctx: egui::Context) -> Job {
    let progress = Arc::new(AtomicU32::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let kind = plan.kind;
    let (p2, c2) = (progress.clone(), cancel.clone());
    std::thread::spawn(move || {
        let t = Instant::now();
        let r = run(&plan, &p2, &c2);
        match &r {
            Ok(p) => metrics::log(&format!(
                "editor export {:?}: {} frames {}x{} in {:.0}ms → {} ({} bytes)",
                plan.kind,
                plan.keep.len(),
                plan.out_w,
                plan.out_h,
                metrics::ms(t),
                p.display(),
                std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
            )),
            Err(e) => metrics::log(&format!("editor export {:?} 실패: {e}", plan.kind)),
        }
        let _ = tx.send(r);
        ctx.request_repaint();
    });
    Job { kind, progress, cancel, done: rx }
}

/// 짝수 크기로 맞춘 출력 크기 (H.264용, GIF도 같이 씀)
pub fn out_size(w: u32, h: u32, scale: f32) -> (u32, u32) {
    let f = |v: u32| (((v as f32 * scale).round() as u32) & !1).clamp(16, v.max(16) & !1);
    (f(w), f(h))
}

trait Sink {
    /// `px`: 출력 크기 BGRA, `i`: 원본 프레임 번호, `t`/`dur`: 출력 시각·길이 (100ns)
    fn frame(&mut self, px: &[u32], i: usize, t: i64, dur: i64) -> Result<(), String>;
    fn finish(self: Box<Self>, end: i64) -> Result<(), String>;
}

pub fn run_blocking(plan: &Plan, progress: &AtomicU32, cancel: &AtomicBool) -> Result<PathBuf, String> {
    run(plan, progress, cancel)
}

fn run(plan: &Plan, progress: &AtomicU32, cancel: &AtomicBool) -> Result<PathBuf, String> {
    let idx = &plan.index;
    if plan.keep.is_empty() {
        return Err("남은 프레임이 없어요".into());
    }
    let dir = plan.src.parent().map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir);
    let ext = match plan.kind {
        Kind::Mp4 => "mp4",
        Kind::Gif => "gif",
    };
    let out = util::unique_path(&dir, "edit", ext);

    // 출력 시각
    let mut times = Vec::with_capacity(plan.keep.len());
    let mut t = 0i64;
    for &i in &plan.keep {
        let d = ((idx.dur(i) as f64 / plan.speed as f64) as i64).max(1);
        times.push((t, d));
        t += d;
    }
    let end = t;

    let sprites: Vec<(Sprite, &Annot)> = plan.annots.iter().filter_map(|a| raster::render(a).map(|s| (s, a))).collect();

    let mut sink: Box<dyn Sink> = match plan.kind {
        Kind::Mp4 => {
            let with_audio = plan.with_audio && idx.has_audio && (plan.speed - 1.0).abs() < 1e-3;
            let pcm = if with_audio {
                match read_audio(&plan.src) {
                    Ok(p) => Some(place_audio(&p, idx, &plan.keep, &times)),
                    Err(e) => {
                        metrics::log(&format!("export 소리 읽기 실패 (영상만): {e}"));
                        None
                    }
                }
            } else {
                None
            };
            let secs = (end as f64 / 1e7).max(0.001);
            let fps = (plan.keep.len() as f64 / secs).clamp(1.0, 240.0);
            Box::new(Mp4Sink::new(&out, plan.out_w, plan.out_h, fps, pcm)?)
        }
        Kind::Gif => Box::new(GifSink::new(&out, plan.out_w, plan.out_h)?),
    };

    let mut dec = Decoder::open(&plan.src, idx.clone())?;
    for (k, &i) in plan.keep.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            drop(sink);
            let _ = std::fs::remove_file(&out);
            return Err("취소했어요".into());
        }
        let px = fetch(&mut dec, idx, i)?;
        let parts: Vec<(&Sprite, egui::Vec2)> =
            sprites.iter().filter(|(_, a)| a.visible_at(i)).map(|(s, _)| (s, egui::Vec2::ZERO)).collect();
        let comp = if parts.is_empty() { px } else { raster::composite(&px, idx.w, idx.h, &parts) };
        let scaled = resize(&comp, idx.w, idx.h, plan.out_w, plan.out_h);
        let (t, d) = times[k];
        sink.frame(&scaled, i, t, d)?;
        progress.store(((k + 1) * 1000 / plan.keep.len()) as u32, Ordering::Relaxed);
    }
    sink.finish(end)?;
    Ok(out)
}

/// 출력 소리를 미리 만든다: 프레임마다 그 프레임이 보이는 동안의 원본 소리를 이어 붙인다 (Windows `Mp4Sink::frame`과 같은 규칙).
/// AVAssetWriter는 소리가 영상보다 앞서 들어오기를 기다리므로, 프레임과 함께 조금씩 만들면 영상이 막힌다.
fn place_audio(src: &[i16], idx: &Index, keep: &[usize], times: &[(i64, i64)]) -> Vec<i16> {
    let ch = audio::CHANNELS as usize;
    let mut out = Vec::new();
    for (&i, &(t, dur)) in keep.iter().zip(times) {
        let o0 = audio::hns_to_samples(t);
        let len = (audio::hns_to_samples(t + dur) - o0).max(0) as usize;
        let s0 = audio::hns_to_samples(idx.frames[i].ts).max(0) as usize;
        for k in 0..len {
            let at = (s0 + k) * ch;
            if at + ch <= src.len() {
                out.extend_from_slice(&src[at..at + ch]);
            } else {
                out.extend(std::iter::repeat_n(0i16, ch));
            }
        }
    }
    out
}

/// 원본 프레임 하나를 디코딩한다. 순서대로 가면 이어서 읽고, 순서를 바꾼 곳에서만 키프레임으로 이동한다.
fn fetch(dec: &mut Decoder, idx: &Index, i: usize) -> Result<Vec<u32>, String> {
    let near = dec.next.is_some_and(|n| n <= i && idx.key_before(i) <= n);
    if !near {
        dec.seek_to(i)?;
    }
    while let Some((j, px)) = dec.read_next()? {
        if j >= i {
            return Ok(px);
        }
    }
    Err(format!("{}번 프레임을 읽지 못했어요", i + 1))
}

// ---------- MP4 (AVAssetWriter) ----------

/// 입력이 받을 준비가 될 때까지 기다리는 한도
const READY_TIMEOUT: Duration = Duration::from_secs(10);

struct Mp4Sink {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    w: u32,
    h: u32,
    /// (소리 입력, 출력 소리 전체, 소리 형식)
    audio: Option<(Retained<AVAssetWriterInput>, Vec<i16>, *mut c_void)>,
    /// 이미 넣은 소리 (샘플 수)
    apos: usize,
    audio_done: bool,
    finished: bool,
}

/// 소리를 넣는 단위 (0.1초)
const AUDIO_CHUNK: usize = audio::RATE as usize / 10;
/// 소리를 영상보다 얼마나 앞서 넣을지 (100ns)
const AUDIO_LEAD: i64 = 10_000_000;

impl Mp4Sink {
    /// `pcm`: 출력 시각 그대로 놓인 소리 (0번 샘플 = 출력 시작)
    fn new(path: &Path, w: u32, h: u32, fps: f64, pcm: Option<Vec<i16>>) -> Result<Mp4Sink, String> {
        // AVAssetWriter는 이미 있는 파일에 쓰지 못한다
        let _ = std::fs::remove_file(path);
        unsafe {
            let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&av::file_url(path), AVFileTypeMPEG4.unwrap())
                .map_err(|e| format!("파일을 만들지 못했어요: {}", err_text(Some(&e))))?;
            let bitrate = ((w as f64 * h as f64 * fps * 0.2) as i64).clamp(4_000_000, 100_000_000);
            let video = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                AVMediaTypeVideo.unwrap(),
                Some(&av::h264_settings(w, h, fps, bitrate)),
            );
            video.setExpectsMediaDataInRealTime(false);
            if !writer.canAddInput(&video) {
                return Err("영상 인코더를 쓸 수 없어요".into());
            }
            writer.addInput(&video);
            let adaptor = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(
                &video,
                Some(&av::bgra_settings(Some((w, h)))),
            );

            let audio = match pcm {
                Some(p) if !p.is_empty() => {
                    let a = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeAudio.unwrap(), Some(&av::aac_settings()));
                    a.setExpectsMediaDataInRealTime(false);
                    let fmt = pcm_format();
                    if writer.canAddInput(&a) && !fmt.is_null() {
                        writer.addInput(&a);
                        Some((a, p, fmt))
                    } else {
                        metrics::log("export 소리 입력을 넣지 못함 (영상만)");
                        if !fmt.is_null() {
                            av::CFRelease(fmt);
                        }
                        None
                    }
                }
                _ => None,
            };
            if !writer.startWriting() {
                return Err(format!("파일 쓰기를 시작하지 못했어요: {}", err_text(writer.error().as_deref())));
            }
            writer.startSessionAtSourceTime(av::cm(0));
            Ok(Mp4Sink { writer, video, adaptor, w, h, audio, apos: 0, audio_done: false, finished: false })
        }
    }

    fn failed(&self) -> Option<String> {
        (unsafe { self.writer.status() } == AVAssetWriterStatus::Failed)
            .then(|| format!("MP4를 쓰다가 실패했어요: {}", err_text(unsafe { self.writer.error() }.as_deref())))
    }

    /// 영상 입력이 받을 준비가 될 때까지. 기다리는 동안 소리를 앞서 넣는다
    /// (오프라인 쓰기는 두 트랙이 번갈아 들어오기를 기다리므로, 소리가 뒤처지면 영상이 막힌다).
    fn wait_video(&mut self, t: i64) -> Result<(), String> {
        let start = Instant::now();
        while !unsafe { self.video.isReadyForMoreMediaData() } {
            if let Some(e) = self.failed() {
                return Err(e);
            }
            self.feed_audio(t + AUDIO_LEAD, false)?;
            if start.elapsed() > READY_TIMEOUT {
                return Err("영상 인코더가 응답하지 않아요".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    /// `until`(100ns)까지 소리를 넣는다. `wait`가 아니면 소리 입력이 바쁠 때 다음으로 미룬다.
    fn feed_audio(&mut self, until: i64, wait: bool) -> Result<(), String> {
        let ch = audio::CHANNELS as usize;
        let start = Instant::now();
        loop {
            let Some((input, pcm, fmt)) = &self.audio else { return Ok(()) };
            let total = pcm.len() / ch;
            if self.apos >= total {
                // 다 넣었으면 끝을 알려야 영상 쪽이 소리를 기다리지 않는다
                if !self.audio_done {
                    unsafe { input.markAsFinished() };
                    self.audio_done = true;
                }
                return Ok(());
            }
            if audio::samples_to_hns(self.apos as i64) >= until {
                return Ok(());
            }
            if !unsafe { input.isReadyForMoreMediaData() } {
                if !wait {
                    return Ok(());
                }
                if let Some(e) = self.failed() {
                    return Err(e);
                }
                if start.elapsed() > READY_TIMEOUT {
                    return Err("소리 인코더가 응답하지 않아요".into());
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let n = AUDIO_CHUNK.min(total - self.apos);
            let chunk = &pcm[self.apos * ch..(self.apos + n) * ch];
            let pts = av::cm(audio::samples_to_hns(self.apos as i64));
            unsafe {
                let s = pcm_sample(chunk, n, *fmt, pts)?;
                let ok = input.appendSampleBuffer(&*(s as *const CMSampleBuffer));
                av::CFRelease(s);
                if !ok {
                    return Err(self.failed().unwrap_or_else(|| "소리를 쓰지 못했어요".into()));
                }
            }
            self.apos += n;
        }
    }
}

impl Sink for Mp4Sink {
    fn frame(&mut self, px: &[u32], _i: usize, t: i64, dur: i64) -> Result<(), String> {
        self.wait_video(t)?;
        unsafe {
            let mut pb: *mut c_void = std::ptr::null_mut();
            if av::CVPixelBufferCreate(std::ptr::null(), self.w as usize, self.h as usize, av::BGRA, std::ptr::null(), &mut pb) != 0 || pb.is_null() {
                return Err("프레임 버퍼를 만들지 못했어요".into());
            }
            av::CVPixelBufferLockBaseAddress(pb, 0);
            let base = av::CVPixelBufferGetBaseAddress(pb);
            let pitch = av::CVPixelBufferGetBytesPerRow(pb);
            let w = self.w as usize;
            for y in 0..self.h as usize {
                std::ptr::copy_nonoverlapping(px[y * w..].as_ptr() as *const u8, base.add(pitch * y), w * 4);
            }
            av::CVPixelBufferUnlockBaseAddress(pb, 0);
            let ok = self.adaptor.appendPixelBuffer_withPresentationTime(&*(pb as *const CVPixelBuffer), av::cm(t));
            av::CFRelease(pb);
            if !ok {
                return Err(self.failed().unwrap_or_else(|| "프레임을 쓰지 못했어요".into()));
            }
        }
        self.feed_audio(t + dur + AUDIO_LEAD, false)
    }

    fn finish(mut self: Box<Self>, end: i64) -> Result<(), String> {
        unsafe { self.video.markAsFinished() };
        self.feed_audio(i64::MAX, true)?;
        self.finished = true;
        // 마지막 프레임이 끝 시각까지 보이게
        unsafe { self.writer.endSessionAtSourceTime(av::cm(end)) };
        let (tx, rx) = channel();
        let block = RcBlock::new(move || {
            let _ = tx.send(());
        });
        unsafe { self.writer.finishWritingWithCompletionHandler(&block) };
        rx.recv_timeout(Duration::from_secs(60)).map_err(|_| "MP4 마무리 응답이 없어요".to_string())?;
        if unsafe { self.writer.status() } != AVAssetWriterStatus::Completed {
            return Err(format!("MP4를 마무리하지 못했어요: {}", err_text(unsafe { self.writer.error() }.as_deref())));
        }
        Ok(())
    }
}

impl Drop for Mp4Sink {
    fn drop(&mut self) {
        // 취소·오류로 끝나면 쓰던 파일을 버린다
        if !self.finished {
            unsafe { self.writer.cancelWriting() };
        }
        if let Some((_, _, fmt)) = &self.audio {
            unsafe { av::CFRelease(*fmt) };
        }
    }
}

/// 48kHz 스테레오 16비트 인터리브 PCM 형식 (CMAudioFormatDescription, 실패하면 null)
fn pcm_format() -> *mut c_void {
    let asbd = av::AudioStreamBasicDescription {
        mSampleRate: audio::RATE as f64,
        mFormatID: u32::from_be_bytes(*b"lpcm"),
        // kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked
        mFormatFlags: 4 | 8,
        mBytesPerPacket: 2 * audio::CHANNELS,
        mFramesPerPacket: 1,
        mBytesPerFrame: 2 * audio::CHANNELS,
        mChannelsPerFrame: audio::CHANNELS,
        mBitsPerChannel: 16,
        mReserved: 0,
    };
    let mut fmt: *mut c_void = std::ptr::null_mut();
    let rc = unsafe {
        av::CMAudioFormatDescriptionCreate(std::ptr::null(), &asbd, 0, std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), &mut fmt)
    };
    if rc != 0 { std::ptr::null_mut() } else { fmt }
}

/// PCM 조각 → CMSampleBuffer (호출한 쪽이 CFRelease)
unsafe fn pcm_sample(pcm: &[i16], frames: usize, fmt: *mut c_void, pts: objc2_core_media::CMTime) -> Result<*mut c_void, String> {
    unsafe {
        let bytes = pcm.len() * 2;
        let mut bb: *mut c_void = std::ptr::null_mut();
        // 1 = kCMBlockBufferAssureMemoryNowFlag
        let rc = av::CMBlockBufferCreateWithMemoryBlock(
            std::ptr::null(),
            std::ptr::null_mut(),
            bytes,
            std::ptr::null(),
            std::ptr::null(),
            0,
            bytes,
            1,
            &mut bb,
        );
        if rc != 0 || bb.is_null() {
            return Err(format!("소리 버퍼를 만들지 못했어요 ({rc})"));
        }
        let rc = av::CMBlockBufferReplaceDataBytes(pcm.as_ptr().cast(), bb, 0, bytes);
        if rc != 0 {
            av::CFRelease(bb);
            return Err(format!("소리 버퍼를 채우지 못했어요 ({rc})"));
        }
        let mut s: *mut c_void = std::ptr::null_mut();
        let rc = av::CMAudioSampleBufferCreateReadyWithPacketDescriptions(
            std::ptr::null(),
            bb,
            fmt,
            frames as isize,
            pts,
            std::ptr::null(),
            &mut s,
        );
        av::CFRelease(bb);
        if rc != 0 || s.is_null() {
            return Err(format!("소리 샘플을 만들지 못했어요 ({rc})"));
        }
        Ok(s)
    }
}

// ---------- GIF (Windows와 같은 코드) ----------

struct GifSink {
    enc: gif::Encoder<std::io::BufWriter<std::fs::File>>,
    w: u32,
    h: u32,
    /// 마지막으로 쓴 화면 (바뀐 영역 계산용)
    prev: Option<Vec<u32>>,
    /// 아직 쓰지 않은 프레임 (화면, 시작 시각 1/100초)
    pending: Option<(Vec<u32>, i64)>,
}

impl GifSink {
    fn new(path: &Path, w: u32, h: u32) -> Result<GifSink, String> {
        let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut enc = gif::Encoder::new(std::io::BufWriter::new(f), w as u16, h as u16, &[]).map_err(|e| e.to_string())?;
        enc.set_repeat(gif::Repeat::Infinite).map_err(|e| e.to_string())?;
        Ok(GifSink { enc, w, h, prev: None, pending: None })
    }

    fn write(&mut self, px: Vec<u32>, delay_cs: i64) -> Result<(), String> {
        let (w, h) = (self.w as usize, self.h as usize);
        // 바뀐 영역
        let (mut x0, mut y0, mut x1, mut y1) = (0usize, 0usize, w, h);
        if let Some(prev) = &self.prev {
            let (mut minx, mut miny, mut maxx, mut maxy) = (w, h, 0usize, 0usize);
            for y in 0..h {
                let row = &px[y * w..(y + 1) * w];
                let prow = &prev[y * w..(y + 1) * w];
                if row == prow {
                    continue;
                }
                let l = row.iter().zip(prow).position(|(a, b)| a != b).unwrap();
                let r = w - row.iter().rev().zip(prow.iter().rev()).position(|(a, b)| a != b).unwrap();
                minx = minx.min(l);
                maxx = maxx.max(r);
                miny = miny.min(y);
                maxy = y + 1;
            }
            if maxx == 0 {
                // 바뀐 게 없으면 1픽셀만 (시간만 흐르게)
                (x0, y0, x1, y1) = (0, 0, 1, 1);
            } else {
                (x0, y0, x1, y1) = (minx, miny, maxx, maxy);
            }
        }
        let (fw, fh) = (x1 - x0, y1 - y0);
        let mut rgba = Vec::with_capacity(fw * fh * 4);
        for y in y0..y1 {
            for p in &px[y * w + x0..y * w + x1] {
                rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
            }
        }
        let mut frame = gif::Frame::from_rgba_speed(fw as u16, fh as u16, &mut rgba, 10);
        frame.left = x0 as u16;
        frame.top = y0 as u16;
        frame.delay = delay_cs.clamp(2, 65535) as u16;
        frame.dispose = gif::DisposalMethod::Keep;
        self.enc.write_frame(&frame).map_err(|e| e.to_string())?;
        self.prev = Some(px);
        Ok(())
    }
}

impl Sink for GifSink {
    fn frame(&mut self, px: &[u32], _i: usize, t: i64, _dur: i64) -> Result<(), String> {
        let cs = t / 100_000;
        match self.pending.take() {
            None => self.pending = Some((px.to_vec(), cs)),
            Some((ppx, pcs)) => {
                if cs - pcs >= 2 {
                    self.write(ppx, cs - pcs)?;
                    self.pending = Some((px.to_vec(), cs));
                } else {
                    // 0.02초 안에 또 바뀌면 최신 화면으로 대신한다
                    self.pending = Some((px.to_vec(), pcs));
                }
            }
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>, end: i64) -> Result<(), String> {
        if let Some((px, cs)) = self.pending.take() {
            self.write(px, end / 100_000 - cs)?;
        }
        Ok(())
    }
}

// ---------- GIF 열기 ----------

/// GIF를 MP4로 바꾼다 (편집기는 MP4만 읽으므로). 투명한 부분은 흰 바탕, 홀수 크기는 가장자리를 한 줄 늘려 짝수로.
/// `first`: 첫 화면이 나오면 (영상 크기, 첫 화면)으로 불러서 쓸 MP4 경로를 받는다. 돌려주는 값: (영상 크기, 프레임 수)
/// AVAssetWriter는 프레임마다 길이가 달라도 그대로 쓰므로 Windows처럼 NV12로 바꿀 필요가 없다.
pub fn gif_to_mp4(src: &Path, first: impl FnOnce(u32, u32, &[u32]) -> Result<PathBuf, String>) -> Result<(u32, u32, usize), String> {
    let mut first = Some(first);
    let f = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut dec = opts.read_info(std::io::BufReader::new(f)).map_err(|e| e.to_string())?;
    let (gw, gh) = (dec.width() as usize, dec.height() as usize);
    if gw == 0 || gh == 0 {
        return Err("GIF 크기가 0이에요".into());
    }
    // H.264는 짝수 크기만 받는다
    let (w, h) = ((gw + (gw & 1)) as u32, (gh + (gh & 1)) as u32);
    let mut canvas = vec![0u8; gw * gh * 4];
    let mut sink: Option<Box<Mp4Sink>> = None;
    let (mut t, mut n) = (0i64, 0usize);
    while let Some(fr) = dec.read_next_frame().map_err(|e| e.to_string())? {
        let (fl, ft, fw, fh) = (fr.left as usize, fr.top as usize, fr.width as usize, fr.height as usize);
        let saved = (fr.dispose == gif::DisposalMethod::Previous).then(|| canvas.clone());
        for y in 0..fh.min(gh.saturating_sub(ft)) {
            for x in 0..fw.min(gw.saturating_sub(fl)) {
                let s = &fr.buffer[(y * fw + x) * 4..(y * fw + x) * 4 + 4];
                if s[3] != 0 {
                    let o = ((ft + y) * gw + fl + x) * 4;
                    canvas[o..o + 4].copy_from_slice(s);
                }
            }
        }
        // 0·1(1/100초)은 브라우저처럼 0.1초로
        let dur = if fr.delay < 2 { 10 } else { fr.delay as i64 } * 100_000;
        let px = gif_compose(&canvas, gw, gh, w as usize, h as usize);
        if let Some(first) = first.take() {
            let out = first(w, h, &px)?;
            let fps = (10_000_000.0 / dur as f64).clamp(1.0, 60.0);
            sink = Some(Box::new(Mp4Sink::new(&out, w, h, fps, None)?));
        }
        sink.as_mut().unwrap().frame(&px, n, t, dur)?;
        t += dur;
        n += 1;
        match fr.dispose {
            gif::DisposalMethod::Background => {
                for y in ft..(ft + fh).min(gh) {
                    for x in fl..(fl + fw).min(gw) {
                        canvas[(y * gw + x) * 4..(y * gw + x) * 4 + 4].fill(0);
                    }
                }
            }
            gif::DisposalMethod::Previous => {
                if let Some(s) = saved {
                    canvas = s;
                }
            }
            _ => {}
        }
    }
    let Some(sink) = sink else { return Err("GIF에 프레임이 없어요".into()) };
    sink.finish(t)?;
    Ok((w, h, n))
}

/// RGBA 화면 → 흰 바탕 위 BGRA, 늘린 칸은 가장자리 복사
fn gif_compose(canvas: &[u8], gw: usize, gh: usize, w: usize, h: usize) -> Vec<u32> {
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        let sy = y.min(gh - 1);
        for x in 0..w {
            let sx = x.min(gw - 1);
            let c = &canvas[(sy * gw + sx) * 4..(sy * gw + sx) * 4 + 4];
            let a = c[3] as u32;
            let over = |v: u8| (v as u32 * a + 255 * (255 - a) + 127) / 255;
            px.push(0xFF00_0000 | over(c[0]) << 16 | over(c[1]) << 8 | over(c[2]));
        }
    }
    px
}

// ---------- 크기 줄이기 ----------

pub use super::resize::resize;

/// 테스트 영상 만들기: 움직이는 무늬 + 440Hz 소리, 60fps
pub fn gen_test_video(path: &Path, w: u32, h: u32, frames: usize) -> Result<(), String> {
    let fps = 60.0;
    let dur = 166_667i64;
    let total = dur * frames as i64;
    let n_samples = audio::hns_to_samples(total) as usize;
    let mut pcm = Vec::with_capacity(n_samples * 2);
    for k in 0..n_samples {
        // 1초마다 음 높이를 바꿔서 자르기·삭제가 소리에 반영됐는지 귀로도 확인 가능
        let f = 440.0 * (1.0 + (k / audio::RATE as usize) as f32 * 0.25);
        let v = ((k as f32 / audio::RATE as f32 * f * std::f32::consts::TAU).sin() * 8000.0) as i16;
        pcm.push(v);
        pcm.push(v);
    }
    // 프레임 순서 그대로라 원본 소리가 곧 출력 소리
    let mut sink = Box::new(Mp4Sink::new(path, w, h, fps, Some(pcm))?);
    for i in 0..frames {
        let px: Vec<u32> = (0..w * h)
            .map(|p| {
                let (x, y) = (p % w, p / w);
                let bx = (i as u32 * 6) % w;
                if x >= bx && x < bx + 60 && y >= h / 2 - 30 && y < h / 2 + 30 {
                    0xFFFFFFFF
                } else {
                    0xFF000000 | ((x * 255 / w) << 16) | ((y * 255 / h) << 8) | ((i as u32 * 4) & 0xFF)
                }
            })
            .collect();
        sink.frame(&px, i, i as i64 * dur, dur)?;
    }
    sink.finish(total)
}

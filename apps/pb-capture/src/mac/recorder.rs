//! 녹화 엔진 (`--rec-host` 프로세스). Windows는 `src/recorder.rs` (WGC + Media Foundation).
//!
//! ScreenCaptureKit `SCStream`(영역 = sourceRect, 커서 포함, 시스템 소리) → `AVAssetWriter` MP4.
//! - 영상: H.264 High, B프레임 없음, 키프레임 0.5초마다 (편집기가 프레임 단위로 빨리 옮겨 다니게),
//!   비트레이트 = 너비·높이·fps·0.2 (8~200Mbps). 화면이 바뀔 때만 프레임이 들어오는 가변 프레임레이트.
//! - 소리: 시스템 출력(이 프로세스 소리 제외), AAC 48kHz 스테레오 192kbps.
//! - 저장: ~/Movies/pb-capture/rec-YYYYMMDD-HHMMSS.mp4
//!
//! 상주 프로세스와의 약속 (Windows와 같음): 표준 입력 한 줄씩
//!   `start L T R B` (전역 포인트) → 녹화 시작, `stop` 또는 입력 끝 → 마무리 후 편집기로, `cancel` → 저장 없이 끝.
//! 녹화가 끝나면 프로세스째 끝내서 메모리를 모두 돌려준다.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVFileTypeMPEG4, AVMediaTypeAudio, AVMediaTypeVideo, AVVideoAllowFrameReorderingKey,
    AVVideoAverageBitRateKey, AVVideoCodecKey, AVVideoCodecTypeH264, AVVideoCompressionPropertiesKey,
    AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalKey, AVVideoProfileLevelH264HighAutoLevel,
    AVVideoProfileLevelKey, AVVideoWidthKey,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_foundation::{NSArray, NSCopying, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamFrameInfoStatus,
    SCStreamOutput, SCStreamOutputType,
};

use super::cg::{self, Rect};
use crate::{handoff, metrics, util};

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMClockGetHostTimeClock() -> *const c_void;
    fn CMClockGetTime(clock: *const c_void) -> CMTime;
    fn CMSampleBufferGetPresentationTimeStamp(sbuf: &CMSampleBuffer) -> CMTime;
    fn CMSampleBufferIsValid(sbuf: &CMSampleBuffer) -> u8;
    fn CMSampleBufferGetSampleAttachmentsArray(sbuf: &CMSampleBuffer, create: u8) -> *const c_void;
    fn CMTimeCompare(a: CMTime, b: CMTime) -> i32;
    fn CMTimeGetSeconds(t: CMTime) -> f64;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayModeGetRefreshRate(mode: *mut c_void) -> f64;
}

/// 실제로 녹화할 영역: 영역이 걸친 화면 안으로 자르고, 픽셀 크기를 짝수로 내린다 (H.264).
pub fn effective_region(r: &Rect) -> Rect {
    match screen_of(r) {
        Some((_, b, scale)) => clip(r, &b, scale),
        None => *r,
    }
}

/// 영역 가운데가 있는 화면 (id, 전역 포인트 영역, 배율)
fn screen_of(r: &Rect) -> Option<(u32, Rect, f64)> {
    cg::displays()
        .into_iter()
        .map(|d| (d, unsafe { cg::CGDisplayBounds(d) }))
        .find(|(_, b)| b.contains(r.origin.x + r.size.w / 2.0, r.origin.y + r.size.h / 2.0))
        .map(|(d, b)| (d, b, cg::display_pixels(d).0 as f64 / b.size.w.max(1.0)))
}

fn clip(r: &Rect, b: &Rect, scale: f64) -> Rect {
    let x0 = r.origin.x.max(b.origin.x);
    let y0 = r.origin.y.max(b.origin.y);
    let x1 = r.right().min(b.right());
    let y1 = r.bottom().min(b.bottom());
    let even = |v: f64| (((v * scale).floor() as i64) & !1) as f64 / scale;
    Rect::new(x0, y0, even((x1 - x0).max(0.0)), even((y1 - y0).max(0.0)))
}

fn refresh_hz(display: u32) -> f64 {
    unsafe {
        let mode = cg::CGDisplayCopyDisplayMode(display);
        if mode.is_null() {
            return 60.0;
        }
        let hz = CGDisplayModeGetRefreshRate(mode);
        cg::CGDisplayModeRelease(mode);
        if hz >= 30.0 { hz } else { 60.0 }
    }
}

fn host_now() -> CMTime {
    unsafe { CMClockGetTime(CMClockGetHostTimeClock()) }
}

// ---------- 받은 샘플을 쓰는 쪽 ----------

#[derive(Default)]
struct Stats {
    frames: u64,
    dropped: u64,
    audio: u64,
    audio_dropped: u64,
}

struct Sink {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    audio: Option<Retained<AVAssetWriterInput>>,
    start: Option<CMTime>,
    last: Option<CMTime>,
    stats: Stats,
    closed: bool,
}

// 쓰는 일은 전용 직렬 큐에서만 한다 (Mutex로 감싸 둠)
unsafe impl Send for Sink {}

struct OutputIvars {
    sink: Arc<Mutex<Sink>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PbCaptureRecOutput"]
    #[ivars = OutputIvars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn stream_did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            on_sample(&self.ivars().sink, sample, kind);
        }
    }
);

impl Output {
    fn new(sink: Arc<Mutex<Sink>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { sink });
        unsafe { msg_send![super(this), init] }
    }
}

/// 화면 프레임이 새 그림인지 (화면이 안 바뀌면 SCK는 '변화 없음' 표시만 보낸다)
fn is_complete(sample: &CMSampleBuffer) -> bool {
    unsafe {
        let arr = CMSampleBufferGetSampleAttachmentsArray(sample, 0);
        if arr.is_null() {
            return false;
        }
        let arr = &*(arr as *const NSArray<NSDictionary<NSString, AnyObject>>);
        let Some(d) = arr.firstObject() else { return false };
        let Some(v) = d.objectForKey(SCStreamFrameInfoStatus) else { return false };
        v.downcast::<NSNumber>().is_ok_and(|n| n.integerValue() == SCFrameStatus::Complete.0)
    }
}

fn on_sample(sink: &Mutex<Sink>, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
    let mut s = sink.lock().unwrap();
    if s.closed || unsafe { CMSampleBufferIsValid(sample) } == 0 {
        return;
    }
    let pts = unsafe { CMSampleBufferGetPresentationTimeStamp(sample) };
    if kind == SCStreamOutputType::Screen {
        if !is_complete(sample) {
            return;
        }
        if s.start.is_none() {
            unsafe { s.writer.startSessionAtSourceTime(pts) };
            s.start = Some(pts);
        }
        // 시간은 늘 앞으로
        if s.last.is_some_and(|l| unsafe { CMTimeCompare(pts, l) } <= 0) {
            s.stats.dropped += 1;
            return;
        }
        if unsafe { s.video.isReadyForMoreMediaData() } && unsafe { s.video.appendSampleBuffer(sample) } {
            s.stats.frames += 1;
            s.last = Some(pts);
        } else {
            s.stats.dropped += 1;
        }
    } else if kind == SCStreamOutputType::Audio {
        let Some(start) = s.start else { return };
        if unsafe { CMTimeCompare(pts, start) } < 0 {
            return;
        }
        let ok = s.audio.as_ref().is_some_and(|a| unsafe { a.isReadyForMoreMediaData() && a.appendSampleBuffer(sample) });
        if ok { s.stats.audio += 1 } else { s.stats.audio_dropped += 1 }
    }
}

// ---------- 녹화 ----------

fn num_i(v: i64) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_i64(v))))
}

fn num_f(v: f64) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_f64(v))))
}

fn s_obj(s: &NSString) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(s.copy()))
}

fn dict(pairs: Vec<(&NSString, Retained<AnyObject>)>) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = pairs.iter().map(|p| p.0).collect();
    let vals: Vec<Retained<AnyObject>> = pairs.into_iter().map(|p| p.1).collect();
    NSDictionary::from_retained_objects(&keys, &vals)
}

fn err_text(e: Option<&NSError>) -> String {
    e.map_or_else(|| "알 수 없는 오류".into(), |e| e.localizedDescription().to_string())
}

pub struct Recorder {
    stream: Retained<SCStream>,
    sink: Arc<Mutex<Sink>>,
    queue: dispatch2::DispatchRetained<DispatchQueue>,
    _output: Retained<Output>,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    t0: Instant,
}

pub struct RecStats {
    pub path: PathBuf,
    pub seconds: f64,
    pub frames: u64,
    pub dropped: u64,
    pub audio: u64,
    pub audio_dropped: u64,
    pub finalize_ms: f64,
    pub width: u32,
    pub height: u32,
}

fn out_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("HOME 없음")?;
    let dir = home.join("Movies").join("pb-capture");
    std::fs::create_dir_all(&dir).map_err(|e| format!("저장 폴더를 만들지 못했어요: {e}"))?;
    Ok(util::unique_path(&dir, "rec", "mp4"))
}

/// `content`: 미리 받아 둔 화면 목록 (없으면 지금 받는다)
pub fn start(region: Rect, content: Option<Retained<SCShareableContent>>) -> Result<Recorder, String> {
    let t0 = Instant::now();
    let (display, bounds, scale) = screen_of(&region).ok_or("녹화할 화면을 찾지 못했어요")?;
    let r = clip(&region, &bounds, scale);
    let (w, h) = ((r.size.w * scale).round() as u32, (r.size.h * scale).round() as u32);
    if w < 16 || h < 16 {
        return Err("녹화 영역이 너무 작아요".into());
    }
    let fps = refresh_hz(display);
    let content = match content {
        Some(c) => c,
        None => super::screen::shareable()?,
    };
    let sc_display = unsafe { content.displays() }
        .iter()
        .find(|d| unsafe { d.displayID() } == display)
        .ok_or("녹화할 화면을 찾지 못했어요 (ScreenCaptureKit)")?;

    // 쓰는 쪽
    let path = out_path()?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let writer = unsafe { AVAssetWriter::assetWriterWithURL_fileType_error(&url, AVFileTypeMPEG4.unwrap()) }
        .map_err(|e| format!("파일을 만들지 못했어요: {}", err_text(Some(&e))))?;
    let bitrate = ((w as f64 * h as f64 * fps * 0.2) as i64).clamp(8_000_000, 200_000_000);
    let gop = (fps * 0.5).round().max(1.0) as i64;
    let props = unsafe {
        dict(vec![
            (AVVideoAverageBitRateKey.unwrap(), num_i(bitrate)),
            (AVVideoMaxKeyFrameIntervalKey.unwrap(), num_i(gop)),
            (&NSString::from_str("MaxKeyFrameIntervalDuration"), num_f(0.5)),
            (AVVideoAllowFrameReorderingKey.unwrap(), num_i(0)),
            (AVVideoProfileLevelKey.unwrap(), s_obj(AVVideoProfileLevelH264HighAutoLevel.unwrap())),
            (AVVideoExpectedSourceFrameRateKey.unwrap(), num_f(fps)),
        ])
    };
    let vsettings = unsafe {
        dict(vec![
            (AVVideoCodecKey.unwrap(), s_obj(AVVideoCodecTypeH264.unwrap())),
            (AVVideoWidthKey.unwrap(), num_i(w as i64)),
            (AVVideoHeightKey.unwrap(), num_i(h as i64)),
            (AVVideoCompressionPropertiesKey.unwrap(), Retained::into_super(Retained::into_super(props))),
        ])
    };
    let video = unsafe { AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeVideo.unwrap(), Some(&vsettings)) };
    unsafe { video.setExpectsMediaDataInRealTime(true) };
    if !unsafe { writer.canAddInput(&video) } {
        return Err("영상 인코더를 쓸 수 없어요".into());
    }
    unsafe { writer.addInput(&video) };
    let asettings = dict(vec![
        (&NSString::from_str("AVFormatIDKey"), num_i(u32::from_be_bytes(*b"aac ") as i64)),
        (&NSString::from_str("AVSampleRateKey"), num_f(48_000.0)),
        (&NSString::from_str("AVNumberOfChannelsKey"), num_i(2)),
        (&NSString::from_str("AVEncoderBitRateKey"), num_i(192_000)),
    ]);
    let audio = unsafe { AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeAudio.unwrap(), Some(&asettings)) };
    unsafe { audio.setExpectsMediaDataInRealTime(true) };
    let audio = if unsafe { writer.canAddInput(&audio) } {
        unsafe { writer.addInput(&audio) };
        Some(audio)
    } else {
        metrics::log("rec: 소리 입력을 넣지 못함 (영상만)");
        None
    };
    if !unsafe { writer.startWriting() } {
        return Err(format!("녹화 파일 쓰기를 시작하지 못했어요: {}", err_text(unsafe { writer.error() }.as_deref())));
    }
    let sink = Arc::new(Mutex::new(Sink { writer, video, audio, start: None, last: None, stats: Stats::default(), closed: false }));

    // 찍는 쪽
    let filter = unsafe { SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &sc_display, &NSArray::new()) };
    let config = unsafe { SCStreamConfiguration::new() };
    unsafe {
        let local = CGRect::new(CGPoint::new(r.origin.x - bounds.origin.x, r.origin.y - bounds.origin.y), CGSize::new(r.size.w, r.size.h));
        config.setSourceRect(local);
        config.setWidth(w as usize);
        config.setHeight(h as usize);
        config.setScalesToFit(false);
        config.setPixelFormat(u32::from_be_bytes(*b"BGRA"));
        config.setShowsCursor(true);
        config.setMinimumFrameInterval(CMTime { value: 1, timescale: fps.round() as i32, flags: objc2_core_media::CMTimeFlags(1), epoch: 0 });
        config.setQueueDepth(6);
        config.setCapturesAudio(true);
        config.setSampleRate(48_000);
        config.setChannelCount(2);
        config.setExcludesCurrentProcessAudio(true);
    }
    let stream = unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &config, None) };
    let output = Output::new(sink.clone());
    let queue = DispatchQueue::new("pb-capture.rec", None);
    unsafe {
        stream
            .addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), SCStreamOutputType::Screen, Some(&queue))
            .map_err(|e| format!("화면 스트림을 열지 못했어요: {}", err_text(Some(&e))))?;
        if let Err(e) = stream.addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), SCStreamOutputType::Audio, Some(&queue)) {
            metrics::log(&format!("rec: 소리 스트림 실패 {}", err_text(Some(&e))));
        }
    }
    let (tx, rx) = channel();
    let block = RcBlock::new(move |e: *mut NSError| {
        let _ = tx.send(if e.is_null() { Ok(()) } else { Err(err_text(unsafe { e.as_ref() })) });
    });
    unsafe { stream.startCaptureWithCompletionHandler(Some(&block)) };
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| "녹화 시작 응답이 없어요".to_string())?
        .map_err(|e| format!("녹화를 시작하지 못했어요: {e}"))?;
    metrics::log(&format!("rec start {w}x{h} @{fps:.0}Hz {}Mbps in {:.1}ms → {}", bitrate / 1_000_000, metrics::ms(t0), path.display()));
    Ok(Recorder { stream, sink, queue, _output: output, path, width: w, height: h, fps, t0: Instant::now() })
}

impl Recorder {
    /// 멈추고 파일을 마무리한다
    pub fn stop(self) -> Result<RecStats, String> {
        let seconds = self.t0.elapsed().as_secs_f64();
        let end = host_now();
        let (tx, rx) = channel();
        let block = RcBlock::new(move |_e: *mut NSError| {
            let _ = tx.send(());
        });
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&block)) };
        let _ = rx.recv_timeout(Duration::from_secs(5));
        let t = Instant::now();
        // 큐에 남은 샘플을 다 쓴 뒤 닫는다
        let sink = self.sink.clone();
        let (tx, rx) = channel();
        self.queue.exec_async(move || {
            let mut s = sink.lock().unwrap();
            s.closed = true;
            let started = s.start.is_some();
            unsafe {
                s.video.markAsFinished();
                if let Some(a) = &s.audio {
                    a.markAsFinished();
                }
            }
            if !started {
                unsafe { s.writer.cancelWriting() };
                let _ = tx.send(Err("녹화된 화면이 없어요".to_string()));
                return;
            }
            // 마지막 프레임이 정지 순간까지 보이게
            unsafe { s.writer.endSessionAtSourceTime(end) };
            let tx2 = tx.clone();
            let block = RcBlock::new(move || {
                let _ = tx2.send(Ok(()));
            });
            unsafe { s.writer.finishWritingWithCompletionHandler(&block) };
        });
        rx.recv_timeout(Duration::from_secs(30)).map_err(|_| "녹화 마무리 응답이 없어요".to_string())??;
        let s = self.sink.lock().unwrap();
        let st = unsafe { s.writer.status() };
        if st != objc2_av_foundation::AVAssetWriterStatus::Completed {
            return Err(format!("녹화 파일을 마무리하지 못했어요: {}", err_text(unsafe { s.writer.error() }.as_deref())));
        }
        let span = match (s.start, s.last) {
            (Some(a), Some(_)) => unsafe { CMTimeGetSeconds(end) - CMTimeGetSeconds(a) },
            _ => seconds,
        };
        Ok(RecStats {
            path: self.path.clone(),
            seconds: span,
            frames: s.stats.frames,
            dropped: s.stats.dropped,
            audio: s.stats.audio,
            audio_dropped: s.stats.audio_dropped,
            finalize_ms: metrics::ms(t),
            width: self.width,
            height: self.height,
        })
    }

    /// 저장하지 않고 멈춘다
    pub fn cancel(self) {
        let (tx, rx) = channel();
        let block = RcBlock::new(move |_e: *mut NSError| {
            let _ = tx.send(());
        });
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&block)) };
        let _ = rx.recv_timeout(Duration::from_secs(5));
        let mut s = self.sink.lock().unwrap();
        s.closed = true;
        unsafe { s.writer.cancelWriting() };
        let _ = std::fs::remove_file(&self.path);
    }
}

fn log_stats(st: &RecStats) {
    metrics::log(&format!(
        "rec stop: {:.2}s {} frames ({:.1}fps) dropped {} audio {} (dropped {}) finalize {:.0}ms {}x{} → {} ({} bytes)",
        st.seconds,
        st.frames,
        st.frames as f64 / st.seconds.max(0.001),
        st.dropped,
        st.audio,
        st.audio_dropped,
        st.finalize_ms,
        st.width,
        st.height,
        st.path.display(),
        std::fs::metadata(&st.path).map(|m| m.len()).unwrap_or(0)
    ));
}

/// 녹화 결과를 편집기로 (떠 있으면 넘기고, 없으면 띄운다). 안 되면 Finder에서 보여 준다.
fn open_editor(st: &RecStats) {
    let p = st.path.to_string_lossy().to_string();
    let ms = handoff::unix_ms();
    let size = format!("{}x{}", st.width, st.height);
    let r = super::flow::open_or_spawn(
        &format!("video\t{p}\t{size}\t{ms}"),
        &["--edit-video".into(), p.clone(), "--size".into(), size, "--t".into(), ms.to_string()],
    );
    if let Err(e) = r {
        metrics::log(&format!("rec: 편집기 실행 실패 {e}"));
        let _ = std::process::Command::new("/usr/bin/open").args(["-R", &p]).spawn();
    }
}

/// `--rec-host <x> <y>`: 상주 프로세스가 띄우는 녹화 전용 프로세스
pub fn run_host(_args: &[String]) {
    // 영역을 고르는 동안 화면 목록을 미리 받아 둔다
    struct SendBox(Option<Retained<SCShareableContent>>);
    // 화면 목록 객체는 읽기만 하므로 스레드를 넘겨도 된다
    unsafe impl Send for SendBox {}
    let (ctx, crx) = channel();
    std::thread::spawn(move || {
        let _ = ctx.send(SendBox(super::screen::shareable().ok()));
    });
    let mut rec: Option<Recorder> = None;
    let lines = std::io::stdin().lines();
    for line in lines.map_while(Result::ok).chain(std::iter::once("stop".to_string())) {
        let f: Vec<&str> = line.split_whitespace().collect();
        match f.as_slice() {
            ["start", l, t, r, b] if rec.is_none() => {
                let n = |s: &str| s.parse::<f64>().unwrap_or(0.0);
                let region = Rect::new(n(l), n(t), n(r) - n(l), n(b) - n(t));
                let pre = crx.recv_timeout(Duration::from_secs(5)).ok().and_then(|b| b.0);
                match start(region, pre) {
                    Ok(r) => rec = Some(r),
                    Err(e) => {
                        metrics::log(&format!("rec start 실패: {e}"));
                        util::message_box(&format!("녹화를 시작하지 못했어요.\n{e}"));
                        std::process::exit(0);
                    }
                }
            }
            ["stop"] => {
                if let Some(r) = rec.take() {
                    match r.stop() {
                        Ok(st) => {
                            log_stats(&st);
                            open_editor(&st);
                        }
                        Err(e) => {
                            metrics::log(&format!("rec stop 실패: {e}"));
                            util::message_box(&format!("녹화를 저장하지 못했어요.\n{e}"));
                        }
                    }
                }
                std::process::exit(0);
            }
            ["cancel"] => {
                if let Some(r) = rec.take() {
                    r.cancel();
                }
                std::process::exit(0);
            }
            _ => {}
        }
    }
    std::process::exit(0);
}

/// `--rec-test <초> [x y w h]`: 창 없이 녹화해 보고 결과를 출력한다 (기본: 주 화면 가운데 640×360pt)
pub fn run_test(args: &[String]) {
    let secs: f64 = args.first().and_then(|s| s.parse().ok()).unwrap_or(3.0);
    let b = unsafe { cg::CGDisplayBounds(cg::CGMainDisplayID()) };
    let n: Vec<f64> = args.iter().skip(1).filter_map(|s| s.parse().ok()).collect();
    let region = if n.len() == 4 {
        Rect::new(n[0], n[1], n[2], n[3])
    } else {
        Rect::new((b.size.w - 640.0) / 2.0, (b.size.h - 360.0) / 2.0, 640.0, 360.0)
    };
    let t = Instant::now();
    match start(region, None) {
        Ok(r) => {
            println!("start {:.1}ms → {}x{} @{:.0}fps", metrics::ms(t), r.width, r.height, r.fps);
            std::thread::sleep(Duration::from_secs_f64(secs));
            match r.stop() {
                Ok(st) => {
                    log_stats(&st);
                    println!(
                        "{:.2}s, {} frames, dropped {}, audio buffers {} (dropped {}), finalize {:.0}ms, {} bytes\n{}",
                        st.seconds,
                        st.frames,
                        st.dropped,
                        st.audio,
                        st.audio_dropped,
                        st.finalize_ms,
                        std::fs::metadata(&st.path).map(|m| m.len()).unwrap_or(0),
                        st.path.display()
                    );
                }
                Err(e) => println!("stop 실패: {e}"),
            }
        }
        Err(e) => println!("start 실패: {e}"),
    }
}

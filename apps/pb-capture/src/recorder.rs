//! 녹화 엔진 (영상)
//!
//! Windows.Graphics.Capture(모니터) → GPU에서 영역 잘라내기(CopySubresourceRegion)
//! → Media Foundation Sink Writer(하드웨어 H.264) → MP4.
//!
//! - CPU로 픽셀을 복사하지 않는다 (성능 목표 §8).
//! - 화면이 바뀔 때마다 프레임을 받는다 (모니터 주사율까지, 가변 fps). 타임스탬프는 캡처 시각 그대로.
//! - 편집기 프레임 이동을 위해 키프레임 간격을 짧게(0.5초), B-프레임 없음.
//!
//! 시작 지연 숨기기 (장치·캡처·인코더 준비에 합쳐서 0.5~0.9초가 걸림):
//! 1. `prepare`: 녹화 모드에 들어가 사용자가 영역을 드래그하는 동안, 백그라운드에서 D3D 장치와
//!    캡처 세션을 미리 만들고 캡처를 시작해 둔다 (이때 들어오는 프레임은 버림).
//! 2. `Pending::start`: 영역이 정해지면 즉시 잘라내기를 시작해 텍스처 링에 쌓고,
//!    인코더(Sink Writer)는 다른 스레드에서 만든다.
//! 3. 인코더가 준비되면 쌓인 프레임부터 순서대로 기록한다 → 놓은 순간부터 빠짐없이 녹화.
//!
//! 링 슬롯은 인코더가 샘플을 다 쓰면(tracked sample 콜백) 돌아온다. 빈 슬롯이 없으면 그 프레임은 버리고 dropped로 센다.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Shell::FOLDERID_Videos;
use windows::core::*;

use crate::audio;
use crate::metrics;
use crate::util;

const KEYFRAME_SEC: f64 = 0.5;
/// 텍스처 링에 쓸 GPU 메모리 상한 (인코더 준비 전 프레임을 쌓아 두는 용도)
const RING_BUDGET_BYTES: u64 = 96 * 1024 * 1024;
const RING_MIN: usize = 4;
const RING_MAX: usize = 32;

/// 스레드 사이로 COM 포인터를 넘기기 위한 포장.
/// SAFETY: D3D11 장치는 멀티스레드 보호를 켰고, MF 객체는 free-threaded다.
struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}

#[derive(Default)]
struct Stats {
    frames: AtomicU64,
    dropped: AtomicU64,
    errors: AtomicU64,
    queued_max: AtomicU64,
    /// 기록한 소리 샘플 수 (무음 채움 포함) / 그중 무음 채움
    audio_samples: AtomicU64,
    audio_filled: AtomicU64,
}

struct Writer {
    w: IMFSinkWriter,
    video: u32,
    audio: Option<u32>,
}

struct Armed {
    crop: D3D11_BOX,
    ring: Vec<ID3D11Texture2D>,
    busy: Arc<Vec<AtomicBool>>,
    writer: Option<Writer>,
    /// 인코더 준비 전에 잘라 둔 프레임 (슬롯, 캡처 시각)
    pending: VecDeque<(usize, i64)>,
    frame_dur: i64,
    /// 녹화 시작 시각 (영역을 정한 순간, QPC 100ns). 영상·소리 공통 기준
    t0: i64,
    last_t: i64,
}

struct Enc {
    ctx: ID3D11DeviceContext,
    armed: Option<Armed>,
    /// 영역이 정해지기 전 마지막으로 받은 프레임. WGC는 화면이 바뀔 때만 프레임을 주므로,
    /// 정지 화면에서 녹화를 시작하면 이 프레임이 첫 프레임이 된다.
    last: Option<Direct3D11CaptureFrame>,
    finished: bool,
}

// SAFETY: Enc는 항상 Mutex를 거쳐 한 스레드씩만 쓴다. D3D11 장치는 멀티스레드 보호를 켰고
// (ID3D11Multithread), Media Foundation Sink Writer는 free-threaded 객체다.
unsafe impl Send for Enc {}

struct Shared {
    enc: Mutex<Enc>,
    stats: Stats,
    /// 녹화 시작 시각 (0 = 아직 영역 미정). 소리 스레드가 본다.
    t0: AtomicI64,
}

/// 소리 녹음 스레드
struct AudioThread {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AudioThread {
    fn finish(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 캡처가 돌고 있는 준비 상태 (영역 미정)
struct Prepared {
    dev: ID3D11Device,
    mon: RECT,
    hz: u32,
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    token: i64,
    shared: Arc<Shared>,
    /// 인코더 예열 스레드 (실제 인코더 생성 전에 기다린다)
    warm: Option<JoinHandle<()>>,
    /// 시스템 소리 (재생 장치가 없으면 None)
    audio: Option<AudioThread>,
    t_ready: f64,
}
unsafe impl Send for Prepared {}

impl Drop for Prepared {
    fn drop(&mut self) {
        if let Some(a) = self.audio.as_ref() {
            a.stop.store(true, Ordering::Release);
        }
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// `prepare`가 돌려주는 핸들. 영역이 정해지면 `start`.
pub struct Pending {
    hmon: HMONITOR,
    handle: JoinHandle<Result<SendBox<Prepared>>>,
    t: Instant,
}

pub struct Recorder {
    prep: Prepared,
    writer_thread: Option<JoinHandle<()>>,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps_hint: u32,
    started: Instant,
}

pub struct RecStats {
    pub path: PathBuf,
    pub seconds: f64,
    pub frames: u64,
    pub dropped: u64,
    pub errors: u64,
    pub queued_max: u64,
    pub audio_sec: f64,
    pub audio_filled_sec: f64,
    pub finalize_ms: f64,
    pub width: u32,
    pub height: u32,
    pub fps_hint: u32,
}

/// 슬롯 반납 콜백: 샘플 참조가 모두 풀리면 호출된다.
#[implement(IMFAsyncCallback)]
struct SlotRelease {
    busy: Arc<Vec<AtomicBool>>,
    slot: usize,
}

impl IMFAsyncCallback_Impl for SlotRelease_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Invoke(&self, _result: Ref<IMFAsyncResult>) -> Result<()> {
        self.busy[self.slot].store(false, Ordering::Release);
        Ok(())
    }
}

static MF_STARTED: std::sync::Once = std::sync::Once::new();

pub(crate) fn mf_startup() {
    MF_STARTED.call_once(|| unsafe {
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            metrics::log(&format!("MFStartup 실패: {e}"));
        }
    });
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut dev = None;
    let mut ctx = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
    }
    let dev = dev.unwrap();
    let ctx = ctx.unwrap();
    // MF가 다른 스레드에서 같은 장치를 쓰므로 멀티스레드 보호
    let mt: ID3D11Multithread = dev.cast()?;
    unsafe {
        let _ = mt.SetMultithreadProtected(true);
    }
    Ok((dev, ctx))
}

/// (모니터 핸들, 모니터 영역, 주사율)
pub fn monitor_info(hmon: HMONITOR) -> (RECT, u32) {
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let _ = GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let hz = if EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            dm.dmDisplayFrequency.max(30)
        } else {
            60
        };
        (mi.monitorInfo.rcMonitor, hz)
    }
}

pub fn monitor_of_rect(region: &RECT) -> HMONITOR {
    unsafe { MonitorFromRect(region, MONITOR_DEFAULTTONEAREST) }
}

pub fn monitor_of_point(x: i32, y: i32) -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) }
}

fn set_size(t: &IMFMediaType, key: &GUID, a: u32, b: u32) -> Result<()> {
    unsafe { t.SetUINT64(key, ((a as u64) << 32) | b as u64) }
}

fn create_writer(dev: &ID3D11Device, path: &std::path::Path, w: u32, h: u32, fps: u32, with_audio: bool) -> Result<Writer> {
    mf_startup();
    unsafe {
        let mut token = 0u32;
        let mut mgr: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
        let mgr = mgr.unwrap();
        mgr.ResetDevice(dev, token)?;

        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 4)?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &mgr)?;

        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attrs)?;

        // 출력: H.264 High
        let bitrate = ((w as f64 * h as f64 * fps as f64 * 0.2) as u64).clamp(8_000_000, 200_000_000) as u32;
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        set_size(&out, &MF_MT_FRAME_SIZE, w, h)?;
        set_size(&out, &MF_MT_FRAME_RATE, fps, 1)?;
        set_size(&out, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;
        let stream = writer.AddStream(&out)?;

        // 입력: BGRA (D3D 텍스처)
        let inp = MFCreateMediaType()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_ARGB32)?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        set_size(&inp, &MF_MT_FRAME_SIZE, w, h)?;
        set_size(&inp, &MF_MT_FRAME_RATE, fps, 1)?;
        set_size(&inp, &MF_MT_PIXEL_ASPECT_RATIO, 1, 1)?;

        let mut enc: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut enc, 3)?;
        let enc = enc.unwrap();
        let gop = ((fps as f64 * KEYFRAME_SEC).round() as u32).max(1);
        enc.SetUINT32(&CODECAPI_AVEncMPVGOPSize, gop)?;
        enc.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
        enc.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)?;
        writer.SetInputMediaType(stream, &inp, &enc)?;

        // 소리: 48kHz 스테레오 16비트 PCM → AAC 192kbps
        let audio = if with_audio {
            match add_audio_stream(&writer) {
                Ok(i) => Some(i),
                Err(e) => {
                    metrics::log(&format!("rec 소리 스트림 추가 실패 (영상만 녹화): {e}"));
                    None
                }
            }
        } else {
            None
        };
        writer.BeginWriting()?;
        metrics::log(&format!(
            "rec writer: {w}x{h} fps_hint {fps} bitrate {:.0}Mbps gop {gop} audio {}",
            bitrate as f64 / 1e6,
            audio.is_some()
        ));
        Ok(Writer {
            w: writer,
            video: stream,
            audio,
        })
    }
}

pub(crate) fn pcm_type() -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, audio::RATE)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, audio::CHANNELS)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, audio::CHANNELS * 2)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, audio::RATE * audio::CHANNELS * 2)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        Ok(t)
    }
}

/// Sink Writer에 AAC 소리 스트림을 붙인다 (입력은 `pcm_type`).
pub(crate) fn add_audio_stream(writer: &IMFSinkWriter) -> Result<u32> {
    unsafe {
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, audio::RATE)?;
        out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, audio::CHANNELS)?;
        out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000)?; // 192kbps
        let i = writer.AddStream(&out)?;
        writer.SetInputMediaType(i, &pcm_type()?, None)?;
        Ok(i)
    }
}

/// PCM 샘플을 기록한다. `start`는 첫 샘플 위치 (녹화 시작 기준 샘플 수).
pub(crate) fn write_pcm(writer: &IMFSinkWriter, stream: u32, start: i64, pcm: &[i16]) -> Result<()> {
    if pcm.is_empty() {
        return Ok(());
    }
    unsafe {
        let bytes = (pcm.len() * 2) as u32;
        let buf = MFCreateMemoryBuffer(bytes)?;
        let mut p: *mut u8 = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, bytes as usize);
        buf.Unlock()?;
        buf.SetCurrentLength(bytes)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buf)?;
        let frames = (pcm.len() / audio::CHANNELS as usize) as i64;
        sample.SetSampleTime(audio::samples_to_hns(start))?;
        sample.SetSampleDuration(audio::samples_to_hns(start + frames) - audio::samples_to_hns(start))?;
        writer.WriteSample(stream, &sample)?;
    }
    Ok(())
}

/// 소리 녹음 루프. 영역이 정해지기 전(t0 = 0)에는 받은 소리를 버린다.
///
/// loopback은 소리가 안 날 때 패킷을 주지 않으므로 타임라인을 직접 관리한다:
/// - `pos`: 지금까지 타임라인에 올린 샘플 수 (녹화 시작 기준)
/// - 패킷이 `pos`보다 늦게 시작하면 그 사이를 무음으로 채우고, 일찍 시작하면 겹친 앞부분을 버린다.
/// - 한동안 패킷이 없으면 (지금 - 여유) 까지 무음으로 채운다.
fn audio_loop(lb: audio::Loopback, shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    const FRAME: usize = audio::CHANNELS as usize;
    let lag = audio::hns_to_samples(1_000_000); // 100ms 여유
    let mut pos: i64 = 0;
    let mut buf: Vec<i16> = Vec::new();
    let mut buf_start: i64 = 0;
    let mut errors = 0;
    loop {
        let stopping = stop.load(Ordering::Acquire);
        let t0 = shared.t0.load(Ordering::Acquire);
        let r = lb.read(|qpc, pcm| {
            if t0 == 0 {
                return;
            }
            let start = audio::hns_to_samples(qpc - t0);
            let frames = (pcm.len() / FRAME) as i64;
            if start > pos + audio::hns_to_samples(200_000) {
                // 20ms 넘게 비었으면 무음
                let gap = (start - pos) as usize;
                buf.resize(buf.len() + gap * FRAME, 0);
                shared.stats.audio_filled.fetch_add(gap as u64, Ordering::Relaxed);
                pos = start;
            }
            let skip = (pos - start).clamp(0, frames);
            buf.extend_from_slice(&pcm[skip as usize * FRAME..]);
            pos += frames - skip;
        });
        if let Err(e) = r {
            if errors < 3 {
                metrics::log(&format!("rec 소리 읽기 오류: {e}"));
            }
            errors += 1;
        }
        if t0 != 0 {
            // 소리가 안 나는 동안: 지금 - 여유 까지 무음
            let now = audio::hns_to_samples(qpc_now_100ns() - t0);
            let until = if stopping { now } else { now - lag };
            if until > pos {
                let gap = (until - pos) as usize;
                buf.resize(buf.len() + gap * FRAME, 0);
                shared.stats.audio_filled.fetch_add(gap as u64, Ordering::Relaxed);
                pos = until;
            }
            // 인코더가 준비됐으면 모아 둔 소리를 기록
            if !buf.is_empty() {
                let enc = shared.enc.lock().unwrap();
                if let Some(Writer { w, audio: Some(i), .. }) = enc.armed.as_ref().and_then(|a| a.writer.as_ref()) {
                    match write_pcm(w, *i, buf_start, &buf) {
                        Ok(()) => {
                            shared
                                .stats
                                .audio_samples
                                .fetch_add((buf.len() / FRAME) as u64, Ordering::Relaxed);
                        }
                        Err(e) => {
                            if errors < 3 {
                                metrics::log(&format!("rec 소리 기록 오류: {e}"));
                            }
                            errors += 1;
                        }
                    }
                    buf_start += (buf.len() / FRAME) as i64;
                    buf.clear();
                }
            }
        }
        if stopping {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// 링 슬롯의 프레임을 인코더에 넣는다.
fn write_slot(a: &mut Armed, slot: usize, ts: i64) -> Result<()> {
    let Some(Writer { w: writer, video: stream, .. }) = a.writer.as_ref() else {
        return Err(Error::new(E_UNEXPECTED, "writer 없음"));
    };
    unsafe {
        let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &a.ring[slot], 0, false)?;
        let b2: IMF2DBuffer = buf.cast()?;
        buf.SetCurrentLength(b2.GetContiguousLength()?)?;

        let tracked = MFCreateTrackedSample()?;
        let sample: IMFSample = tracked.cast()?;
        sample.AddBuffer(&buf)?;
        // 같은 시각이 두 번 나오지 않게 (영역 확정 직전에 찍힌 프레임은 0으로)
        let rel = (ts - a.t0).max(a.last_t + 1);
        a.last_t = rel;
        sample.SetSampleTime(rel)?;
        sample.SetSampleDuration(a.frame_dur)?;
        let cb: IMFAsyncCallback = SlotRelease {
            busy: a.busy.clone(),
            slot,
        }
        .into();
        tracked.SetAllocator(&cb, None)?;
        writer.WriteSample(*stream, &sample)?;
    }
    Ok(())
}

/// 현재 시각 (SystemRelativeTime과 같은 QPC 기준, 100ns 단위)
fn qpc_now_100ns() -> i64 {
    let mut c = 0i64;
    let mut f = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut c);
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
    }
    (c as i128 * 10_000_000 / f.max(1) as i128) as i64
}

/// 캡처 프레임을 잘라 링에 넣고, 인코더가 있으면 기록, 없으면 대기열에 쌓는다.
fn push_frame(stats: &Stats, ctx: &ID3D11DeviceContext, a: &mut Armed, frame: &Direct3D11CaptureFrame, ts: i64) {
    let Some(slot) = (0..a.ring.len()).find(|&i| {
        a.busy[i]
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }) else {
        stats.dropped.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let result = (|| -> Result<()> {
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let src: ID3D11Texture2D = unsafe { access.GetInterface()? };
        unsafe {
            ctx.CopySubresourceRegion(&a.ring[slot], 0, 0, 0, 0, &src, 0, Some(&a.crop));
        }
        if a.writer.is_some() {
            write_slot(a, slot, ts)
        } else {
            a.pending.push_back((slot, ts));
            stats.queued_max.fetch_max(a.pending.len() as u64, Ordering::Relaxed);
            Ok(())
        }
    })();
    match &result {
        Ok(()) => {
            stats.frames.fetch_add(1, Ordering::Relaxed);
        }
        Err(e) => {
            a.busy[slot].store(false, Ordering::Release);
            if stats.errors.fetch_add(1, Ordering::Relaxed) < 5 {
                metrics::log(&format!("rec frame 오류: {e}"));
            }
        }
    }
}

fn on_frame(shared: &Shared, pool: &Direct3D11CaptureFramePool) -> Result<()> {
    let frame = pool.TryGetNextFrame()?;
    let ts = frame.SystemRelativeTime()?.duration;
    let mut enc = shared.enc.lock().unwrap();
    let Enc { ctx, armed, last, finished } = &mut *enc;
    if *finished {
        let _ = frame.Close();
        return Ok(());
    }
    match armed.as_mut() {
        Some(a) => {
            push_frame(&shared.stats, ctx, a, &frame, ts);
            let _ = frame.Close();
        }
        None => {
            // 아직 영역 미정: 마지막 프레임만 들고 있는다 (풀 버퍼 2개 중 1개)
            if let Some(old) = last.replace(frame) {
                let _ = old.Close();
            }
        }
    }
    Ok(())
}

fn prepare_blocking(hmon: HMONITOR) -> Result<Prepared> {
    let t = Instant::now();
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let (mon, hz) = monitor_info(hmon);
    let (dev, ctx) = create_device()?;
    let dxgi: IDXGIDevice = dev.cast()?;
    let rt_dev: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(hmon)? };
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &rt_dev,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        item.Size()?,
    )?;
    let shared = Arc::new(Shared {
        enc: Mutex::new(Enc {
            ctx,
            armed: None,
            last: None,
            finished: false,
        }),
        stats: Stats::default(),
        t0: AtomicI64::new(0),
    });
    // 시스템 소리: 미리 열어 두고 영역이 정해지기 전까지는 버린다
    let audio = match audio::Loopback::open() {
        Ok(lb) => {
            let stop = Arc::new(AtomicBool::new(false));
            let (sh, st) = (shared.clone(), stop.clone());
            let lb = SendBox(lb);
            Some(AudioThread {
                stop,
                handle: Some(std::thread::spawn(move || {
                    let lb = lb;
                    unsafe {
                        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                    }
                    audio_loop(lb.0, sh, st)
                })),
            })
        }
        Err(e) => {
            metrics::log(&format!("rec 소리 장치 열기 실패 (영상만 녹화): {e}"));
            None
        }
    };
    let with_audio = audio.is_some();
    let s2 = shared.clone();
    let token = pool.FrameArrived(&TypedEventHandler::new(move |sender: Ref<Direct3D11CaptureFramePool>, _| {
        if let Some(p) = sender.as_ref() {
            let _ = on_frame(&s2, p);
        }
        Ok(())
    }))?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsCursorCaptureEnabled(true);
    // 노란 캡처 테두리 끄기 (지원하는 Windows에서만)
    let _ = session.SetIsBorderRequired(false);
    // 기본 갱신 간격 제한을 풀어 모니터 주사율까지 받기 (지원하는 Windows에서만)
    let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { duration: 10_000 });
    session.StartCapture()?;
    // 인코더를 작은 크기로 한 번 만들어 버린다: DLL·하드웨어 인코더 초기화를 드래그하는 동안 끝내서
    // (캡처 준비와 동시에 하면 서로 느려지므로 캡처를 시작한 뒤에)
    // 실제 인코더 생성(영역이 정해진 뒤)을 빠르게 한다.
    let warm = Some({
        let dev = SendBox(dev.clone());
        std::thread::spawn(move || {
            let dev = dev;
            let t = Instant::now();
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let path = crate::handoff::temp_dir().join(format!("warm-{}.mp4", std::process::id()));
            let r = create_writer(&dev.0, &path, 640, 352, 60, with_audio);
            drop(r);
            let _ = std::fs::remove_file(&path);
            metrics::log(&format!("rec encoder warm-up {:.1}ms", metrics::ms(t)));
        })
    });
    Ok(Prepared {
        dev,
        mon,
        hz,
        session,
        pool,
        token,
        shared,
        warm,
        audio,
        t_ready: metrics::ms(t),
    })
}

/// 녹화 준비를 백그라운드에서 시작한다. `hmon`은 녹화할 가능성이 높은 모니터.
pub fn prepare(hmon: HMONITOR) -> Pending {
    let hm = SendBox(hmon);
    Pending {
        hmon,
        handle: std::thread::spawn(move || {
            let hm = hm;
            prepare_blocking(hm.0).map(SendBox)
        }),
        t: Instant::now(),
    }
}

impl Pending {
    /// 영역이 정해졌다. `region`은 화면 좌표.
    pub fn start(self, region: RECT) -> Result<Recorder> {
        self.start_to(region, None)
    }

    /// `start`와 같고, `path`를 주면 기본 폴더(동영상\pb-capture) 대신 그 파일에 기록한다.
    pub fn start_to(self, region: RECT, path: Option<PathBuf>) -> Result<Recorder> {
        let t = Instant::now();
        let target = monitor_of_rect(&region);
        let waited_from = metrics::ms(self.t);
        let prep = self
            .handle
            .join()
            .map_err(|_| Error::new(E_FAIL, "녹화 준비 스레드 오류"))??
            .0;
        let t_join = metrics::ms(t);
        // 준비한 모니터와 다르면 다시 준비 (느린 경로)
        let prep = if target != self.hmon {
            metrics::log("rec: 준비한 모니터와 달라서 다시 준비");
            drop(prep);
            prepare_blocking(target)?
        } else {
            prep
        };
        metrics::log(&format!(
            "rec prepare: ready in {:.1}ms, waited {:.1}ms at release ({:.0}ms after prepare began)",
            prep.t_ready, t_join, waited_from
        ));
        Recorder::arm(prep, region, path)
    }
}

/// 녹화 기본 폴더 (동영상\pb-capture)
pub fn videos_dir() -> PathBuf {
    util::known_folder(&FOLDERID_Videos, "Videos").join("pb-capture")
}

/// 녹화될 실제 영역 (모니터 안으로 자르고 짝수 크기로 맞춘 것). 녹화 프로세스와 같은 규칙.
pub fn effective_region(region: &RECT) -> RECT {
    let (mon, _) = monitor_info(monitor_of_rect(region));
    let r = util::rect_intersect(region, &mon);
    RECT {
        left: r.left,
        top: r.top,
        right: r.left + (util::rect_w(&r) & !1),
        bottom: r.top + (util::rect_h(&r) & !1),
    }
}

impl Recorder {
    fn arm(mut prep: Prepared, region: RECT, path: Option<PathBuf>) -> Result<Recorder> {
        let t = Instant::now();
        let mon = prep.mon;
        let r = util::rect_intersect(&region, &mon);
        // H.264는 짝수 크기가 필요
        let w = (util::rect_w(&r) as u32) & !1;
        let h = (util::rect_h(&r) as u32) & !1;
        if w < 16 || h < 16 {
            return Err(Error::new(E_INVALIDARG, "녹화 영역이 너무 작아요"));
        }
        let crop = D3D11_BOX {
            left: (r.left - mon.left) as u32,
            top: (r.top - mon.top) as u32,
            front: 0,
            right: (r.left - mon.left) as u32 + w,
            bottom: (r.top - mon.top) as u32 + h,
            back: 1,
        };
        let n = std::env::var("CM_RING")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(((RING_BUDGET_BYTES / (w as u64 * h as u64 * 4)) as usize).clamp(RING_MIN, RING_MAX));
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            ..Default::default()
        };
        let ring = (0..n)
            .map(|_| {
                let mut tex = None;
                unsafe { prep.dev.CreateTexture2D(&desc, None, Some(&mut tex))? };
                Ok(tex.unwrap())
            })
            .collect::<Result<Vec<_>>>()?;

        let path = path.unwrap_or_else(|| {
            let dir = videos_dir();
            let _ = std::fs::create_dir_all(&dir);
            util::unique_path(&dir, "rec", "mp4")
        });
        let hz = prep.hz;

        // 지금부터 프레임을 잘라 쌓는다. 첫 프레임은 놓은 순간의 화면 (= 마지막으로 받은 프레임)
        {
            let mut enc = prep.shared.enc.lock().unwrap();
            let t0 = qpc_now_100ns();
            let mut a = Armed {
                crop,
                ring,
                busy: Arc::new((0..n).map(|_| AtomicBool::new(false)).collect()),
                writer: None,
                pending: VecDeque::new(),
                frame_dur: 10_000_000 / hz as i64,
                t0,
                last_t: -1,
            };
            if let Some(f) = enc.last.take() {
                push_frame(&prep.shared.stats, &enc.ctx, &mut a, &f, t0);
                let _ = f.Close();
            }
            enc.armed = Some(a);
            prep.shared.t0.store(t0, Ordering::Release);
        }
        let t_armed = metrics::ms(t);

        // 인코더는 다른 스레드에서 만들고, 준비되면 쌓인 프레임부터 기록
        let shared = prep.shared.clone();
        let dev = SendBox(prep.dev.clone());
        let p2 = path.clone();
        let warm = SendBox(prep.warm.take());
        let with_audio = prep.audio.is_some();
        let writer_thread = std::thread::spawn(move || {
            let dev = dev;
            let t = Instant::now();
            if let Some(h) = warm.0 {
                let _ = h.join();
            }
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            match create_writer(&dev.0, &p2, w, h, hz, with_audio) {
                Ok(wr) => {
                    let mut enc = shared.enc.lock().unwrap();
                    let queued;
                    if let Some(a) = enc.armed.as_mut() {
                        a.writer = Some(wr);
                        queued = a.pending.len();
                        while let Some((slot, ts)) = a.pending.pop_front() {
                            if let Err(e) = write_slot(a, slot, ts) {
                                a.busy[slot].store(false, Ordering::Release);
                                shared.stats.errors.fetch_add(1, Ordering::Relaxed);
                                metrics::log(&format!("rec 대기 프레임 기록 오류: {e}"));
                            }
                        }
                    } else {
                        queued = 0;
                    }
                    metrics::log(&format!(
                        "rec writer ready in {:.1}ms, flushed {queued} queued frames",
                        metrics::ms(t)
                    ));
                }
                Err(e) => {
                    metrics::log(&format!("rec writer 생성 실패: {e}"));
                    shared.stats.errors.fetch_add(1, Ordering::Relaxed);
                }
            }
        });

        metrics::log(&format!(
            "rec armed: {}x{} on monitor {}x{} @{}Hz, ring {n}, arm {:.1}ms → {}",
            w,
            h,
            util::rect_w(&mon),
            util::rect_h(&mon),
            hz,
            t_armed,
            path.display()
        ));
        Ok(Recorder {
            prep,
            writer_thread: Some(writer_thread),
            path,
            width: w,
            height: h,
            fps_hint: hz,
            started: Instant::now(),
        })
    }

    pub fn stop(mut self) -> RecStats {
        let seconds = self.started.elapsed().as_secs_f64();
        let _ = self.prep.pool.RemoveFrameArrived(self.prep.token);
        let _ = self.prep.session.Close();
        // 인코더가 아직 만들어지는 중이면 기다린다 (쌓인 프레임까지 기록)
        if let Some(h) = self.writer_thread.take() {
            let _ = h.join();
        }
        // 소리: 지금까지 받은 것을 기록하고 끝낸다 (마무리 전에)
        if let Some(a) = self.prep.audio.as_mut() {
            a.finish();
        }
        let t = Instant::now();
        {
            let mut enc = self.prep.shared.enc.lock().unwrap();
            enc.finished = true;
            if let Some(a) = enc.armed.as_mut() {
                if let Some(wr) = a.writer.as_ref() {
                    unsafe {
                        if let Err(e) = wr.w.Finalize() {
                            metrics::log(&format!("rec finalize 오류: {e}"));
                        }
                    }
                }
            }
            // 링·인코더 해제. D3D11은 해제를 미루므로 비워 줘야 메모리가 바로 돌아온다
            enc.armed = None;
            if let Some(f) = enc.last.take() {
                let _ = f.Close();
            }
            unsafe {
                enc.ctx.ClearState();
                enc.ctx.Flush();
            }
        }
        let st = &self.prep.shared.stats;
        RecStats {
            path: self.path.clone(),
            seconds,
            frames: st.frames.load(Ordering::Relaxed),
            dropped: st.dropped.load(Ordering::Relaxed),
            errors: st.errors.load(Ordering::Relaxed),
            queued_max: st.queued_max.load(Ordering::Relaxed),
            audio_sec: st.audio_samples.load(Ordering::Relaxed) as f64 / audio::RATE as f64,
            audio_filled_sec: st.audio_filled.load(Ordering::Relaxed) as f64 / audio::RATE as f64,
            finalize_ms: metrics::ms(t),
            width: self.width,
            height: self.height,
            fps_hint: self.fps_hint,
        }
    }
}

/// `--rec-test <초> [x y w h]`: UI 없이 영역을 녹화해 파이프라인을 점검한다.
/// 1회차는 준비 시간이 그대로 드러나고, 2회차는 사용자가 드래그하는 동안 준비가 끝난 상황을 흉내 낸다.
pub fn run_test(args: &[String]) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let secs: f64 = args.first().and_then(|s| s.parse().ok()).unwrap_or(3.0);
    let n: Vec<i32> = args.iter().skip(1).filter_map(|s| s.parse().ok()).collect();
    let region = if n.len() == 4 {
        RECT {
            left: n[0],
            top: n[1],
            right: n[0] + n[2],
            bottom: n[1] + n[3],
        }
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        }
    };
    metrics::log(&format!("rec-test mem before: {}", metrics::memory_summary()));
    for round in 1..=3 {
        metrics::log(&format!("rec-test round {round}: {secs}s region {region:?}"));
        let pending = prepare(monitor_of_rect(&region));
        if round >= 2 {
            // 드래그하는 시간 흉내
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
        let t = Instant::now();
        match pending.start(region) {
            Ok(r) => {
                metrics::log(&format!("rec-test: release → armed {:.1}ms", metrics::ms(t)));
                std::thread::sleep(std::time::Duration::from_secs_f64(secs));
                let st = r.stop();
                metrics::log(&format!(
                    "rec-test done: {:.2}s, {} frames ({:.1} fps), dropped {}, errors {}, queued max {}, audio {:.2}s (fill {:.2}s), finalize {:.0}ms, {}x{} @{}Hz → {} ({} bytes)",
                    st.seconds,
                    st.frames,
                    st.frames as f64 / st.seconds.max(0.001),
                    st.dropped,
                    st.errors,
                    st.queued_max,
                    st.audio_sec,
                    st.audio_filled_sec,
                    st.finalize_ms,
                    st.width,
                    st.height,
                    st.fps_hint,
                    st.path.display(),
                    std::fs::metadata(&st.path).map(|m| m.len()).unwrap_or(0)
                ));
            }
            Err(e) => metrics::log(&format!("rec-test start 실패: {e}")),
        }
        metrics::log(&format!("rec-test mem after round {round}: {}", metrics::memory_summary()));
    }
    std::thread::sleep(std::time::Duration::from_secs(3));
    metrics::log(&format!("rec-test mem +3s: {}", metrics::memory_summary()));
}

/// `--rec-host <x> <y>`: 녹화 전용 프로세스.
///
/// 트레이가 녹화 모드에 들어가면 띄운다. 곧바로 (x, y)가 있는 모니터로 녹화를 준비하고,
/// 표준 입력으로 명령을 받는다:
/// - `start l t r b` → 영역 녹화 시작
/// - `stop` 또는 입력 끝(트레이 종료 포함) → 녹화 중이면 마무리해 저장, 아니면 그냥 종료
/// - `cancel` → 저장 없이 종료
///
/// 녹화가 끝나면 프로세스가 끝나므로, GPU 드라이버·Media Foundation이 잡고 있던 메모리가
/// 트레이에 남지 않는다 (같은 프로세스에서 녹화하면 녹화 1회 후 140~210MB가 남았음).
pub fn run_host(args: &[String]) {
    use std::io::BufRead;
    let t = Instant::now();
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let n: Vec<i32> = args.iter().filter_map(|s| s.parse().ok()).collect();
    let (x, y) = (n.first().copied().unwrap_or(0), n.get(1).copied().unwrap_or(0));
    let mut pending = Some(prepare(monitor_of_point(x, y)));
    let mut rec: Option<Recorder> = None;
    metrics::log(&format!("rec-host: up, preparing ({:.1}ms)", metrics::ms(t)));

    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    loop {
        let line = match lines.next() {
            Some(Ok(l)) => l,
            _ => "stop".to_string(), // 트레이가 사라짐
        };
        let mut it = line.split_whitespace();
        match it.next() {
            Some("start") => {
                let v: Vec<i32> = it.filter_map(|s| s.parse().ok()).collect();
                let (Some(p), true) = (pending.take(), v.len() == 4) else { continue };
                let region = RECT {
                    left: v[0],
                    top: v[1],
                    right: v[2],
                    bottom: v[3],
                };
                let t = Instant::now();
                match p.start(region) {
                    Ok(r) => {
                        metrics::log(&format!("rec-host: release → armed {:.1}ms", metrics::ms(t)));
                        rec = Some(r);
                    }
                    Err(e) => {
                        metrics::log(&format!("rec start 실패: {e}"));
                        util::message_box(&format!("녹화를 시작하지 못했어요.
{e}"));
                        break;
                    }
                }
            }
            Some("stop") => {
                if let Some(r) = rec.take() {
                    let st = r.stop();
                    metrics::log(&format!(
                        "rec stop: {:.2}s, {} frames ({:.1} fps avg, monitor {}Hz), dropped {}, errors {}, queued max {}, audio {:.2}s (silence fill {:.2}s), finalize {:.0}ms, {}x{} → {}",
                        st.seconds,
                        st.frames,
                        st.frames as f64 / st.seconds.max(0.001),
                        st.fps_hint,
                        st.dropped,
                        st.errors,
                        st.queued_max,
                        st.audio_sec,
                        st.audio_filled_sec,
                        st.finalize_ms,
                        st.width,
                        st.height,
                        st.path.display()
                    ));
                    metrics::log(&format!("rec-host before exit: {}", metrics::memory_summary()));
                    // 바로 편집기로 연다 (트레이가 정지 단축키를 받을 때 창 활성화를 허용해 둠)
                    // 편집기가 떠 있으면 거기로 (히스토리에 추가), 없으면 새로 띄운다
                    let now = crate::handoff::unix_ms().to_string();
                    let size = format!("{}x{}", st.width, st.height);
                    let cmd = format!("video	{}	{size}	{now}", st.path.display());
                    let args = [
                        "--edit-video".into(),
                        st.path.clone().into_os_string(),
                        "--size".into(),
                        size.into(),
                        "--t".into(),
                        now.into(),
                    ];
                    match crate::editor::open_or_spawn(&cmd, &args) {
                        Ok(_) => {}
                        Err(e) => {
                            metrics::log(&format!("편집기 실행 실패: {e}"));
                            let _ = std::process::Command::new("explorer")
                                .arg(format!("/select,{}", st.path.display()))
                                .spawn();
                        }
                    }
                }
                break;
            }
            Some("cancel") => break,
            _ => {}
        }
    }
    // 준비 중인 스레드를 기다리지 않고 끝낸다 (OS가 전부 회수)
    std::process::exit(0);
}

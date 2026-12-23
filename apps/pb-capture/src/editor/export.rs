//! 내보내기 (MP4 / GIF). 별도 스레드에서 처음부터 순서대로 디코딩하며 만든다.
//!
//! - 남긴 프레임을 편집기 목록 순서대로 (삭제한 프레임의 시간은 빠지고, 옮긴 프레임은 자기 표시 시간을 그대로 가진다).
//! - 속도: 프레임 표시 시간을 나눈다. 속도를 바꾸면 소리는 넣지 않는다 (음 높이가 바뀌므로).
//! - 크기: 면적 평균으로 줄인다 (확대는 하지 않음).
//! - 표시 객체: 화면과 같은 스프라이트를 원본 크기에서 합성한 뒤 줄인다.
//! - GIF: 0.02초보다 촘촘한 프레임은 합치고 (GIF 최소 간격), 바뀐 영역만 저장한다.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use windows::Win32::Media::MediaFoundation::*;
use windows::core::HSTRING;

use super::doc::Annot;
use super::raster::{self, Sprite};
use super::video::{Decoder, Index, read_audio};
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
    /// 초당 프레임 상한. 주면 그 간격마다 그 순간 보이는 프레임을 뽑는다 (연달아 같은 프레임은 하나로 합침).
    /// GIF는 1/100초 단위라 간격을 1/100초로 반올림한다 (50·33·25·20·10이 정확히 맞음).
    pub fps: Option<u32>,
}

/// 출력할 프레임과 시각: (원본 프레임 번호, 출력 시각, 길이) — 100ns
pub fn schedule(idx: &Index, keep: &[usize], speed: f32, fps: Option<u32>, kind: Kind) -> Vec<(usize, i64, i64)> {
    let mut list = Vec::with_capacity(keep.len());
    let mut t = 0i64;
    for &i in keep {
        let d = ((idx.dur(i) as f64 / speed as f64) as i64).max(1);
        list.push((i, t, d));
        t += d;
    }
    let Some(fps) = fps.filter(|&f| f > 0) else { return list };
    let end = t;
    let step = match kind {
        Kind::Gif => ((100.0 / fps as f64).round() as i64).max(2) * 100_000,
        Kind::Mp4 => (10_000_000 / fps as i64).max(1),
    };
    let mut out: Vec<(usize, i64, i64)> = Vec::new();
    let mut k = 0usize;
    let mut tick = 0i64;
    while tick < end {
        // 이 순간 보이는 프레임
        while k + 1 < list.len() && list[k + 1].1 <= tick {
            k += 1;
        }
        let i = list[k].0;
        match out.last_mut() {
            Some(last) if last.0 == i => last.2 += step,
            _ => out.push((i, tick, step)),
        }
        tick += step;
    }
    // 마지막 프레임은 원래 끝까지
    if let Some(last) = out.last_mut() {
        last.2 = (end - last.1).max(1);
    }
    out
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
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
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
    Job {
        kind,
        progress,
        cancel,
        done: rx,
    }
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

    // 출력 프레임과 시각
    let list = schedule(idx, &plan.keep, plan.speed, plan.fps, plan.kind);
    let end = list.last().map(|l| l.1 + l.2).unwrap_or(0);

    let sprites: Vec<(Sprite, &Annot)> = plan.annots.iter().filter_map(|a| raster::render(a).map(|s| (s, a))).collect();

    let mut sink: Box<dyn Sink> = match plan.kind {
        Kind::Mp4 => {
            // fps를 지정해 다시 뽑으면 프레임 시각이 원본과 어긋나므로 소리는 넣지 않는다
            let with_audio = plan.with_audio && idx.has_audio && (plan.speed - 1.0).abs() < 1e-3 && plan.fps.is_none();
            let pcm = if with_audio {
                match read_audio(&plan.src) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        metrics::log(&format!("export 소리 읽기 실패 (영상만): {e}"));
                        None
                    }
                }
            } else {
                None
            };
            let secs = (end as f64 / 1e7).max(0.001);
            let fps = (list.len() as f64 / secs).clamp(1.0, 240.0);
            Box::new(Mp4Sink::new(&out, plan.out_w, plan.out_h, fps, pcm, idx.clone()).map_err(|e| e.to_string())?)
        }
        Kind::Gif => Box::new(GifSink::new(&out, plan.out_w, plan.out_h)?),
    };

    let mut dec = Decoder::open(&plan.src, idx.clone()).map_err(|e| e.to_string())?;
    // 단계별 시간 (ms): 읽기 · 합성/축소 · 쓰기
    let (mut t_dec, mut t_img, mut t_out) = (0f64, 0f64, 0f64);
    for (k, &(i, t, d)) in list.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            drop(sink);
            let _ = std::fs::remove_file(&out);
            return Err("취소했어요".into());
        }
        let t1 = Instant::now();
        let px = fetch(&mut dec, idx, i)?;
        t_dec += metrics::ms(t1);
        let t1 = Instant::now();
        let parts: Vec<(&Sprite, egui::Vec2)> = sprites
            .iter()
            .filter(|(_, a)| a.visible_at(i))
            .map(|(s, _)| (s, egui::Vec2::ZERO))
            .collect();
        let comp = if parts.is_empty() { px } else { raster::composite(&px, idx.w, idx.h, &parts) };
        let scaled = resize(&comp, idx.w, idx.h, plan.out_w, plan.out_h);
        t_img += metrics::ms(t1);
        let t1 = Instant::now();
        sink.frame(&scaled, i, t, d)?;
        t_out += metrics::ms(t1);
        progress.store(((k + 1) * 1000 / list.len()) as u32, Ordering::Relaxed);
    }
    let t1 = Instant::now();
    sink.finish(end)?;
    t_out += metrics::ms(t1);
    metrics::log(&format!(
        "export {:?} {} frames {}x{}→{}x{}: decode {t_dec:.0}ms, compose/resize {t_img:.0}ms, write {t_out:.0}ms",
        plan.kind,
        list.len(),
        idx.w,
        idx.h,
        plan.out_w,
        plan.out_h
    ));
    Ok(out)
}

/// 원본 프레임 하나를 디코딩한다. 순서대로 가면 이어서 읽고, 순서를 바꾼 곳에서만 키프레임으로 이동한다.
fn fetch(dec: &mut Decoder, idx: &Index, i: usize) -> Result<Vec<u32>, String> {
    let near = dec.next.is_some_and(|n| n <= i && idx.key_before(i) <= n);
    if !near {
        dec.seek_to(i).map_err(|e| e.to_string())?;
    }
    while let Some((j, px)) = dec.read_next().map_err(|e| e.to_string())? {
        if j >= i {
            return Ok(px);
        }
    }
    Err(format!("{}번 프레임을 읽지 못했어요", i + 1))
}

// ---------- MP4 ----------

struct Mp4Sink {
    writer: IMFSinkWriter,
    video: u32,
    w: u32,
    h: u32,
    /// (스트림, 원본 소리 전체)
    audio: Option<(u32, Vec<i16>)>,
    index: Arc<Index>,
    abuf: Vec<i16>,
    abuf_start: i64,
    /// 넣을 때 NV12로 바꾼다 (`new_with`의 vfr)
    nv12: bool,
}

impl Mp4Sink {
    fn new(path: &Path, w: u32, h: u32, fps: f64, pcm: Option<Vec<i16>>, index: Arc<Index>) -> windows::core::Result<Mp4Sink> {
        Self::new_with(path, w, h, fps, pcm, index, false)
    }

    /// `vfr`: 프레임마다 길이가 다른 영상 (GIF). RGB32를 넣으면 중간의 색 변환이 일정한 속도로 프레임을 복제하므로
    /// NV12로 직접 바꿔서 인코더에 바로 넣는다.
    fn new_with(
        path: &Path,
        w: u32,
        h: u32,
        fps: f64,
        pcm: Option<Vec<i16>>,
        index: Arc<Index>,
        vfr: bool,
    ) -> windows::core::Result<Mp4Sink> {
        crate::recorder::mf_startup();
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.unwrap();
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attrs)?;

            let size = ((w as u64) << 32) | h as u64;
            let fr = ((fps.round() as u64) << 32) | 1;
            let bitrate = ((w as f64 * h as f64 * fps * 0.2) as u64).clamp(4_000_000, 100_000_000) as u32;
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, fr)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            let video = writer.AddStream(&out)?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, if vfr { &MFVideoFormat_NV12 } else { &MFVideoFormat_RGB32 })?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            // 양수 stride = 위에서 아래로 저장 (지정하지 않으면 RGB32는 아래에서 위로 해석됨)
            inp.SetUINT32(&MF_MT_DEFAULT_STRIDE, if vfr { w } else { w * 4 })?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, fr)?;
            if vfr {
                inp.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
                inp.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            }
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            // 편집기에서 다시 열 때 프레임 이동이 빠르도록 키프레임 0.5초 간격, B-프레임 없음
            let mut enc: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut enc, 2)?;
            let enc = enc.unwrap();
            enc.SetUINT32(&CODECAPI_AVEncMPVGOPSize, ((fps * 0.5).round() as u32).max(1))?;
            enc.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
            writer.SetInputMediaType(video, &inp, &enc)?;

            let audio = match pcm {
                Some(p) => match crate::recorder::add_audio_stream(&writer) {
                    Ok(i) => Some((i, p)),
                    Err(e) => {
                        metrics::log(&format!("export 소리 스트림 실패 (영상만): {e}"));
                        None
                    }
                },
                None => None,
            };
            writer.BeginWriting()?;
            Ok(Mp4Sink {
                writer,
                video,
                w,
                h,
                audio,
                index,
                abuf: Vec::new(),
                abuf_start: 0,
                nv12: vfr,
            })
        }
    }

    fn flush_audio(&mut self) -> Result<(), String> {
        if let Some((stream, _)) = &self.audio {
            crate::recorder::write_pcm(&self.writer, *stream, self.abuf_start, &self.abuf).map_err(|e| e.to_string())?;
            self.abuf_start += (self.abuf.len() / audio::CHANNELS as usize) as i64;
            self.abuf.clear();
        }
        Ok(())
    }
}

impl Sink for Mp4Sink {
    fn frame(&mut self, px: &[u32], i: usize, t: i64, dur: i64) -> Result<(), String> {
        unsafe {
            let nv12 = self.nv12.then(|| bgra_to_nv12(px, self.w as usize, self.h as usize));
            let bytes = match &nv12 {
                Some(v) => v.len() as u32,
                None => self.w * self.h * 4,
            };
            let buf = MFCreateMemoryBuffer(bytes).map_err(|e| e.to_string())?;
            let mut p: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(|e| e.to_string())?;
            match &nv12 {
                Some(v) => std::ptr::copy_nonoverlapping(v.as_ptr(), p, bytes as usize),
                None => std::ptr::copy_nonoverlapping(px.as_ptr() as *const u8, p, bytes as usize),
            }
            let _ = buf.Unlock();
            buf.SetCurrentLength(bytes).map_err(|e| e.to_string())?;
            let s = MFCreateSample().map_err(|e| e.to_string())?;
            s.AddBuffer(&buf).map_err(|e| e.to_string())?;
            s.SetSampleTime(t).map_err(|e| e.to_string())?;
            s.SetSampleDuration(dur).map_err(|e| e.to_string())?;
            self.writer.WriteSample(self.video, &s).map_err(|e| e.to_string())?;
        }
        // 이 프레임이 보이는 동안의 원본 소리를 이어 붙인다
        if let Some((_, pcm)) = &self.audio {
            let ch = audio::CHANNELS as usize;
            let o0 = audio::hns_to_samples(t);
            let len = (audio::hns_to_samples(t + dur) - o0).max(0) as usize;
            let s0 = audio::hns_to_samples(self.index.frames[i].ts).max(0) as usize;
            for k in 0..len {
                let at = (s0 + k) * ch;
                if at + ch <= pcm.len() {
                    self.abuf.extend_from_slice(&pcm[at..at + ch]);
                } else {
                    self.abuf.extend(std::iter::repeat_n(0i16, ch));
                }
            }
            if self.abuf.len() >= audio::RATE as usize / 10 * ch {
                self.flush_audio()?;
            }
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>, _end: i64) -> Result<(), String> {
        self.flush_audio()?;
        unsafe { self.writer.Finalize().map_err(|e| e.to_string()) }
    }
}

// ---------- GIF ----------

struct GifSink {
    enc: gif::Encoder<std::io::BufWriter<std::fs::File>>,
    w: u32,
    h: u32,
    /// 마지막으로 쓴 화면 (바뀐 영역 계산용)
    prev: Option<Vec<u32>>,
    /// 아직 쓰지 않은 프레임 (화면, 시작 시각 1/100초)
    pending: Option<(Vec<u32>, i64)>,
    /// 색 줄이기(가장 오래 걸림)를 여러 코어에서 하려고 모아 둔 프레임: (x, y, 너비, 높이, RGBA, 길이 1/100초)
    batch: Vec<(u16, u16, u16, u16, Vec<u8>, u16)>,
    threads: usize,
}

impl GifSink {
    fn new(path: &Path, w: u32, h: u32) -> Result<GifSink, String> {
        let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut enc = gif::Encoder::new(std::io::BufWriter::new(f), w as u16, h as u16, &[]).map_err(|e| e.to_string())?;
        enc.set_repeat(gif::Repeat::Infinite).map_err(|e| e.to_string())?;
        Ok(GifSink {
            enc,
            w,
            h,
            prev: None,
            pending: None,
            batch: Vec::new(),
            threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16),
        })
    }

    /// 모아 둔 프레임의 색을 나눠 줄이고 순서대로 쓴다
    fn flush(&mut self) -> Result<(), String> {
        let batch = std::mem::take(&mut self.batch);
        if batch.is_empty() {
            return Ok(());
        }
        let frames: Vec<gif::Frame<'static>> = std::thread::scope(|s| {
            let handles: Vec<_> = batch
                .into_iter()
                .map(|(x, y, fw, fh, mut rgba, delay)| {
                    s.spawn(move || {
                        let mut f = gif::Frame::from_rgba_speed(fw, fh, &mut rgba, 10);
                        f.left = x;
                        f.top = y;
                        f.delay = delay;
                        f.dispose = gif::DisposalMethod::Keep;
                        f
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("gif 색 줄이기 스레드")).collect()
        });
        for f in &frames {
            self.enc.write_frame(f).map_err(|e| e.to_string())?;
        }
        Ok(())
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
        self.batch.push((x0 as u16, y0 as u16, fw as u16, fh as u16, rgba, delay_cs.clamp(2, 65535) as u16));
        self.prev = Some(px);
        if self.batch.len() >= self.threads {
            self.flush()?;
        }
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
        self.flush()
    }
}

// ---------- GIF 열기 ----------

/// GIF를 MP4로 바꾼다 (편집기는 MP4만 읽으므로). 투명한 부분은 흰 바탕, 홀수 크기는 가장자리를 한 줄 늘려 짝수로.
/// `first`: 첫 화면이 나오면 (영상 크기, 첫 화면)으로 불러서 쓸 MP4 경로를 받는다. 돌려주는 값: (영상 크기, 프레임 수)
pub fn gif_to_mp4(
    src: &Path,
    first: impl FnOnce(u32, u32, &[u32]) -> Result<PathBuf, String>,
) -> Result<(u32, u32, usize), String> {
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
            let index = Arc::new(Index { w, h, frames: Vec::new(), duration: 0, has_audio: false });
            sink = Some(Box::new(Mp4Sink::new_with(&out, w, h, fps, None, index, true).map_err(|e| e.to_string())?));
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

/// BGRA → NV12 (BT.601, 16-235). w·h는 짝수.
fn bgra_to_nv12(px: &[u32], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 3 / 2];
    let rgb = |p: u32| (((p >> 16) & 0xFF) as i32, ((p >> 8) & 0xFF) as i32, (p & 0xFF) as i32);
    for (i, &p) in px.iter().enumerate().take(w * h) {
        let (r, g, b) = rgb(p);
        out[i] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
    }
    let uv = &mut out[w * h..];
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (pr, pg, pb) = rgb(px[(y + dy) * w + x + dx]);
                r += pr;
                g += pg;
                b += pb;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let o = (y / 2) * w + x;
            uv[o] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv[o + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
    out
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

/// 면적 평균 축소 (BGRA). 같은 크기면 그대로 복사.
pub fn resize(src: &[u32], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u32> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    // 각 출력 칸이 덮는 원본 칸과 비율
    fn weights(s: u32, d: u32) -> Vec<(usize, Vec<f32>)> {
        let ratio = s as f64 / d as f64;
        (0..d)
            .map(|o| {
                let a = o as f64 * ratio;
                let b = ((o + 1) as f64 * ratio).min(s as f64);
                let first = a.floor() as usize;
                let last = (b.ceil() as usize).min(s as usize).max(first + 1);
                let ws: Vec<f32> = (first..last)
                    .map(|k| ((b.min(k as f64 + 1.0) - a.max(k as f64)).max(0.0) / (b - a)) as f32)
                    .collect();
                (first, ws)
            })
            .collect()
    }
    let (sw_, sh_, dw_, dh_) = (sw as usize, sh as usize, dw as usize, dh as usize);
    let wx = weights(sw, dw);
    let wy = weights(sh, dh);
    // 큰 그림은 줄 단위로 나눠 여러 코어에서 (작은 그림은 스레드를 띄우는 비용이 더 큼)
    let threads = if sw_ * sh_ < 1_000_000 {
        1
    } else {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16)
    };
    // 가로 먼저 → [sh][dw][3]
    let mut tmp = vec![0f32; sh_ * dw_ * 3];
    let rows = sh_.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (c, chunk) in tmp.chunks_mut(rows * dw_ * 3).enumerate() {
            let wx = &wx;
            s.spawn(move || {
                for (ly, trow) in chunk.chunks_mut(dw_ * 3).enumerate() {
                    let y = c * rows + ly;
                    let row = &src[y * sw_..(y + 1) * sw_];
                    for (x, (first, ws)) in wx.iter().enumerate() {
                        let (mut r, mut g, mut b) = (0f32, 0f32, 0f32);
                        for (k, w) in ws.iter().enumerate() {
                            let p = row[first + k];
                            r += ((p >> 16) & 0xFF) as f32 * w;
                            g += ((p >> 8) & 0xFF) as f32 * w;
                            b += (p & 0xFF) as f32 * w;
                        }
                        trow[x * 3] = r;
                        trow[x * 3 + 1] = g;
                        trow[x * 3 + 2] = b;
                    }
                }
            });
        }
    });
    let mut out = vec![0u32; dw_ * dh_];
    let rows = dh_.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (c, chunk) in out.chunks_mut(rows * dw_).enumerate() {
            let (wy, tmp) = (&wy, &tmp);
            s.spawn(move || {
                for (ly, orow) in chunk.chunks_mut(dw_).enumerate() {
                    let (first, ws) = &wy[c * rows + ly];
                    for (x, o) in orow.iter_mut().enumerate() {
                        let (mut r, mut g, mut b) = (0f32, 0f32, 0f32);
                        for (k, w) in ws.iter().enumerate() {
                            let i = ((first + k) * dw_ + x) * 3;
                            r += tmp[i] * w;
                            g += tmp[i + 1] * w;
                            b += tmp[i + 2] * w;
                        }
                        let c = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
                        *o = 0xFF00_0000 | (c(r) << 16) | (c(g) << 8) | c(b);
                    }
                }
            });
        }
    });
    out
}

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
    let index = Arc::new(Index {
        w,
        h,
        frames: (0..frames)
            .map(|i| super::video::FrameMeta { ts: i as i64 * dur, key: false })
            .collect(),
        duration: total,
        has_audio: true,
    });
    let mut sink = Box::new(Mp4Sink::new(path, w, h, fps, Some(pcm), index).map_err(|e| e.to_string())?);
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

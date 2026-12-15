//! 편집기 프로세스
//! - `pb-capture.exe --edit <임시 이미지> [--t <캡처 시각 ms>]`: 스크린샷 (이미지 = 프레임 1장)
//! - `pb-capture.exe --edit-video <mp4> [--t <녹화 정지 시각 ms>]`: 녹화
//! - `pb-capture.exe --edit-history`: 트레이에서 열기 (최근 히스토리, 없으면 빈 편집기)
//!
//! 상주 프로세스를 가볍게 유지하려고 편집기는 별도 프로세스로 띄운다.
//! 닫으면 프로세스가 끝나므로 메모리를 전부 돌려준다.

mod app;
mod doc;
// macOS 1단계: 동영상 읽기·내보내기는 자리만 (mac/ 아래 파일)
#[cfg_attr(target_os = "macos", path = "../mac/export.rs")]
mod export;
mod history;
mod icons;
#[cfg_attr(target_os = "macos", path = "../mac/ipc.rs")]
pub mod ipc;
#[cfg(windows)]
pub mod mcp;
mod raster;
mod resize;
pub mod save;
#[cfg_attr(target_os = "macos", path = "../mac/video.rs")]
mod video;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[cfg(windows)]
use windows::Win32::UI::HiDpi::GetDpiForSystem;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::*;

#[cfg(windows)]
use crate::audio;
use crate::{handoff, metrics, util};

/// 편집기에 띄울 문서 하나 (새 캡처·새 녹화·히스토리 항목)
pub struct Opened {
    pub src: app::Source,
    pub entry: Option<history::Entry>,
    pub annots: Vec<doc::Annot>,
    /// 녹화의 저장해 둔 프레임 편집 (프레임 목록을 다 읽은 뒤 적용)
    pub edits: Option<doc::Edits>,
}

/// 새 스크린샷: 넘겨받은 파일을 읽고 히스토리 항목을 만든다 (원본 PNG는 백그라운드로 저장)
pub fn open_image_capture(raw: &std::path::Path) -> Result<Opened, String> {
    let (w, h, px) = handoff::read(raw).map_err(|e| format!("캡처 파일을 읽지 못했어요: {e}"))?;
    let _ = std::fs::remove_file(raw);
    Ok(open_image_px(w, h, Arc::new(px)))
}

/// 그림 한 장을 새 히스토리 항목으로 (스크린샷·연 PNG)
fn open_image_px(w: u32, h: u32, px: Arc<Vec<u32>>) -> Opened {
    let entry = match history::create(history::Kind::Image, None, w, h) {
        Ok(e) => {
            let (e2, px2) = (e.clone(), px.clone());
            std::thread::spawn(move || {
                let t = Instant::now();
                // 미리보기를 먼저 (원본 PNG는 큰 화면이면 수백 ms)
                let r1 = history::write_thumb(&e2, w, h, &px2);
                let r2 = history::write_png(&e2.src, w, h, &px2);
                if let Err(e) = r1.and(r2) {
                    metrics::log(&format!("history 원본 저장 실패: {e}"));
                }
                metrics::log(&format!("history image saved {w}x{h} in {:.0}ms", metrics::ms(t)));
            });
            Some(e)
        }
        Err(e) => {
            metrics::log(&format!("history 항목 만들기 실패: {e}"));
            None
        }
    };
    Opened {
        src: app::Source::Image { w, h, px },
        entry,
        annots: Vec::new(),
        edits: None,
    }
}

/// 빈 편집기 (아직 연 게 없을 때)
pub fn empty() -> Opened {
    Opened {
        src: app::Source::Empty,
        entry: None,
        annots: Vec::new(),
        edits: None,
    }
}

/// 파일 열기 (PNG · MP4 · GIF). 열면 새 히스토리 항목이 된다.
/// GIF는 MP4로 바꾸는 동안 기다리지 않고 None을 돌려준다. 끝나면 `hist <id>` (실패하면 `toast <메시지>`)가 들어온다.
pub fn open_file(path: &std::path::Path) -> Result<Option<Opened>, String> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => {
            let t = Instant::now();
            let (w, h, px) = history::read_png(path).map_err(|e| format!("PNG를 읽지 못했어요: {e}"))?;
            metrics::log(&format!("open png {w}x{h} in {:.0}ms", metrics::ms(t)));
            Ok(Some(open_image_px(w, h, Arc::new(px))))
        }
        "mp4" => open_video_recording(path, None).map(Some),
        "gif" => {
            start_gif(path.to_path_buf());
            Ok(None)
        }
        _ => Err("PNG · MP4 · GIF만 열 수 있어요".into()),
    }
}

/// GIF → 히스토리 항목 폴더의 source.mp4 (백그라운드)
fn start_gif(path: PathBuf) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let t = Instant::now();
        let mut entry: Option<history::Entry> = None;
        let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "gif".into());
        let r = export::gif_to_mp4(&path, |w, h, px| {
            let mut e = history::create(history::Kind::Video, None, w, h).map_err(|e| e.to_string())?;
            // 편집기에는 `<이름>.gif`로 보인다 (display_name)
            let src = e.dir.join(format!("{name}.mp4"));
            history::set_src(&mut e, src).map_err(|e| e.to_string())?;
            let _ = history::write_thumb(&e, w, h, px);
            let tmp = e.dir.join("source.tmp.mp4");
            entry = Some(e);
            Ok(tmp)
        });
        let r = r.and_then(|(w, h, n)| {
            let e = entry.as_ref().ok_or("항목 없음")?;
            std::fs::rename(e.dir.join("source.tmp.mp4"), &e.src).map_err(|err| err.to_string())?;
            metrics::log(&format!("open gif {w}x{h} {n} frames → mp4 in {:.0}ms", metrics::ms(t)));
            Ok(e.id.clone())
        });
        match r {
            Ok(id) => ipc::push(format!("hist\t{id}")),
            Err(err) => {
                metrics::log(&format!("open gif 실패 {}: {err}", path.display()));
                if let Some(e) = &entry {
                    let _ = std::fs::remove_dir_all(&e.dir);
                }
                ipc::push(format!("toast\tGIF를 열지 못했어요: {err}"));
            }
        }
    });
}

/// 새 녹화: 디코딩을 바로 시작하고 히스토리 항목을 만든다
pub fn open_video_recording(path: &std::path::Path, size: Option<(u32, u32)>) -> Result<Opened, String> {
    let server = video::FrameServer::spawn(path.to_path_buf());
    let (w, h) = match size {
        Some(s) => s,
        None => video::probe_size(path).map_err(|e| format!("녹화 파일을 열지 못했어요: {e}"))?,
    };
    let entry = history::create(history::Kind::Video, Some(path), w, h)
        .map_err(|e| metrics::log(&format!("history 항목 만들기 실패: {e}")))
        .ok();
    Ok(Opened {
        src: app::Source::Video { path: path.to_path_buf(), w, h, server },
        entry,
        annots: Vec::new(),
        edits: None,
    })
}

/// 히스토리 항목 다시 열기 (편집 상태 포함)
pub fn open_entry(e: &history::Entry) -> Result<Opened, String> {
    let (annots, edits) = history::load_state(e);
    let src = match e.kind {
        history::Kind::Image => {
            let (w, h, px) = history::read_png(&e.src).map_err(|err| format!("원본 그림을 읽지 못했어요: {err}"))?;
            app::Source::Image { w, h, px: Arc::new(px) }
        }
        history::Kind::Video => {
            if !e.src.exists() {
                return Err(format!("원본 녹화 파일이 없어요: {}", e.src.display()));
            }
            let server = video::FrameServer::spawn(e.src.clone());
            app::Source::Video { path: e.src.clone(), w: e.w, h: e.h, server }
        }
    };
    Ok(Opened {
        src,
        entry: Some(e.clone()),
        annots,
        edits,
    })
}

/// 영상 파일 이름 (GIF를 바꾼 `x.gif.mp4`는 `x.gif`로)
pub fn display_name(path: &std::path::Path) -> String {
    let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    match name.strip_suffix(".mp4") {
        Some(g) if g.to_ascii_lowercase().ends_with(".gif") => g.to_string(),
        _ => name,
    }
}

/// 창 제목
pub fn title(o_src: &app::Source) -> String {
    match o_src {
        app::Source::Video { path, w, h, .. } => format!("pb-capture 편집기 — {} · {w} × {h}", display_name(path)),
        app::Source::Image { w, h, .. } => format!("pb-capture 편집기 — {w} × {h}"),
        app::Source::Empty => "pb-capture 편집기".into(),
    }
}

/// 처음 창 크기 어림값: 100% + 도구 줄 자리, 화면의 85%를 넘지 않게 (논리 좌표).
/// 첫 화면을 그린 뒤 실제로 잰 크기로 그림에 딱 맞춘다 (`EditorApp::snap_window`).
pub fn window_inner(w: u32, h: u32, is_video: bool) -> [f32; 2] {
    #[cfg(windows)]
    let (scale, sw, sh) = unsafe {
        let s = GetDpiForSystem().max(96) as f32 / 96.0;
        (s, GetSystemMetrics(SM_CXSCREEN) as f32 / s, GetSystemMetrics(SM_CYSCREEN) as f32 / s)
    };
    #[cfg(not(windows))]
    let (scale, sw, sh) = util::screen_metrics();
    // 녹화: 왼쪽 프레임 목록 + 아래 재생바
    let (min_w, extra_w, extra_h) = if is_video { (980.0f32.min(sw * 0.85), 210.0, 60.0) } else { (640.0, 0.0, 0.0) };
    [
        (w as f32 / scale + extra_w).clamp(min_w, sw * 0.85),
        // 위 3줄 + 아래 상태줄 ≈ 140
        (h as f32 / scale + 140.0 + extra_h).clamp(400.0, sh * 0.85),
    ]
}

/// `size`: 녹화 프로세스가 알려 준 영상 크기 (없으면 파일에서 읽음)
#[cfg(windows)]
pub fn run(path: PathBuf, t_spawn: Option<u128>, is_video: bool, size: Option<(u32, u32)>) {
    let t_start = Instant::now();
    #[cfg(windows)]
    unsafe {
        // 녹화는 나중에 들어올 수도 있으니 항상
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    // 디코딩은 창 초기화(약 0.35초)와 동시에 시작
    let opened = if is_video { open_video_recording(&path, size) } else { open_image_capture(&path) };
    let opened = match opened {
        Ok(o) => o,
        Err(e) => {
            metrics::log(&format!("editor: 열기 실패 {}: {e}", path.display()));
            util::message_box(&format!("{e}\n{}", path.display()));
            return;
        }
    };
    run_with(opened, t_start, t_spawn);
}

/// macOS `pb-capture <파일>`: 파일 하나를 새 히스토리 항목으로 열어 띄운다 (못 열면 알리고 빈 편집기)
#[cfg(not(windows))]
pub fn run_file(path: PathBuf) {
    let t_start = Instant::now();
    match open_file(&path) {
        Ok(Some(o)) => run_with(o, t_start, None),
        Ok(None) => run_with(empty(), t_start, None),
        Err(e) => {
            metrics::log(&format!("editor: 열기 실패 {}: {e}", path.display()));
            util::message_box(&format!("{e}\n{}", path.display()));
            run_with(empty(), t_start, None);
        }
    }
}

/// `--edit-history`: 트레이에서 편집기를 열 때. 가장 최근 히스토리 항목으로 띄운다 (못 여는 항목은 건너뜀, 없으면 빈 편집기).
pub fn run_history() {
    let t_start = Instant::now();
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    for e in history::list() {
        match open_entry(&e) {
            Ok(o) => return run_with(o, t_start, None),
            Err(err) => metrics::log(&format!("editor: 히스토리 {} 열기 실패: {err}", e.id)),
        }
    }
    metrics::log("editor: 열 히스토리가 없어서 빈 편집기");
    run_with(empty(), t_start, None);
}

/// `--edit-entry <id>`: 히스토리 항목 하나로 띄운다 (MCP의 output to=editor)
pub fn run_entry(id: &str) {
    let t_start = Instant::now();
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    let opened = history::list()
        .into_iter()
        .find(|e| e.id == id)
        .ok_or_else(|| format!("히스토리에 {id}가 없어요"))
        .and_then(|e| open_entry(&e));
    match opened {
        Ok(o) => run_with(o, t_start, None),
        Err(e) => {
            metrics::log(&format!("editor: {e}"));
            run_with(empty(), t_start, None);
        }
    }
}

/// 트레이에서 편집기 열기: 떠 있으면 앞으로, 없으면 최근 히스토리(없으면 빈 편집기)로 새로 띄운다.
#[cfg(windows)]
pub fn show_or_launch() -> bool {
    if ipc::send_to_existing("show") {
        return true;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    std::process::Command::new(exe).arg("--edit-history").spawn().is_ok()
}

fn run_with(opened: Opened, t_start: Instant, t_spawn: Option<u128>) {
    let is_video = matches!(opened.src, app::Source::Video { .. });
    let title = title(&opened.src);

    // 다른 프로세스가 새 캡처를 넘겨줄 창 (클립보드 소유자 겸용). 창 초기화 전에 만들어 둔다.
    let clip_owner = ipc::create_window();
    let inner = match &opened.src {
        app::Source::Image { w, h, .. } | app::Source::Video { w, h, .. } => window_inner(*w, *h, is_video),
        app::Source::Empty => [860.0, 520.0],
    };

    metrics::log(&format!(
        "editor start ({}): read {:.1}ms, {}",
        if is_video { "video" } else { "image" },
        metrics::ms(t_start),
        metrics::memory_summary()
    ));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(inner)
            .with_min_inner_size([480.0, 320.0])
            // 빈 아이콘 = eframe 기본 "e" 아이콘을 쓰지 않음. 첫 프레임에 exe의 앱 아이콘을 WM_SETICON으로 붙인다.
            .with_icon(egui::IconData::default())
            .with_active(true),
        centered: true,
        ..Default::default()
    };

    let result = eframe::run_native(
        "pb-capture-editor",
        options,
        Box::new(move |cc| {
            metrics::log(&format!(
                "editor creator: {:.1}ms after start (GL ready), {}",
                metrics::ms(t_start),
                metrics::memory_summary()
            ));
            let t = Instant::now();
            setup_fonts(&cc.egui_ctx);
            metrics::log(&format!("editor fonts: {:.1}ms, {}", metrics::ms(t), metrics::memory_summary()));
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(app::EditorApp::new(&cc.egui_ctx, opened, clip_owner, t_start, t_spawn)))
        }),
    );
    if let Err(e) = result {
        metrics::log(&format!("editor 실행 실패: {e}"));
        util::message_box(&format!("편집기를 띄우지 못했어요.\n{e}"));
    }
    #[cfg(windows)]
    unsafe {
        if !clip_owner.is_invalid() {
            let _ = DestroyWindow(clip_owner);
        }
    }
}

/// 떠 있는 편집기에 넘기고, 없으면 새로 띄운다. (트레이·녹화 프로세스에서 호출)
/// `cmd`: ipc 명령, `args`: 새로 띄울 때의 인자
#[cfg(windows)]
pub fn open_or_spawn(cmd: &str, args: &[std::ffi::OsString]) -> std::io::Result<()> {
    let t = Instant::now();
    if ipc::send_to_existing(cmd) {
        metrics::log(&format!("editor: 떠 있는 편집기로 넘김 ({:.1}ms)", metrics::ms(t)));
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    unsafe {
        // 새 프로세스가 앞으로 나올 수 있게 허용
        let _ = AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY);
    }
    std::process::Command::new(exe).args(args).spawn().map(|_| ())
}

/// `--raster-test <out.png>`: 모든 도구 모양을 테스트 이미지에 그려 저장한다 (UI 없이 래스터 검증용).
pub fn raster_test(out: &std::path::Path) -> Result<(), String> {
    use egui::{Color32, pos2};
    let (w, h) = (640u32, 360u32);
    // 바둑판 배경
    let base: Vec<u32> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            if ((x / 40) + (y / 40)) % 2 == 0 { 0xFF3A3A3A } else { 0xFF505050 }
        })
        .collect();
    let mk = |id, shape, color, width| doc::Annot {
        id,
        shape,
        color,
        width,
        frames: doc::Frames::one(0),
    };
    let annots = vec![
        mk(1, doc::Shape::Arrow { a: pos2(40.0, 300.0), b: pos2(220.0, 160.0) }, Color32::from_rgb(255, 59, 48), 6.0),
        mk(2, doc::Shape::Line { a: pos2(260.0, 40.0), b: pos2(600.0, 80.0) }, Color32::from_rgb(52, 199, 89), 3.0),
        mk(3, doc::Shape::Ellipse { a: pos2(260.0, 120.0), b: pos2(420.0, 220.0) }, Color32::from_rgb(10, 132, 255), 5.0),
        mk(4, doc::Shape::Rect { a: pos2(440.0, 120.0), b: pos2(600.0, 220.0) }, Color32::from_rgb(255, 214, 10), 4.0),
        mk(
            5,
            doc::Shape::Text { pos: pos2(40.0, 30.0), text: "튀는 프레임 여기! Frame 128".into(), size: 28.0, bg: false },
            Color32::WHITE,
            4.0,
        ),
        mk(6, doc::Shape::Arrow { a: pos2(300.0, 320.0), b: pos2(330.0, 300.0) }, Color32::WHITE, 2.0),
        mk(
            7,
            doc::Shape::Text { pos: pos2(360.0, 300.0), text: "자막 테스트".into(), size: 24.0, bg: true },
            Color32::WHITE,
            4.0,
        ),
    ];
    let sprites: Vec<raster::Sprite> = annots.iter().filter_map(raster::render).collect();
    if sprites.len() != annots.len() {
        return Err(format!("render 실패: {}/{}", sprites.len(), annots.len()));
    }
    let parts: Vec<(&raster::Sprite, egui::Vec2)> = sprites.iter().map(|s| (s, egui::Vec2::ZERO)).collect();
    let px = raster::composite(&base, w, h, &parts);
    let mut rgba = Vec::with_capacity(px.len() * 4);
    for p in px {
        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, 255]);
    }
    let file = std::fs::File::create(out).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut wr| wr.write_image_data(&rgba))
        .map_err(|e| e.to_string())
}

/// 한글 UI를 위해 맑은 고딕(macOS는 Apple SD Gothic Neo)을 대체 글꼴로 추가한다.
fn setup_fonts(ctx: &egui::Context) {
    #[cfg(windows)]
    let font = {
        let dir = std::path::Path::new(&std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
        std::fs::read(dir.join("malgun.ttf")).map(egui::FontData::from_owned)
    };
    // 글꼴 모음(.ttc)의 0번 = Regular
    #[cfg(not(windows))]
    let font = std::fs::read("/System/Library/Fonts/AppleSDGothicNeo.ttc").map(egui::FontData::from_owned);
    let Ok(font) = font else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("malgun".into(), Arc::new(font));
    for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(fam).or_default().push("malgun".into());
    }
    ctx.set_fonts(fonts);
}

/// `--video-test <mp4|gen>`: 녹화 편집 파이프라인을 UI 없이 점검한다 (목록·디코딩·소리·내보내기).
/// `gen`이면 테스트 영상을 만들어 쓴다. 결과는 로그와 같은 폴더의 PNG로 남긴다.
#[cfg(windows)]
pub fn video_test(args: &[String]) {
    use std::sync::atomic::{AtomicBool, AtomicU32};
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let log = |m: String| metrics::log(&format!("video-test: {m}"));
    let dir = std::env::temp_dir().join("pb-capture");
    let _ = std::fs::create_dir_all(&dir);
    let src = match args.first().map(String::as_str) {
        Some("gen") | None => {
            let p = dir.join("test-src.mp4");
            let t = Instant::now();
            if let Err(e) = export::gen_test_video(&p, 640, 360, 300) {
                log(format!("gen 실패: {e}"));
                return;
            }
            log(format!("gen 300 frames 640x360 in {:.0}ms → {}", metrics::ms(t), p.display()));
            p
        }
        Some("gif") => {
            let Some(g) = args.get(1) else { return };
            let p = dir.join("test-gif.mp4");
            let t = Instant::now();
            match export::gif_to_mp4(std::path::Path::new(g), |_, _, _| Ok(p.clone())) {
                Ok((w, h, n)) => log(format!("gif {w}x{h} {n} frames → mp4 in {:.0}ms", metrics::ms(t))),
                Err(e) => {
                    log(format!("gif 실패: {e}"));
                    return;
                }
            }
            p
        }
        Some(p) => PathBuf::from(p),
    };

    // 1. 프레임 목록
    let t = Instant::now();
    let index = match video::build_index(&src) {
        Ok(i) => Arc::new(i),
        Err(e) => {
            log(format!("index 실패: {e}"));
            return;
        }
    };
    let n = index.frames.len();
    log(format!(
        "index ts(ms): {:?}",
        index.frames.iter().take(12).map(|f| f.ts / 10_000).collect::<Vec<_>>()
    ));
    log(format!(
        "index: {n} frames ({} key), {}x{}, {:.3}s, audio {}, {:.1}ms",
        index.frames.iter().filter(|f| f.key).count(),
        index.w,
        index.h,
        index.duration as f64 / 1e7,
        index.has_audio,
        metrics::ms(t)
    ));

    // 2. 디코딩: 처음 60프레임 연속, 그리고 임의 위치 이동
    let t = Instant::now();
    let mut dec = match video::Decoder::open(&src, index.clone()) {
        Ok(d) => d,
        Err(e) => {
            log(format!("decoder 실패: {e}"));
            return;
        }
    };
    log(format!("decoder open {:.1}ms", metrics::ms(t)));
    let t = Instant::now();
    let mut seq = 0;
    let mut first_px = None;
    while seq < 60.min(n) {
        match dec.read_next() {
            Ok(Some((i, px))) => {
                if seq == 0 {
                    first_px = Some((i, px));
                }
                seq += 1;
            }
            Ok(None) => break,
            Err(e) => {
                log(format!("decode 실패: {e}"));
                return;
            }
        }
    }
    log(format!("sequential {seq} frames {:.1}ms ({:.2}ms/frame)", metrics::ms(t), metrics::ms(t) / seq.max(1) as f64));
    if let Some((i, px)) = &first_px {
        save_png_bgra(&dir.join("test-decode-first.png"), index.w, index.h, px);
        log(format!("first decoded frame index {i}"));
    }
    for target in [n / 2, n / 4, n - 1, 7, n / 2 + 3].into_iter().filter(|t| *t < n) {
        let t = Instant::now();
        let _ = dec.seek_to(target);
        let mut got = None;
        let mut cnt = 0;
        while let Ok(Some((i, _))) = dec.read_next() {
            cnt += 1;
            if i >= target {
                got = Some(i);
                break;
            }
        }
        log(format!("seek {target}: got {got:?} after {cnt} decoded, {:.1}ms", metrics::ms(t)));
    }

    // 3. 소리
    let t = Instant::now();
    match video::read_audio(&src) {
        Ok(pcm) => {
            let rms = (pcm.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / pcm.len().max(1) as f64).sqrt();
            log(format!(
                "audio: {:.3}s, rms {:.0}, {:.1}ms",
                pcm.len() as f64 / 2.0 / audio::RATE as f64,
                rms,
                metrics::ms(t)
            ));
        }
        Err(e) => log(format!("audio 없음/실패: {e}")),
    }

    // 4. 내보내기: 앞뒤 자르기 + 중간 삭제 + 크기 50% + 화살표/자막
    // 앞뒤 10% 자르기, 가운데 삭제, 한 묶음을 앞으로 옮기기 (순서 바꿈)
    let mut edits = doc::Edits::new(n);
    if n >= 40 {
        edits.seq.truncate(n - n / 10);
        edits.seq.drain(..n / 10);
        let m = edits.seq.len();
        edits.seq.drain(m / 3..m / 3 + m / 10);
        let moved: Vec<usize> = edits.seq.drain(m / 2..m / 2 + 10).collect();
        for (k, x) in moved.into_iter().enumerate() {
            edits.seq.insert(5 + k, x);
        }
    }
    edits.scale = 0.5;
    let annots = vec![
        doc::Annot {
            id: 1,
            shape: doc::Shape::Arrow { a: egui::pos2(40.0, 40.0), b: egui::pos2(200.0, 150.0) },
            color: egui::Color32::from_rgb(255, 59, 48),
            width: 6.0,
            frames: doc::Frames::range(0, n - 1),
        },
        doc::Annot {
            id: 2,
            shape: doc::Shape::Text { pos: egui::pos2(100.0, 280.0), text: "자막 테스트 Subtitle".into(), size: 28.0, bg: true },
            color: egui::Color32::WHITE,
            width: 4.0,
            // 떨어진 두 구간에 붙은 자막 (여러 프레임 선택으로 그린 경우)
            frames: doc::Frames::from_iter((n / 4..n / 3).chain(n / 2..n)),
        },
    ];
    let keep = edits.seq.clone();
    let expect_secs: f64 = keep.iter().map(|&i| index.dur(i)).sum::<i64>() as f64 / 1e7;
    for (kind, speed, with_audio) in [
        (export::Kind::Mp4, 1.0f32, true),
        (export::Kind::Mp4, 1.0, false),
        (export::Kind::Mp4, 2.0, true),
        (export::Kind::Gif, 1.0, true),
    ] {
        let (out_w, out_h) = export::out_size(index.w, index.h, edits.scale);
        let plan = export::Plan {
            src: src.clone(),
            kind,
            index: index.clone(),
            keep: keep.clone(),
            speed,
            with_audio,
            out_w,
            out_h,
            annots: annots.clone(),
        };
        let t = Instant::now();
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        match export::run_blocking(&plan, &progress, &cancel) {
            Ok(out) => {
                let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                let mut msg = format!(
                    "export {kind:?} x{speed} sound={with_audio}: {} frames → {out_w}x{out_h} in {:.0}ms, {size} bytes, expect {:.3}s",
                    keep.len(),
                    metrics::ms(t),
                    expect_secs / speed as f64
                );
                if kind == export::Kind::Mp4 {
                    if let Ok(ix) = video::build_index(&out) {
                        msg += &format!(
                            " | re-read: {} frames ({} key), {:.3}s, audio {}",
                            ix.frames.len(),
                            ix.frames.iter().filter(|f| f.key).count(),
                            ix.duration as f64 / 1e7,
                            ix.has_audio
                        );
                        if (speed - 1.0).abs() < 1e-3 && with_audio {
                            if let Ok(pcm) = video::read_audio(&out) {
                                msg += &format!(", audio {:.3}s", pcm.len() as f64 / 2.0 / audio::RATE as f64);
                            }
                            // 자막이 보이는 구간의 프레임을 PNG로
                            let ix = Arc::new(ix);
                            if let Ok(mut d) = video::Decoder::open(&out, ix.clone()) {
                                let target = ix.frames.len() * 3 / 4;
                                let _ = d.seek_to(target);
                                while let Ok(Some((i, px))) = d.read_next() {
                                    if i >= target {
                                        save_png_bgra(&dir.join("test-export-frame.png"), ix.w, ix.h, &px);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                log(msg);
            }
            Err(e) => log(format!("export {kind:?} 실패: {e}")),
        }
    }
    log(format!("mem: {}", metrics::memory_summary()));
}

#[cfg(windows)]
fn save_png_bgra(path: &std::path::Path, w: u32, h: u32, px: &[u32]) {
    let mut rgba = Vec::with_capacity(px.len() * 4);
    for p in px {
        rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
    }
    if let Ok(file) = std::fs::File::create(path) {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let _ = enc.write_header().and_then(|mut wr| wr.write_image_data(&rgba));
    }
}

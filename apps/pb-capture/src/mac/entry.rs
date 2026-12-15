//! macOS 진입점 (Windows는 `src/main.rs`, 같은 인자)
//!
//! - (인자 없음)                  : 메뉴 막대 상주 (단축키 · 영역 캡처 · 녹화)
//! - `<그림.png>`                 : 그 파일을 편집기로 연다 (Finder에서 넘긴 경우 등)
//! - `--edit <raw> [--t ms]`      : 오버레이가 넘긴 캡처로 편집기
//! - `--edit-video <mp4> [--size WxH] [--t ms]` : 녹화 프로세스가 넘긴 녹화로 편집기
//! - `--edit-history`             : 최근 히스토리로 편집기 (없으면 빈 편집기)
//! - `--edit-entry <id>`          : 히스토리 항목 하나로 편집기
//! - `--rec-host <x> <y>`         : 녹화 전용 프로세스 (상주 프로세스가 띄움)
//! - `--install [--no-launch]` / `--uninstall [--yes]` : ~/Applications/pb-capture.app 설치·제거
//! - `--mcp` / `--mcp-setup`      : MCP 서버 (표준입출력) / 등록 방법 안내
//! - `--ipc-send <명령…>`         : 떠 있는 편집기에 명령 보내기 (점검용)
//! - 점검용: `--raster-test [out.png]`, `--grab-test`, `--clip-test <png>`, `--overlay-test [--record]`, `--rec-test <초> [x y w h]`,
//!   `--video-test [gen | gif <파일> | <mp4>]` (영상 읽기·내보내기)

use crate::{editor, metrics};

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let after = |f: &str| args.iter().position(|a| a == f).map(|i| &args[i + 1..]);
    let value = |f: &str| after(f).and_then(|r| r.first().cloned());

    if let Some(rest) = after("--ipc-send") {
        let ok = editor::ipc::send_to_existing(&rest.join("\t"));
        metrics::log(&format!("ipc-send {rest:?}: {ok}"));
        return;
    }
    if let Some(out) = after("--raster-test") {
        let out = out.first().cloned().unwrap_or_else(|| "raster-test.png".into());
        if let Err(e) = editor::raster_test(std::path::Path::new(&out)) {
            metrics::log(&format!("raster-test 실패: {e}"));
            eprintln!("raster-test 실패: {e}");
            std::process::exit(1);
        }
        return;
    }
    if has("--grab-test") {
        grab_test();
        return;
    }
    if has("--overlay-test") {
        overlay_test(has("--record"));
        return;
    }
    if let Some(path) = value("--clip-test") {
        match clip_test(std::path::Path::new(&path)) {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("clip-test 실패: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(rest) = after("--rec-test") {
        super::recorder::run_test(rest);
        return;
    }
    if let Some(rest) = after("--video-test") {
        editor::video_test(rest);
        return;
    }
    if let Some(rest) = after("--rec-host") {
        super::recorder::run_host(rest);
        return;
    }
    if has("--install") {
        // 묻지 않고 설치한 뒤 설치된 앱을 띄운다
        match crate::install::install() {
            Ok(()) if has("--no-launch") => println!("설치했어요: {}", crate::install::dir().display()),
            Ok(()) => crate::install::launch_installed(),
            Err(e) => crate::util::message_box(&format!("설치하지 못했어요.\n{e}")),
        }
        return;
    }
    if has("--uninstall") {
        crate::install::uninstall(has("--yes"));
        return;
    }
    if has("--mcp-setup") {
        editor::mcp::print_setup();
        return;
    }
    if has("--mcp") {
        editor::mcp::run();
        return;
    }
    if let Some(id) = value("--edit-entry") {
        editor::run_entry(&id);
        return;
    }
    if has("--edit-history") {
        editor::run_history();
        return;
    }
    for flag in ["--edit", "--edit-video"] {
        if let Some(path) = value(flag) {
            let t_spawn = value("--t").and_then(|s| s.parse().ok());
            let size = value("--size")
                .and_then(|s| s.split_once('x').map(|(w, h)| (w.to_string(), h.to_string())))
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
            editor::run(path.into(), t_spawn, flag == "--edit-video", size);
            return;
        }
    }
    if let Some(path) = args.iter().find(|a| !a.starts_with("--")) {
        editor::run_file(path.into());
        return;
    }
    let just_installed = has("--installed");
    if !just_installed && crate::install::offer() {
        return;
    }
    super::tray::run(just_installed);
}

/// `--overlay-test [--record]`: 오버레이를 1.5초 띄워 가운데 영역을 고른 모습을 보인다 (모양 점검, 조작 없음)
fn overlay_test(record: bool) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let b = unsafe { super::cg::CGDisplayBounds(super::cg::CGMainDisplayID()) };
    let r = super::cg::Rect::new(b.size.w * 0.3, b.size.h * 0.35, b.size.w * 0.4, b.size.h * 0.3);
    super::rt::after_ms(100, move || super::overlay::show_for_test(record, r));
    super::rt::after_ms(2200, || std::process::exit(0));
    app.run();
}

/// `--clip-test <그림.png>`: 창 없이 복사·저장 경로를 점검한다.
/// 클립보드에 넣고(기록 남김/기록 제외) 다시 읽어 크기를 맞춰 보고, 사진 폴더에 PNG로 저장한다.
fn clip_test(path: &std::path::Path) -> Result<String, String> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG};
    use objc2_foundation::NSString;

    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).map_err(|e| e.to_string())?));
    let mut reader = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("크기 오류")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width, info.height);
    let ch = info.color_type.samples();
    let px: Vec<u32> = buf[..info.buffer_size()]
        .chunks_exact(ch)
        .map(|c| 0xFF00_0000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32)
        .collect();
    let rgba: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect();

    let pb = NSPasteboard::generalPasteboard();
    let transient = NSString::from_str("org.nspasteboard.TransientType");
    let mut out = Vec::new();
    for history in [true, false] {
        let before = crate::clipboard::sequence();
        let after = crate::clipboard::copy_bgra_ex(crate::util::HWND, w as i32, h as i32, &px, history)?;
        let types: Vec<String> = pb.types().map(|t| t.iter().map(|s| s.to_string()).collect()).unwrap_or_default();
        let data = unsafe { pb.dataForType(NSPasteboardTypePNG) }.ok_or("클립보드에 PNG가 없어요")?;
        let back = png::Decoder::new(std::io::Cursor::new(data.to_vec())).read_info().map_err(|e| e.to_string())?;
        let (bw, bh) = (back.info().width, back.info().height);
        if (bw, bh) != (w, h) {
            return Err(format!("다시 읽은 크기가 달라요: {bw}x{bh}"));
        }
        let has_transient = types.iter().any(|t| *t == transient.to_string());
        if has_transient == history {
            return Err(format!("기록 제외 표시가 맞지 않아요 (history={history}, types={types:?})"));
        }
        out.push(format!("copy history={history}: 순번 {before}→{after}, {bw}x{bh}, types={types:?}"));
    }
    let saved = crate::editor::save::save_png(w, h, &rgba)?;
    out.push(format!("saved {}", saved.display()));
    Ok(out.join("\n"))
}

/// `--grab-test`: 화면을 찍어 화면마다 PNG로 남긴다 (임시 폴더/pb-capture). 권한·속도 점검용.
fn grab_test() {
    if !super::screen::ensure_permission() {
        println!("화면 기록 권한이 없어요 (시스템 설정 › 개인정보 보호 및 보안 › 화면 및 시스템 오디오 기록)");
    }
    for round in 0..3 {
        let t = std::time::Instant::now();
        match super::screen::grab() {
            Ok(f) => {
                println!("round {round}: {:.1}ms", metrics::ms(t));
                if round == 0 {
                    for s in &f.shots {
                        let lit = s.px.iter().filter(|p| *p & 0xFFFFFF != 0).count() * 100 / s.px.len().max(1);
                        println!("  display {} bounds {:?} scale {} {}x{} 검지 않은 픽셀 {lit}%", s.display, s.bounds, s.scale, s.w, s.h);
                    }
                }
            }
            Err(e) => println!("round {round}: 실패 {e}"),
        }
    }
}

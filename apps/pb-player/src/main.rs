//! pb-player: libmpv 기반 동영상 플레이어.
//!
//! 구조
//! - 창은 eframe(egui)이 만든다. 왼쪽 패널(파일 목록 / 프레임 목록)은 egui가 그린다 (app.rs).
//! - 가운데에는 빈 자식 창(영상 칸)을 두고 mpv에 그 핸들(`wid`)을 넘긴다. mpv가 그 안에 영상·
//!   재생 컨트롤(OSC)·OSD를 직접 그린다 (shell.rs).
//! - mpv 창은 입력을 받지 못해서, 키보드·마우스는 우리가 받아 mpv 입력 명령으로 넘긴다 (input.rs).
//! - 단축키는 mpv 기본 단축키 위에 app.rs의 BINDINGS를 덮어쓴다.
//! - 같은 폴더의 다른 영상은 mpv의 autocreate-playlist가 재생 목록으로 채운다 (PgUp/PgDn, 파일 목록).
//! - 창에 끼워진 mpv는 스스로 전체 화면이 될 수 없으므로, mpv의 `fullscreen` 속성 변화를
//!   지켜보다가 우리 창을 전체 화면으로 바꾼다.
//! - 창은 하나만 뜬다 (single.rs). 뒤에 뜬 실행은 파일 경로만 넘기고 끝난다.
//!
//! 명령줄: `pb-player [파일…]` / `--register` / `--unregister` / `--uninstall [--yes]` (register.rs)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod icons;
mod input;
mod mpv;
mod register;
mod settings;
mod shell;
mod single;

use windows::Win32::Foundation::HWND;

const APP_NAME: &str = "pb-player";
/// single.rs가 대표 창을 찾는 클래스 이름
const CLASS: windows::core::PCWSTR = shell::CLASS;

fn main() {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    match args.first().map(String::as_str) {
        Some("--register") => {
            if let Err(e) = register::run_register() {
                shell::message_box(&format!("등록하지 못했어요.\n{e}"));
            }
        }
        Some("--unregister") => register::unregister(),
        Some("--uninstall") => register::uninstall(args.iter().any(|a| a == "--yes")),
        _ => {
            if let Err(e) = run(args) {
                shell::message_box(&e);
            }
        }
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    // 다른 프로세스(대표 창)로 넘길 수 있으니 상대 경로는 지금 폴더 기준으로 풀어 둔다
    let files: Vec<String> = args
        .iter()
        .map(|a| std::path::absolute(a).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| a.clone()))
        .collect();
    let instance_mutex = match single::claim(&files) {
        single::Start::Forwarded => return Ok(()),
        single::Start::Main(m) => m,
    };
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let dll = exe_dir.join(mpv::DLL);
    if !dll.exists() {
        return Err(format!("{} 파일이 없어요.\npb-player.exe와 같은 폴더에 두어야 해요.\n\n찾은 위치: {}", mpv::DLL, dll.display()));
    }
    let mpv = mpv::Mpv::create(&dll)?;
    let saved = settings::load();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_min_inner_size([480.0, 300.0])
            // eframe 기본 아이콘 대신 빈 아이콘 — 실제 아이콘은 exe 리소스에서 붙인다 (shell::place_main)
            .with_icon(egui::IconData::default())
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let main = match cc.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(h)) => HWND(h.hwnd.get() as *mut _),
                _ => return Err("창 핸들을 얻지 못했어요".into()),
            };
            app::setup_style(&cc.egui_ctx);
            shell::place_main(main, &saved);
            let video = shell::create_windows(main).map_err(|e| format!("영상 칸을 만들지 못했어요: {e}"))?;
            app::setup_mpv(&mpv, video.0 as isize, &saved)?;
            shell::install(mpv, instance_mutex, &saved);
            // 내 파일도 바로 열지 않고 모은다 — 같이 뜬 다른 exe들의 파일과 한 번에 열도록
            shell::queue_files(files);
            Ok(Box::new(app::PlayerApp::new(&saved)))
        }),
    )
    .map_err(|e| format!("창을 띄우지 못했어요: {e}"))
}

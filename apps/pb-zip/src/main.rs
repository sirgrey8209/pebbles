//! pb-zip: 탐색기 우클릭으로 쓰는 가벼운 압축 도구
//!
//! 실행 방법
//! - 그냥 실행          → 옵션 창 (우클릭 메뉴 등록·해제, 압축 수준, MCP 명령 복사)
//! - `x <파일…>`        → 압축 풀기 (탐색기 메뉴가 부른다)
//! - `a <파일·폴더…>`   → ZIP으로 압축 (탐색기 메뉴가 부른다)
//! - `--mcp`            → MCP 서버 (표준입출력)
//! - `--register` / `--unregister` / `--uninstall [--yes]`
//!
//! 풀기: zip(zipx) 7z rar tar gz bz2 xz zst lzma lz (+ tar.*). 압축: zip.

#![cfg_attr(not(test), windows_subsystem = "windows")]

mod collect;
mod compress;
mod exts;
mod extract;
mod job;
mod mcp;
mod names;
mod shell;
mod ui;
mod util;

use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(String::as_str).unwrap_or("");
    if first == "--mcp" {
        mcp::run();
        return;
    }
    unsafe {
        use windows::Win32::UI::HiDpi::*;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    match first {
        "x" | "a" => {
            let paths: Vec<PathBuf> = args[1..].iter().map(PathBuf::from).collect();
            if paths.is_empty() {
                return;
            }
            // 여러 개를 골랐으면 탐색기가 프로세스를 여러 개 띄운다 → 하나로 모은다
            let Some(paths) = collect::gather(first, paths) else { return };
            if first == "x" {
                ui::run_job(ui::Kind::Extract, rar_first_parts(paths));
            } else {
                ui::run_job(ui::Kind::Compress, paths);
            }
        }
        "--register" => {
            if let Err(e) = shell::register() {
                util::error_box(&format!("등록하지 못했어요.\n{e}"));
            }
        }
        "--unregister" => {
            let _ = shell::unregister();
        }
        "--uninstall" => shell::uninstall(args.iter().any(|a| a == "--yes")),
        _ => ui::run_options(),
    }
}

/// 분할 RAR(`a.part2.rar` …)는 첫 조각만 풀면 나머지는 따라온다 → 첫 조각으로 바꾸고 중복을 없앤다
fn rar_first_parts(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        let mut q = p.clone();
        if let Some(stem) = lower.strip_suffix(".rar")
            && let Some(i) = stem.rfind(".part")
            && let digits = &stem[i + 5..]
            && !digits.is_empty()
            && digits.chars().all(|c| c.is_ascii_digit())
            && digits.parse::<u32>().unwrap_or(1) != 1
        {
            let first = format!("{}{:0>width$}.rar", &name[..i + 5], 1, width = digits.len());
            let cand = p.with_file_name(first);
            if cand.exists() {
                q = cand;
            }
        }
        if !out.iter().any(|o| util::same_path(o, &q)) {
            out.push(q);
        }
    }
    out
}

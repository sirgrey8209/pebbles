//! macOS 진입점 (1단계: 편집기만)
//!
//! - `pb-capture`                 : 최근 히스토리로 편집기 (없으면 빈 편집기)
//! - `pb-capture <그림.png>`      : 그 PNG를 열어 편집 (새 히스토리 항목)
//! - `pb-capture --edit-entry <id>`: 히스토리 항목 하나로 편집기
//! - `pb-capture --raster-test [out.png]`: 표시 도형 래스터 점검 (창 없음)
//!
//! 찍기는 아직 macOS 기본 스크린샷(Cmd+Shift+4 등)을 쓰고, 찍은 PNG를 열어 표시를 그린다.

use crate::{editor, metrics};

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(i) = args.iter().position(|a| a == "--raster-test") {
        let out = args.get(i + 1).cloned().unwrap_or_else(|| "raster-test.png".into());
        if let Err(e) = editor::raster_test(std::path::Path::new(&out)) {
            metrics::log(&format!("raster-test 실패: {e}"));
            eprintln!("raster-test 실패: {e}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--clip-test") {
        let Some(path) = args.get(i + 1) else { return };
        match clip_test(std::path::Path::new(path)) {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("clip-test 실패: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--edit-entry") {
        if let Some(id) = args.get(i + 1) {
            editor::run_entry(id);
        }
        return;
    }
    if let Some(path) = args.iter().find(|a| !a.starts_with("--")) {
        editor::run_file(path.into());
        return;
    }
    editor::run_history();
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

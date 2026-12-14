//! `--selftest`: 화면 없이도 확인할 수 있는 부분(캡처 속도, 창 인식, 메모리)을 점검한다.
//! 결과는 로그 폴더의 selftest.txt와 selftest.bmp로 남긴다. 클립보드는 건드리지 않는다.

use std::fmt::Write as _;
use std::io::Write as _;
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};

use crate::metrics;
use crate::screen::{self, Dib};
use crate::targets;
use crate::util::*;

fn fmt_rect(r: &RECT) -> String {
    format!("({},{}) {}x{}", r.left, r.top, rect_w(r), rect_h(r))
}

fn save_bmp(path: &std::path::Path, dib: &Dib) -> std::io::Result<()> {
    let (w, h) = (dib.w as u32, dib.h as u32);
    let data_len = w * h * 4;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    f.write_all(b"BM")?;
    f.write_all(&(54 + data_len).to_le_bytes())?;
    f.write_all(&0u32.to_le_bytes())?;
    f.write_all(&54u32.to_le_bytes())?;
    f.write_all(&40u32.to_le_bytes())?;
    f.write_all(&(w as i32).to_le_bytes())?;
    f.write_all(&(-(h as i32)).to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?;
    f.write_all(&32u16.to_le_bytes())?;
    f.write_all(&[0u8; 24])?;
    for p in dib.pixels() {
        f.write_all(&p.to_le_bytes())?;
    }
    Ok(())
}

pub fn run() {
    let mut out = String::new();
    let _ = writeln!(out, "pb-capture selftest");
    let _ = writeln!(out, "baseline: {}", metrics::memory_summary());

    let vs = screen::virtual_screen();
    let _ = writeln!(out, "virtual screen: {}", fmt_rect(&vs));

    let mut times = Vec::new();
    let mut last = None;
    for _ in 0..5 {
        let t = Instant::now();
        last = screen::grab();
        let total = metrics::ms(t);
        if let Some((_, gt)) = &last {
            times.push(format!(
                "{total:.1} (alloc {:.1} blit {:.1} dim {:.1})",
                gt.alloc, gt.blit, gt.dim
            ));
        }
    }
    let _ = writeln!(out, "grab x5 (ms): {}", times.join(", "));
    let last = last.map(|(f, _)| f);

    let Some(frame) = last else {
        let _ = writeln!(out, "grab 실패");
        finish(&out);
        return;
    };
    let nonblack = frame.bright.pixels().iter().filter(|p| **p & 0xFFFFFF != 0).count();
    let _ = writeln!(
        out,
        "non-black pixels: {:.1}% (0%면 화면 잠금 등으로 캡처 불가 상태)",
        nonblack as f64 * 100.0 / frame.bright.pixels().len() as f64
    );
    let _ = writeln!(out, "with frame: {}", metrics::memory_summary());

    let t = Instant::now();
    let tg = targets::snapshot(HWND::default(), &frame);
    let _ = writeln!(out, "snapshot: {:.1}ms, {} windows", metrics::ms(t), tg.windows.len());
    for w in &tg.windows {
        let _ = writeln!(
            out,
            "  [{}] '{}' frame={} capture={}",
            w.class,
            w.title.chars().take(50).collect::<String>(),
            fmt_rect(&w.frame_rect),
            fmt_rect(&w.capture)
        );
        for s in &w.subs {
            let _ = writeln!(out, "     Unity GameView hit={} capture={}", fmt_rect(&s.hit), fmt_rect(&s.capture));
        }
    }
    for m in &tg.monitors {
        let _ = writeln!(out, "  monitor {}", fmt_rect(m));
    }

    let bmp = metrics::log_path().with_file_name("selftest.bmp");
    if let Some(d) = bmp.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match save_bmp(&bmp, &frame.bright) {
        Ok(()) => {
            let _ = writeln!(out, "saved {}", bmp.display());
        }
        Err(e) => {
            let _ = writeln!(out, "bmp 저장 실패: {e}");
        }
    }
    drop(tg);
    drop(frame);
    let _ = writeln!(out, "after release: {}", metrics::memory_summary());
    finish(&out);
}

fn finish(out: &str) {
    let path = metrics::log_path().with_file_name("selftest.txt");
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&path, out);
}

//! MCP `capture` 도구 — macOS (Windows는 `src/editor/mcp.rs`의 `capture`)
//!
//! `editor::mcp` 안의 하위 모듈로 붙어서 응답 형식·히스토리 저장 같은 나머지는 Windows와 같은 코드를 쓴다.
//! - 좌표: 화면 포인트 (주 화면 왼쪽 위 0,0, 전역 좌표). Retina 화면의 그림은 포인트의 2배 픽셀이다.
//! - 대상: screen(모든 화면을 합친 영역) · monitor:<번호>(0 = 주 화면) · window:<제목이나 앱 이름 일부>
//! - Unity Game 뷰는 macOS에서 따로 잡지 않는다 (window로 Unity 창 전체를 찍을 수 있음).

use serde_json::{Value, json};

use super::history::{self, Kind};
use super::{Reply, ipc, scaled_png, want_image};
use crate::mac::cg::Rect;
use crate::mac::{screen, targets};

pub(super) fn capture(args: &Value) -> Result<Reply, String> {
    // 떠 있는 편집기가 찍히지 않게 잠깐 숨긴다 (사라진 화면이 합성될 때까지 조금 기다림)
    let hidden = ipc::send_raw("hide") == Some(1);
    if hidden {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let grabbed = screen::grab();
    if hidden {
        let _ = ipc::send_raw("unhide");
    }
    let frame = grabbed.map_err(|e| format!("화면을 찍지 못했어요: {e}"))?;
    let snap = targets::snapshot();
    let pt = |r: &Rect| json!([r.origin.x.round(), r.origin.y.round(), r.size.w.round(), r.size.h.round()]);
    let all = union(&snap.monitors).ok_or("화면이 없어요")?;

    if args["list"].as_bool() == Some(true) {
        let monitors: Vec<Value> = snap
            .monitors
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let scale = frame.shot_at(m.origin.x + 1.0, m.origin.y + 1.0).map_or(1.0, |s| s.scale);
                json!({"target": format!("monitor:{i}"), "rect": pt(m), "scale": scale})
            })
            .collect();
        let windows: Vec<Value> = snap
            .windows
            .iter()
            .map(|w| json!({"title": w.title, "app": w.owner, "rect": pt(&w.bounds)}))
            .collect();
        return Ok(Reply {
            info: json!({
                "screen": pt(&all), "monitors": monitors, "unity_game_views": [], "windows": windows,
                "note": "좌표는 화면 포인트 (Retina는 그림 픽셀이 2배). 창 제목이 비어 있으면 화면 기록 권한이 없는 것",
            }),
            png: None,
        });
    }

    let (rect, source) = if let Some(r) = args["rect"].as_array() {
        let v: Vec<f64> = r.iter().filter_map(Value::as_f64).collect();
        if v.len() != 4 || v[2] <= 0.0 || v[3] <= 0.0 {
            return Err("rect는 [x, y, 너비, 높이]로 주세요".into());
        }
        (Rect::new(v[0], v[1], v[2], v[3]), "rect".to_string())
    } else {
        let target = args["target"].as_str().unwrap_or("screen").trim();
        let (kind, arg) = target.split_once(':').map(|(k, a)| (k.trim(), a.trim())).unwrap_or((target, ""));
        let lower = arg.to_lowercase();
        match kind {
            "screen" | "" => (all, "screen".to_string()),
            "monitor" => {
                let i: usize = if arg.is_empty() { 0 } else { arg.parse().map_err(|_| "monitor:<번호>로 주세요")? };
                let m = snap.monitors.get(i).ok_or(format!("모니터 {i}이 없어요 (모니터 {}개)", snap.monitors.len()))?;
                (*m, format!("monitor:{i}"))
            }
            "window" => {
                if arg.is_empty() {
                    return Err("window:<제목 일부>로 주세요".into());
                }
                let w = snap
                    .windows
                    .iter()
                    .find(|w| w.title.to_lowercase().contains(&lower))
                    .or_else(|| snap.windows.iter().find(|w| w.owner.to_lowercase().contains(&lower)))
                    .ok_or(format!("제목이나 앱 이름에 \"{arg}\"가 들어간 창이 없어요 (capture list: true로 목록 확인)"))?;
                let name = if w.title.is_empty() { w.owner.clone() } else { format!("{} — {}", w.owner, w.title) };
                (w.bounds, format!("window:{name}"))
            }
            "unity" => return Err("macOS에서는 Unity Game 뷰를 따로 찍지 못해요. window:Unity로 Unity 창 전체를 찍을 수 있어요".into()),
            _ => return Err(format!("모르는 target: {target}")),
        }
    };
    let rect = intersect(&rect, &all).ok_or("화면 밖 영역이에요")?;
    let (w, h, px) = crop(&frame, &rect).ok_or("화면 밖 영역이에요")?;
    drop(frame);

    let e = history::create(Kind::Image, None, w, h).map_err(|e| format!("히스토리 저장 실패: {e}"))?;
    history::write_png(&e.src, w, h, &px)?;
    let _ = history::write_thumb(&e, w, h, &px);
    Ok(Reply {
        info: json!({
            "id": e.id, "kind": "image", "width": w, "height": h, "source": source, "rect": pt(&rect),
            "path": e.src.display().to_string(),
        }),
        png: want_image(args).then(|| scaled_png(&px, w, h, args)).transpose()?,
    })
}

fn union(rs: &[Rect]) -> Option<Rect> {
    let first = rs.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.origin.x, first.origin.y, first.right(), first.bottom());
    for r in rs {
        x0 = x0.min(r.origin.x);
        y0 = y0.min(r.origin.y);
        x1 = x1.max(r.right());
        y1 = y1.max(r.bottom());
    }
    Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn intersect(a: &Rect, b: &Rect) -> Option<Rect> {
    let (x0, y0) = (a.origin.x.max(b.origin.x), a.origin.y.max(b.origin.y));
    let (x1, y1) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// 전역 포인트 영역을 그림으로. 한 화면 안이면 그 화면 픽셀 그대로,
/// 여러 화면에 걸치면 가장 촘촘한 화면 배율로 맞춰 이어 붙인다 (화면 사이 빈 곳은 검정).
fn crop(frame: &screen::Frame, r: &Rect) -> Option<(u32, u32, Vec<u32>)> {
    let hits: Vec<&screen::Shot> = frame.shots.iter().filter(|s| intersect(&s.bounds, r).is_some()).collect();
    let first = *hits.first()?;
    if hits.len() == 1 {
        let pr = first.px_rect(r)?;
        return Some((pr.2, pr.3, first.crop(pr)));
    }
    let scale = hits.iter().map(|s| s.scale).fold(1.0, f64::max);
    let (w, h) = ((r.size.w * scale).round().max(1.0) as u32, (r.size.h * scale).round().max(1.0) as u32);
    let mut px = vec![0xFF00_0000u32; (w * h) as usize];
    for s in hits {
        let Some(part) = intersect(&s.bounds, r) else { continue };
        // 출력 픽셀 범위
        let ox0 = ((part.origin.x - r.origin.x) * scale).round() as u32;
        let oy0 = ((part.origin.y - r.origin.y) * scale).round() as u32;
        let ox1 = (((part.right() - r.origin.x) * scale).round() as u32).min(w);
        let oy1 = (((part.bottom() - r.origin.y) * scale).round() as u32).min(h);
        for oy in oy0..oy1 {
            let gy = r.origin.y + (oy as f64 + 0.5) / scale;
            let sy = (((gy - s.bounds.origin.y) * s.scale) as u32).min(s.h - 1);
            for ox in ox0..ox1 {
                let gx = r.origin.x + (ox as f64 + 0.5) / scale;
                let sx = (((gx - s.bounds.origin.x) * s.scale) as u32).min(s.w - 1);
                px[(oy * w + ox) as usize] = s.px[(sy * s.w + sx) as usize] | 0xFF00_0000;
            }
        }
    }
    Some((w, h, px))
}

//! 녹화 엔진 (`--rec-host` 프로세스). Windows는 `src/recorder.rs`.
//! (작성 중: ScreenCaptureKit SCStream + AVAssetWriter)

use super::cg::Rect;

/// 실제로 녹화할 영역: 영역이 걸친 화면 안으로 자르고, 픽셀 크기를 짝수로 내린다 (H.264).
pub fn effective_region(r: &Rect) -> Rect {
    let screen = super::cg::displays()
        .into_iter()
        .map(|d| (d, unsafe { super::cg::CGDisplayBounds(d) }))
        .find(|(_, b)| b.contains(r.origin.x + r.size.w / 2.0, r.origin.y + r.size.h / 2.0));
    let Some((d, b)) = screen else { return *r };
    let scale = super::cg::display_pixels(d).0 as f64 / b.size.w.max(1.0);
    let x0 = r.origin.x.max(b.origin.x);
    let y0 = r.origin.y.max(b.origin.y);
    let x1 = r.right().min(b.right());
    let y1 = r.bottom().min(b.bottom());
    // 픽셀 단위로 짝수
    let even = |v: f64| (((v * scale).floor() as i64) & !1) as f64 / scale;
    Rect::new(x0, y0, even((x1 - x0).max(0.0)), even((y1 - y0).max(0.0)))
}

pub fn run_host(_args: &[String]) {
    for line in std::io::stdin().lines().map_while(Result::ok) {
        if line.starts_with("start") {
            crate::util::message_box("macOS 녹화는 아직 준비 중이에요.");
            return;
        }
        if line == "cancel" || line == "stop" {
            return;
        }
    }
}

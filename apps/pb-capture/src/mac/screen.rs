//! 정지 화면 캡처 (Windows는 `src/screen.rs`, GDI BitBlt)
//!
//! ScreenCaptureKit `SCScreenshotManager`로 화면(디스플레이)마다 한 장씩 동시에 찍는다.
//! 좌표: 전역 포인트(주 화면 왼쪽 위 원점, y 아래로). 픽셀은 화면마다 배율(Retina 2배)이 다를 수 있다.
//! 커서는 찍지 않는다 (Windows와 같게).

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration};

use super::cg::{self, Rect};
use crate::metrics;

/// 화면 하나의 정지 이미지
pub struct Shot {
    pub display: u32,
    /// 전역 포인트 좌표
    pub bounds: Rect,
    /// 픽셀 / 포인트
    pub scale: f64,
    pub w: u32,
    pub h: u32,
    /// BGRA (0xAARRGGBB)
    pub px: Vec<u32>,
}

impl Shot {
    /// 전역 포인트 사각형 → 이 화면의 픽셀 사각형 (x, y, w, h), 화면 밖은 잘라냄
    pub fn px_rect(&self, r: &Rect) -> Option<(u32, u32, u32, u32)> {
        let s = self.scale;
        let x0 = ((r.origin.x - self.bounds.origin.x) * s).round().clamp(0.0, self.w as f64) as u32;
        let y0 = ((r.origin.y - self.bounds.origin.y) * s).round().clamp(0.0, self.h as f64) as u32;
        let x1 = ((r.right() - self.bounds.origin.x) * s).round().clamp(0.0, self.w as f64) as u32;
        let y1 = ((r.bottom() - self.bounds.origin.y) * s).round().clamp(0.0, self.h as f64) as u32;
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
    }

    /// 픽셀 사각형을 잘라 낸다
    pub fn crop(&self, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<u32> {
        let mut out = Vec::with_capacity((w * h) as usize);
        for row in y..y + h {
            let s = (row * self.w + x) as usize;
            out.extend_from_slice(&self.px[s..s + w as usize]);
        }
        out
    }
}

/// 모든 화면의 정지 이미지
pub struct Frame {
    pub shots: Vec<Shot>,
}

impl Frame {
    /// 점이 들어 있는 화면
    pub fn shot_at(&self, x: f64, y: f64) -> Option<&Shot> {
        self.shots.iter().find(|s| s.bounds.contains(x, y))
    }
}

/// 화면 기록 권한. 없으면 시스템 설정을 열도록 요청하고 false.
pub fn ensure_permission() -> bool {
    unsafe {
        if cg::CGPreflightScreenCaptureAccess() {
            return true;
        }
        cg::CGRequestScreenCaptureAccess();
    }
    false
}

/// 공유 가능한 화면 목록 (ScreenCaptureKit)
pub fn shareable() -> Result<Retained<SCShareableContent>, String> {
    let (tx, rx) = channel();
    let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        let r = if content.is_null() {
            Err(unsafe { err.as_ref() }.map_or("화면 목록을 받지 못했어요".into(), |e| e.localizedDescription().to_string()))
        } else {
            Ok(unsafe { Retained::retain(content) }.unwrap())
        };
        let _ = tx.send(r);
    });
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "화면 목록 응답이 없어요".to_string())?
}

fn capture_display(display: &SCDisplay) -> std::sync::mpsc::Receiver<Result<Shot, String>> {
    let (tx, rx) = channel();
    unsafe {
        let id = display.displayID();
        let (pw, ph) = cg::display_pixels(id);
        let bounds = cg::CGDisplayBounds(id);
        let filter = SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), display, &NSArray::new());
        let config = SCStreamConfiguration::new();
        config.setWidth(pw);
        config.setHeight(ph);
        config.setShowsCursor(false);
        // 'BGRA'
        config.setPixelFormat(u32::from_be_bytes(*b"BGRA"));
        let block = RcBlock::new(move |img: *mut objc2_core_graphics::CGImage, err: *mut NSError| {
            let r = if img.is_null() {
                Err(err.as_ref().map_or("캡처 실패".into(), |e| e.localizedDescription().to_string()))
            } else {
                let (w, h, px) = cg::image_to_bgra(img as cg::CGImageRef);
                Ok(Shot { display: id, bounds, scale: w as f64 / bounds.size.w.max(1.0), w, h, px })
            };
            let _ = tx.send(r);
        });
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&filter, &config, Some(&block));
    }
    rx
}

/// 모든 화면을 찍는다
pub fn grab() -> Result<Frame, String> {
    let t = Instant::now();
    let content = shareable()?;
    let displays = unsafe { content.displays() };
    let t_list = metrics::ms(t);
    let pending: Vec<_> = displays.iter().map(|d| capture_display(&d)).collect();
    let mut shots = Vec::new();
    for rx in pending {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(s)) => shots.push(s),
            Ok(Err(e)) => metrics::log(&format!("grab 화면 실패: {e}")),
            Err(_) => metrics::log("grab 화면 응답 없음"),
        }
    }
    if shots.is_empty() {
        return Err("화면을 찍지 못했어요".into());
    }
    // 주 화면 먼저
    let main = unsafe { cg::CGMainDisplayID() };
    shots.sort_by_key(|s| s.display != main);
    metrics::log(&format!(
        "grab {} screens: list {t_list:.1}ms, total {:.1}ms ({})",
        shots.len(),
        metrics::ms(t),
        shots.iter().map(|s| format!("{}x{}@{}", s.w, s.h, s.scale)).collect::<Vec<_>>().join(", ")
    ));
    Ok(Frame { shots })
}

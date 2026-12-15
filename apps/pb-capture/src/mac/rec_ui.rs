//! 녹화 중 표시 (Windows는 `src/rec_ui.rs`의 indicator 부분. 영역 선택은 `overlay.rs` Mode::Record)
//!
//! 녹화 영역 바깥 3pt 빨간 테두리 RGB(255,59,48) + 위쪽 이름표 `● REC mm:ss   단축키를 짧게 눌러 정지`.
//! 클릭은 통과시키고(뒤의 앱을 그대로 쓸 수 있게) 녹화·캡처에는 찍히지 않는다. 0.5초마다 시간을 고치고
//! 녹화 프로세스가 살아 있는지 확인한다 (`flow::poll_recording`).

use std::cell::{Cell, RefCell};
use std::time::Instant;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSFontWeightSemibold, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;
use objc2_quartz_core::CALayer;

use super::cg::{self, Rect};
use super::{flow, rt};

const PAD: f64 = 4.0;
const LABEL_H: f64 = 22.0;
const LABEL_W: f64 = 300.0;

struct Indicator {
    window: Retained<NSWindow>,
    label: Retained<NSTextField>,
    t0: Instant,
}

thread_local! {
    static IND: RefCell<Option<Indicator>> = const { RefCell::new(None) };
    /// 타이머가 지난 표시를 건드리지 않게
    static GEN: Cell<u64> = const { Cell::new(0) };
}

fn cg_color(r: u8, g: u8, b: u8, a: f64) -> Retained<objc2_core_graphics::CGColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, a).CGColor()
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

/// `region`: 실제로 녹화하는 영역 (전역 포인트)
pub fn show_indicator(region: Rect) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    hide_indicator();
    let screen = cg::displays()
        .into_iter()
        .map(|d| unsafe { cg::CGDisplayBounds(d) })
        .find(|b| b.contains(region.origin.x + region.size.w / 2.0, region.origin.y + region.size.h / 2.0))
        .unwrap_or_default();
    // 이름표가 들어갈 자리가 위에 있으면 위에, 없으면 영역 안쪽 위에
    let above = region.origin.y - PAD - LABEL_H - 2.0 >= screen.origin.y;
    let top = if above { region.origin.y - PAD - LABEL_H - 2.0 } else { region.origin.y - PAD };
    let win = Rect::new(
        region.origin.x - PAD,
        top,
        (region.size.w + PAD * 2.0).max(LABEL_W + 2.0),
        region.bottom() + PAD - top,
    );
    let main_h = unsafe { cg::CGDisplayBounds(cg::CGMainDisplayID()).size.h };
    let cocoa = rect(win.origin.x, main_h - win.origin.y - win.size.h, win.size.w, win.size.h);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            cocoa,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setLevel(1000);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(false);
    window.setIgnoresMouseEvents(true);
    window.setSharingType(NSWindowSharingType::None);

    let (ww, wh) = (win.size.w, win.size.h);
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, ww, wh));
    view.setWantsLayer(true);
    let root = view.layer().expect("layer");
    // 창 안 좌표 (왼쪽 위 원점) → 레이어 (왼쪽 아래 원점)
    let flip = |x: f64, y: f64, w: f64, h: f64| rect(x, wh - y - h, w, h);
    let (rx, ry) = (region.origin.x - win.origin.x, region.origin.y - win.origin.y);
    let border = CALayer::new();
    border.setFrame(flip(rx - 3.0, ry - 3.0, region.size.w + 6.0, region.size.h + 6.0));
    border.setBorderWidth(3.0);
    border.setBorderColor(Some(&cg_color(0xFF, 0x3B, 0x30, 1.0)));
    root.addSublayer(&border);
    let ly = if above { ry - 3.0 - LABEL_H } else { ry + 4.0 };
    let lx = (rx - 3.0).max(0.0);
    let bg = CALayer::new();
    bg.setFrame(flip(lx, ly, LABEL_W, LABEL_H));
    bg.setBackgroundColor(Some(&cg_color(0x20, 0x20, 0x20, 1.0)));
    root.addSublayer(&bg);
    let label = NSTextField::labelWithString(&NSString::from_str(&text(0)), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightSemibold })));
    label.setTextColor(Some(&NSColor::whiteColor()));
    label.sizeToFit();
    let th = label.frame().size.height;
    label.setFrame(flip(lx + 8.0, ly + (LABEL_H - th) / 2.0, LABEL_W - 16.0, th));
    view.addSubview(&label);
    window.setContentView(Some(&view));
    window.orderFrontRegardless();

    let g = GEN.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    IND.with(|i| *i.borrow_mut() = Some(Indicator { window, label, t0: Instant::now() }));
    rt::after_ms(500, move || tick(g));
}

fn text(secs: u64) -> String {
    format!("● REC {:02}:{:02}   단축키를 짧게 눌러 정지", secs / 60, secs % 60)
}

fn tick(g: u64) {
    if GEN.with(|x| x.get()) != g {
        return;
    }
    flow::poll_recording();
    let alive = IND.with(|i| {
        let b = i.borrow();
        let Some(ind) = b.as_ref() else { return false };
        ind.label.setStringValue(&NSString::from_str(&text(ind.t0.elapsed().as_secs())));
        true
    });
    if alive {
        rt::after_ms(500, move || tick(g));
    }
}

pub fn hide_indicator() {
    GEN.with(|g| g.set(g.get() + 1));
    if let Some(ind) = IND.with(|i| i.borrow_mut().take()) {
        ind.window.orderOut(None);
    }
}

//! 영역 선택 오버레이 (Windows는 `src/overlay.rs` 정지 화면 + `src/rec_ui.rs` 녹화 영역 선택)
//!
//! 화면(디스플레이)마다 테두리 없는 창을 하나씩 맨 위에 띄운다. 그림은 Core Animation 레이어로 합성한다.
//! - 스크린샷(`Mode::Shot`): 찍어 둔 정지 화면을 50% 어둡게 보이고, 고른 영역만 밝게. 테두리 하늘색 RGB(0,174,255).
//! - 녹화(`Mode::Record`): 실제 화면 위에 검정 44%를 덮고, 고른 영역은 뚫어 둔다. 테두리 파랑 RGB(10,132,255).
//! 조작 (Windows와 같음): 마우스를 올리면 그 아래 창(없으면 모니터)이 잡힌다. 4pt 넘게 끌면 드래그 영역.
//!   왼쪽 버튼을 떼면 확정, 오른쪽 클릭 · Esc · 다른 앱으로 전환하면 취소.
//! 드래그 영역은 누른 화면 안으로 자른다 (macOS 캡처는 화면 단위).

use std::cell::{Cell, RefCell};
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSCursor, NSEvent, NSFont, NSFontWeightSemibold, NSResponder,
    NSRunningApplication, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSString};

use objc2_quartz_core::{CALayer, CATransaction};

use super::cg::{self, Point, Rect};
use super::screen::Frame;
use super::targets::{self, Targets};
use crate::metrics;

const DRAG_THRESHOLD: f64 = 4.0;
const ESC: u16 = 53;

pub enum Mode {
    /// 정지 화면에서 고르기 (스크린샷)
    Shot(Frame),
    /// 실제 화면 위에서 고르기 (녹화)
    Record,
}

/// 끝났을 때: (고른 영역 전역 포인트 · 취소면 None, 정지 화면)
pub type Done = Box<dyn FnOnce(Option<Rect>, Option<Frame>)>;

struct Win {
    window: Retained<OverlayWindow>,
    /// 이 화면의 전역 포인트 영역
    bounds: Rect,
    scale: f64,
    /// 고른 영역 바깥을 덮는 네 장 (위·아래·왼쪽·오른쪽)
    dims: Vec<Retained<CALayer>>,
    border: Retained<CALayer>,
    label_bg: Retained<CALayer>,
    label: Retained<NSTextField>,
}

struct Session {
    record: bool,
    frame: Option<Frame>,
    targets: Targets,
    wins: Vec<Win>,
    /// (전역 포인트 영역, 이름)
    active: Option<(Rect, &'static str)>,
    press: Option<Point>,
    dragging: bool,
    prev_app: Option<Retained<NSRunningApplication>>,
    done: Option<Done>,
    t0: Instant,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

pub fn is_active() -> bool {
    BUSY.with(|b| b.get())
}

define_class!(
    // 테두리 없는 창도 키 입력(Esc)을 받게
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PbCaptureOverlayWindow"]
    struct OverlayWindow;

    impl OverlayWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PbCaptureOverlayView"]
    struct OverlayView;

    impl OverlayView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, _e: &NSEvent) {
            on_move();
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _e: &NSEvent) {
            on_down();
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, _e: &NSEvent) {
            on_move();
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _e: &NSEvent) {
            on_up();
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, _e: &NSEvent) {}

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, _e: &NSEvent) {
            cancel();
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, e: &NSEvent) {
            if e.keyCode() == ESC {
                cancel();
            }
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &NSCursor::crosshairCursor());
        }
    }
);

fn ns_rect(r: Rect) -> CGRect {
    CGRect::new(CGPoint::new(r.origin.x, r.origin.y), CGSize::new(r.size.w, r.size.h))
}

fn cg_color(r: u8, g: u8, b: u8, a: f64) -> Retained<objc2_core_graphics::CGColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, a).CGColor()
}

/// 주 화면 높이 (전역 포인트 ↔ Cocoa 좌표 변환: Cocoa는 주 화면 왼쪽 아래가 원점, y 위로)
fn main_height() -> f64 {
    unsafe { cg::CGDisplayBounds(cg::CGMainDisplayID()).size.h }
}

/// 창 안 좌표(왼쪽 위 원점) → 레이어 좌표(왼쪽 아래 원점)
fn flip(r: Rect, h: f64) -> CGRect {
    ns_rect(Rect::new(r.origin.x, h - r.origin.y - r.size.h, r.size.w, r.size.h))
}

fn make_win(mtm: MainThreadMarker, bounds: Rect, scale: f64, image: Option<&super::screen::Shot>, record: bool) -> Win {
    let cocoa = Rect::new(bounds.origin.x, main_height() - bounds.origin.y - bounds.size.h, bounds.size.w, bounds.size.h);
    let window: Retained<OverlayWindow> = unsafe {
        msg_send![OverlayWindow::alloc(mtm), initWithContentRect: ns_rect(cocoa), styleMask: NSWindowStyleMask::Borderless, backing: NSBackingStoreType::Buffered, defer: false]
    };
    unsafe { window.setReleasedWhenClosed(false) };
    // 메뉴 막대·Dock·전체 화면 앱 위에도
    window.setLevel(1000);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary,
    );
    window.setHasShadow(false);
    window.setAcceptsMouseMovedEvents(true);
    // 투명한 곳(녹화 영역)도 마우스를 받게
    window.setIgnoresMouseEvents(false);
    // 녹화·캡처에 찍히지 않게
    window.setSharingType(NSWindowSharingType::None);
    window.setOpaque(!record);
    window.setBackgroundColor(Some(&NSColor::clearColor()));

    let size = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(bounds.size.w, bounds.size.h));
    let view: Retained<OverlayView> = unsafe { msg_send![OverlayView::alloc(mtm), initWithFrame: size] };
    view.setWantsLayer(true);
    let root = view.layer().expect("layer");

    if let Some(shot) = image {
        let img = cg::bgra_to_image(shot.w, shot.h, &shot.px);
        let base = CALayer::new();
        base.setFrame(size);
        base.setContentsScale(scale);
        unsafe { base.setContents(Some(&*(img as *const AnyObject))) };
        unsafe { cg::CGImageRelease(img) };
        root.addSublayer(&base);
    }
    let dim_alpha = if record { 0x70 as f64 / 255.0 } else { 0.5 };
    let dims: Vec<Retained<CALayer>> = (0..4)
        .map(|_| {
            let l = CALayer::new();
            l.setBackgroundColor(Some(&cg_color(0, 0, 0, dim_alpha)));
            root.addSublayer(&l);
            l
        })
        .collect();
    let border = CALayer::new();
    border.setBorderWidth(2.0);
    let color = if record { cg_color(0x0A, 0x84, 0xFF, 1.0) } else { cg_color(0, 174, 255, 1.0) };
    border.setBorderColor(Some(&color));
    border.setHidden(true);
    root.addSublayer(&border);
    let label_bg = CALayer::new();
    label_bg.setBackgroundColor(Some(&cg_color(0x20, 0x20, 0x20, 1.0)));
    label_bg.setHidden(true);
    root.addSublayer(&label_bg);
    let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightSemibold })));
    label.setTextColor(Some(&NSColor::whiteColor()));
    label.setHidden(true);
    view.addSubview(&label);

    window.setContentView(Some(&view));
    Win { window, bounds, scale, dims, border, label_bg, label }
}

/// 오버레이를 띄운다. 이미 떠 있으면 무시하고 false.
pub fn begin(mode: Mode, done: Done) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    if is_active() {
        return false;
    }
    let t0 = Instant::now();
    let record = matches!(mode, Mode::Record);
    let frame = match mode {
        Mode::Shot(f) => Some(f),
        Mode::Record => None,
    };
    let targets = targets::snapshot();
    let wins: Vec<Win> = match &frame {
        Some(f) => f.shots.iter().map(|s| make_win(mtm, s.bounds, s.scale, Some(s), false)).collect(),
        None => cg::displays()
            .into_iter()
            .map(|d| {
                let b = unsafe { cg::CGDisplayBounds(d) };
                let scale = cg::display_pixels(d).0 as f64 / b.size.w.max(1.0);
                make_win(mtm, b, scale, None, true)
            })
            .collect(),
    };
    let prev_app = NSWorkspace::sharedWorkspace().frontmostApplication();
    BUSY.with(|b| b.set(true));
    SESSION.with(|s| {
        *s.borrow_mut() = Some(Session {
            record,
            frame,
            targets,
            wins,
            active: None,
            press: None,
            dragging: false,
            prev_app,
            done: Some(done),
            t0,
        })
    });
    // 커서가 있는 화면의 창을 키 창으로 (Esc를 받게)
    let c = cg::cursor();
    NSApplication::sharedApplication(mtm).activate();
    SESSION.with(|s| {
        let s = s.borrow();
        let s = s.as_ref().unwrap();
        for w in &s.wins {
            if w.bounds.contains(c.x, c.y) {
                w.window.makeKeyAndOrderFront(None);
            } else {
                w.window.orderFrontRegardless();
            }
        }
    });
    NSCursor::crosshairCursor().set();
    on_move();
    metrics::log(&format!("overlay shown ({}) in {:.1}ms", if record { "record" } else { "shot" }, metrics::ms(t0)));
    true
}

fn on_down() {
    let c = cg::cursor();
    SESSION.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            s.press = Some(c);
            s.dragging = false;
        }
    });
}

fn on_move() {
    let c = cg::cursor();
    SESSION.with(|s| {
        let mut b = s.borrow_mut();
        let Some(s) = b.as_mut() else { return };
        let active = match s.press {
            Some(p) if s.dragging || (c.x - p.x).abs() >= DRAG_THRESHOLD || (c.y - p.y).abs() >= DRAG_THRESHOLD => {
                s.dragging = true;
                // 누른 화면 안으로
                let screen = s.wins.iter().map(|w| w.bounds).find(|b| b.contains(p.x, p.y)).unwrap_or_default();
                let cx = c.x.clamp(screen.origin.x, screen.right());
                let cy = c.y.clamp(screen.origin.y, screen.bottom());
                let r = Rect::new(p.x.min(cx), p.y.min(cy), (cx - p.x).abs(), (cy - p.y).abs());
                (r.size.w >= 1.0 && r.size.h >= 1.0).then_some((r, "영역"))
            }
            _ => s.targets.hit(c.x, c.y).map(|h| (h.rect, h.kind.label())),
        };
        if active != s.active {
            s.active = active;
            redraw(s);
        }
    });
}

fn on_up() {
    let r = SESSION.with(|s| {
        let mut b = s.borrow_mut();
        let s = b.as_mut()?;
        s.press = None;
        s.active.map(|a| a.0)
    });
    finish(r);
}

/// 취소 (Esc · 오른쪽 클릭 · 다른 앱으로 전환)
pub fn cancel() {
    if is_active() {
        finish(None);
    }
}

fn redraw(s: &Session) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    // 이름표를 붙일 화면: 고른 영역의 왼쪽 위가 있는 화면 (없으면 영역이 걸친 첫 화면)
    let label_win = s.active.and_then(|(r, _)| {
        s.wins
            .iter()
            .position(|w| w.bounds.contains(r.origin.x, r.origin.y))
            .or_else(|| s.wins.iter().position(|w| w.bounds.contains(r.origin.x + r.size.w / 2.0, r.origin.y + r.size.h / 2.0)))
    });
    let cursor = cg::cursor();
    for (i, w) in s.wins.iter().enumerate() {
        let (bw, bh) = (w.bounds.size.w, w.bounds.size.h);
        // 이 화면 기준 고른 영역 (왼쪽 위 원점)
        let local = s.active.and_then(|(r, _)| {
            let x0 = (r.origin.x - w.bounds.origin.x).clamp(0.0, bw);
            let y0 = (r.origin.y - w.bounds.origin.y).clamp(0.0, bh);
            let x1 = (r.right() - w.bounds.origin.x).clamp(0.0, bw);
            let y1 = (r.bottom() - w.bounds.origin.y).clamp(0.0, bh);
            (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
        });
        let parts = match local {
            Some(a) => [
                Rect::new(0.0, 0.0, bw, a.origin.y),
                Rect::new(0.0, a.bottom(), bw, bh - a.bottom()),
                Rect::new(0.0, a.origin.y, a.origin.x, a.size.h),
                Rect::new(a.right(), a.origin.y, bw - a.right(), a.size.h),
            ],
            None => [Rect::new(0.0, 0.0, bw, bh), Rect::default(), Rect::default(), Rect::default()],
        };
        for (l, r) in w.dims.iter().zip(parts) {
            l.setFrame(flip(r, bh));
        }
        match local {
            Some(a) => {
                // 영역 바로 바깥 2pt
                w.border.setFrame(flip(Rect::new(a.origin.x - 2.0, a.origin.y - 2.0, a.size.w + 4.0, a.size.h + 4.0), bh));
                w.border.setHidden(false);
            }
            None => w.border.setHidden(true),
        }
        // 이름표: 고른 영역의 왼쪽 위가 있는 화면에만
        let label = match (s.active, local) {
            (Some((r, kind)), Some(a)) if label_win == Some(i) => {
                let (pw, ph) = ((r.size.w * w.scale).round() as u32, (r.size.h * w.scale).round() as u32);
                let text = if s.record { format!("녹화 · {kind}  {pw} × {ph}") } else { format!("{kind}  {pw} × {ph}") };
                Some((text, a.origin.x - 2.0, a.origin.y))
            }
            (None, _) if s.record && w.bounds.contains(cursor.x, cursor.y) => {
                Some(("녹화할 영역을 드래그하거나 창을 클릭하세요 (Esc 취소)".to_string(), 16.0, 16.0 + 22.0 + 3.0))
            }
            _ => None,
        };
        match label {
            Some((text, x, top)) => {
                w.label.setStringValue(&NSString::from_str(&text));
                w.label.sizeToFit();
                let tw = w.label.frame().size.width;
                let th = w.label.frame().size.height;
                let (bw2, bh2) = (tw + 16.0, 22.0);
                // 영역 위에 자리가 없으면 영역 안쪽 위
                let y = if top - bh2 - 3.0 < 0.0 { top + 3.0 } else { top - bh2 - 3.0 };
                let x = x.clamp(0.0, (bw - bw2).max(0.0));
                let bg = Rect::new(x, y, bw2, bh2);
                w.label_bg.setFrame(flip(bg, bh));
                w.label_bg.setHidden(false);
                w.label.setFrame(flip(Rect::new(x + 8.0, y + (bh2 - th) / 2.0, tw, th), bh));
                w.label.setHidden(false);
            }
            None => {
                w.label_bg.setHidden(true);
                w.label.setHidden(true);
            }
        }
    }
    CATransaction::commit();
}

fn finish(rect: Option<Rect>) {
    let Some(mut s) = SESSION.with(|s| s.borrow_mut().take()) else { return };
    for w in &s.wins {
        w.window.orderOut(None);
    }
    BUSY.with(|b| b.set(false));
    metrics::log(&format!(
        "overlay {} after {:.0}ms: {rect:?}",
        if rect.is_some() { "commit" } else { "cancel" },
        metrics::ms(s.t0)
    ));
    if rect.is_none() {
        // 원래 앱으로 포커스를 돌려준다
        if let Some(app) = &s.prev_app {
            app.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions(0));
        }
    }
    let done = s.done.take();
    let frame = s.frame.take();
    drop(s);
    if let Some(done) = done {
        done(rect, frame);
    }
}

/// `--overlay-test`: 실제 화면 대신 바둑판 그림으로 오버레이를 띄우고, 가운데 영역을 고른 모습을
/// 레이어째 PNG로 그려 남긴다 (임시 폴더/pb-capture/overlay-test-<n>.png). 화면 내용은 찍지 않는다.
pub fn show_for_test(record: bool, rect: Rect) {
    let frame = (!record).then(|| Frame {
        shots: cg::displays()
            .into_iter()
            .map(|d| {
                let b = unsafe { cg::CGDisplayBounds(d) };
                let (w, h) = cg::display_pixels(d);
                let px = (0..w * h)
                    .map(|i| if ((i % w) / 64 + (i / w) / 64) % 2 == 0 { 0xFF3A6A9A } else { 0xFF9AB0C8 })
                    .collect();
                super::screen::Shot { display: d, bounds: b, scale: w as f64 / b.size.w, w: w as u32, h: h as u32, px }
            })
            .collect(),
    });
    let mode = match frame {
        Some(f) => Mode::Shot(f),
        None => Mode::Record,
    };
    begin(mode, Box::new(|r, _| metrics::log(&format!("overlay-test done {r:?}"))));
    SESSION.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            s.targets = Targets { windows: Vec::new(), monitors: Vec::new() };
            s.active = Some((rect, "영역"));
            redraw(s);
        }
    });
    super::rt::after_ms(500, || {
        SESSION.with(|s| {
            let b = s.borrow();
            let Some(s) = b.as_ref() else { return };
            for (i, w) in s.wins.iter().enumerate() {
                let Some(layer) = w.window.contentView().and_then(|v| v.layer()) else { continue };
                let (pw, ph) = ((w.bounds.size.w * w.scale) as usize, (w.bounds.size.h * w.scale) as usize);
                let mut px = vec![0u32; pw * ph];
                unsafe {
                    let cs = cg::CGColorSpaceCreateDeviceRGB();
                    let ctx = cg::CGBitmapContextCreate(px.as_mut_ptr() as *mut _, pw, ph, 8, pw * 4, cs, cg::ALPHA_PREMUL_FIRST | cg::BYTE_ORDER_32_LITTLE);
                    cg::CGContextScaleCTM(ctx, w.scale, w.scale);
                    layer.renderInContext(&*(ctx as *const objc2_core_graphics::CGContext));
                    cg::CGContextRelease(ctx);
                    cg::CGColorSpaceRelease(cs);
                }
                let path = crate::handoff::temp_dir().join(format!("overlay-test-{}{i}.png", if s.record { "record-" } else { "" }));
                let _ = std::fs::create_dir_all(crate::handoff::temp_dir());
                let rgba: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8]).collect();
                if let Ok(f) = std::fs::File::create(&path) {
                    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), pw as u32, ph as u32);
                    enc.set_color(png::ColorType::Rgba);
                    enc.set_depth(png::BitDepth::Eight);
                    let _ = enc.write_header().and_then(|mut wr| wr.write_image_data(&rgba));
                }
                println!("{}", path.display());
            }
        });
        finish(None);
    });
}

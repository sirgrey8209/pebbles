//! 단축키 바꾸기 팝업 (Windows는 `src/hotkey_ui.rs`, 같은 모양·문구)
//!
//! 화면 가운데 400×170 어두운 창: 제목 "새 단축키를 누르세요", 큰 글씨로 누르는 조합, 아래 상태 줄.
//! 보조 키를 누르고 있으면 `⌃ + ⇧ + …`, 조합을 누르면 바로 바꾼다 (되면 초록, 안 되면 빨강 이유).
//! 바뀌면 0.9초 보여 준 뒤 닫는다. Esc 또는 다른 앱으로 넘어가면 취소.
//! 팝업이 떠 있는 동안 지금 단축키를 눌러도 캡처하지 않는다 (`is_open`).

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSEvent, NSEventModifierFlags, NSFont, NSFontWeightRegular,
    NSFontWeightSemibold, NSResponder, NSTextAlignment, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSObject, NSString};
use objc2_quartz_core::CALayer;

use super::hotkey::{self, ALT, CMD, CTRL, Hotkey, SHIFT};
use super::{cg, rt};

const W: f64 = 400.0;
const H: f64 = 170.0;
const ESC: u16 = 53;

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Hint,
    Ok,
    Error,
}

struct Popup {
    window: Retained<PopupWindow>,
    big: Retained<NSTextField>,
    status: Retained<NSTextField>,
    /// 마지막으로 누른 조합과 결과
    last: Option<(Hotkey, Tone)>,
    message: String,
    closing: bool,
    on_changed: Box<dyn Fn()>,
}

thread_local! {
    static POPUP: RefCell<Option<Popup>> = const { RefCell::new(None) };
    static HELD: Cell<u32> = const { Cell::new(0) };
}

pub fn is_open() -> bool {
    POPUP.with(|p| p.borrow().is_some())
}

define_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PbCaptureHotkeyWindow"]
    struct PopupWindow;

    impl PopupWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key(&self) {
            unsafe {
                let _: () = msg_send![super(self), resignKeyWindow];
            }
            // 다른 곳을 누르면 취소
            rt::main_async(|| close());
        }
    }
);

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PbCaptureHotkeyView"]
    struct KeyView;

    impl KeyView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, e: &NSEvent) {
            on_key(e);
        }

        // ⌘ 조합은 keyDown보다 먼저 여기로 온다
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, e: &NSEvent) -> bool {
            on_key(e);
            true
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, e: &NSEvent) {
            HELD.with(|h| h.set(mods_of(e.modifierFlags())));
            update();
        }
    }
);

fn mods_of(f: NSEventModifierFlags) -> u32 {
    let mut m = 0;
    for (flag, bit) in [
        (NSEventModifierFlags::Control, CTRL),
        (NSEventModifierFlags::Option, ALT),
        (NSEventModifierFlags::Shift, SHIFT),
        (NSEventModifierFlags::Command, CMD),
    ] {
        if f.contains(flag) {
            m |= bit;
        }
    }
    m
}

fn on_key(e: &NSEvent) {
    if e.r#type() != objc2_app_kit::NSEventType::KeyDown {
        return;
    }
    if e.keyCode() == ESC {
        close();
        return;
    }
    if e.isARepeat() {
        return;
    }
    on_combo(Hotkey::new(mods_of(e.modifierFlags()), e.keyCode()));
}

fn on_combo(hk: Hotkey) {
    let done = POPUP.with(|p| {
        let mut b = p.borrow_mut();
        let p = b.as_mut()?;
        if p.closing {
            return None;
        }
        let (tone, msg) = match hk.check() {
            Err(why) => (Tone::Error, why.to_string()),
            Ok(()) => match hotkey::change(hk) {
                hotkey::Change::Same => (Tone::Ok, "지금 단축키와 같아요".to_string()),
                hotkey::Change::Changed => {
                    (p.on_changed)();
                    (Tone::Ok, "단축키를 바꿨어요".to_string())
                }
                hotkey::Change::Taken => (Tone::Error, "등록하지 못했어요 · 다른 조합을 눌러 주세요".to_string()),
            },
        };
        p.last = Some((hk, tone));
        p.message = msg;
        p.closing = tone == Tone::Ok;
        Some(p.closing)
    });
    update();
    if done == Some(true) {
        rt::after_ms(900, close);
    }
}

fn spaced(label: String) -> String {
    // ⌃⇧C → ⌃ + ⇧ + C
    let mut parts: Vec<String> = Vec::new();
    let mut key = String::new();
    for ch in label.chars() {
        if "⌃⌥⇧⌘".contains(ch) && key.is_empty() {
            parts.push(ch.to_string());
        } else {
            key.push(ch);
        }
    }
    parts.push(key);
    parts.join(" + ")
}

fn rgb(r: u8, g: u8, b: u8) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 1.0)
}

fn update() {
    let held = HELD.with(|h| h.get());
    POPUP.with(|p| {
        let b = p.borrow();
        let Some(p) = b.as_ref() else { return };
        let (big, big_color) = if held != 0 && !p.closing {
            let mut s: Vec<&str> = Vec::new();
            for (bit, n) in [(CTRL, "⌃"), (ALT, "⌥"), (SHIFT, "⇧"), (CMD, "⌘")] {
                if held & bit != 0 {
                    s.push(n);
                }
            }
            s.push("…");
            (s.join(" + "), rgb(255, 255, 255))
        } else if let Some((hk, tone)) = p.last {
            (spaced(hk.label()), if tone == Tone::Ok { rgb(0x5E, 0xE0, 0xA0) } else { rgb(255, 255, 255) })
        } else {
            (spaced(hotkey::label()), rgb(0x7A, 0x7A, 0x90))
        };
        p.big.setStringValue(&NSString::from_str(&big));
        p.big.setTextColor(Some(&big_color));
        let tone = p.last.map_or(Tone::Hint, |l| l.1);
        let (status, color) = match tone {
            Tone::Hint if held != 0 => ("Esc 누르면 취소".to_string(), rgb(0x8A, 0x8A, 0xA0)),
            Tone::Hint => (format!("{} · Esc 취소", p.message), rgb(0x8A, 0x8A, 0xA0)),
            Tone::Error => (p.message.clone(), rgb(0xFF, 0x7A, 0x7A)),
            Tone::Ok => (p.message.clone(), rgb(0x5E, 0xE0, 0xA0)),
        };
        p.status.setStringValue(&NSString::from_str(&status));
        p.status.setTextColor(Some(&color));
    });
}

fn text(mtm: MainThreadMarker, view: &NSView, y_top: f64, h: f64, font: Retained<NSFont>, color: Retained<NSColor>) -> Retained<NSTextField> {
    let t = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    t.setFont(Some(&font));
    t.setTextColor(Some(&color));
    t.setAlignment(NSTextAlignment::Center);
    t.setFrame(CGRect::new(CGPoint::new(16.0, H - y_top - h), CGSize::new(W - 32.0, h)));
    view.addSubview(&t);
    t
}

/// 팝업을 띄운다 (이미 떠 있으면 앞으로). `on_changed`: 단축키가 바뀌었을 때 (메뉴 막대 안내 갱신)
pub fn show(on_changed: Box<dyn Fn()>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    if let Some(w) = POPUP.with(|p| p.borrow().as_ref().map(|p| p.window.clone())) {
        NSApplication::sharedApplication(mtm).activate();
        w.makeKeyAndOrderFront(None);
        return;
    }
    // 커서가 있는 화면 가운데
    let c = cg::cursor();
    let screen = cg::displays()
        .into_iter()
        .map(|d| unsafe { cg::CGDisplayBounds(d) })
        .find(|b| b.contains(c.x, c.y))
        .unwrap_or_else(|| unsafe { cg::CGDisplayBounds(cg::CGMainDisplayID()) });
    let main_h = unsafe { cg::CGDisplayBounds(cg::CGMainDisplayID()).size.h };
    let x = screen.origin.x + (screen.size.w - W) / 2.0;
    let y_top = screen.origin.y + (screen.size.h - H) / 2.0;
    let frame = CGRect::new(CGPoint::new(x, main_h - y_top - H), CGSize::new(W, H));
    let window: Retained<PopupWindow> = unsafe {
        msg_send![PopupWindow::alloc(mtm), initWithContentRect: frame, styleMask: NSWindowStyleMask::Borderless, backing: NSBackingStoreType::Buffered, defer: false]
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setLevel(101); // 팝업 메뉴 높이
    window.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(true);

    let view: Retained<KeyView> = unsafe { msg_send![KeyView::alloc(mtm), initWithFrame: CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(W, H))] };
    view.setWantsLayer(true);
    let root = view.layer().expect("layer");
    root.setBackgroundColor(Some(&rgb(0x1E, 0x1E, 0x26).CGColor()));
    root.setCornerRadius(10.0);
    root.setBorderWidth(1.0);
    root.setBorderColor(Some(&rgb(0x45, 0x45, 0x58).CGColor()));
    root.setMasksToBounds(true);
    let accent = CALayer::new();
    accent.setFrame(CGRect::new(CGPoint::new(0.0, H - 3.0), CGSize::new(W, 3.0)));
    accent.setBackgroundColor(Some(&rgb(0x5B, 0x4B, 0xDB).CGColor()));
    root.addSublayer(&accent);

    let title = text(mtm, &view, 18.0, 24.0, NSFont::systemFontOfSize_weight(14.0, unsafe { NSFontWeightRegular }), rgb(0xB8, 0xB8, 0xC8));
    title.setStringValue(&NSString::from_str("새 단축키를 누르세요"));
    let big = text(mtm, &view, 52.0, 44.0, NSFont::systemFontOfSize_weight(28.0, unsafe { NSFontWeightSemibold }), rgb(0x7A, 0x7A, 0x90));
    let status = text(mtm, &view, 116.0, 22.0, NSFont::systemFontOfSize(12.0), rgb(0x8A, 0x8A, 0xA0));
    window.setContentView(Some(&view));

    HELD.with(|h| h.set(0));
    POPUP.with(|p| {
        *p.borrow_mut() = Some(Popup {
            window: window.clone(),
            big,
            status,
            last: None,
            message: "지금 단축키".into(),
            closing: false,
            on_changed,
        })
    });
    update();
    NSApplication::sharedApplication(mtm).activate();
    window.makeKeyAndOrderFront(None);
    window.makeFirstResponder(Some(&view));
}

pub fn close() {
    let Some(p) = POPUP.with(|p| p.borrow_mut().take()) else { return };
    p.window.orderOut(None);
}

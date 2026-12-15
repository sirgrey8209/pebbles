//! 상주 프로세스: 메뉴 막대 아이콘 · 전역 단축키 (Windows는 `src/main.rs`의 트레이 부분)
//!
//! - Dock에 나타나지 않는 앱(Accessory)으로 실행한다.
//! - 메뉴 막대 아이콘: 클릭 = 편집기 열기, 오른쪽 클릭(또는 Control+클릭) = 메뉴 (Windows 트레이와 같게).
//! - 메뉴: 영역 캡처 · 편집기 열기 · 단축키 바꾸기… · 로그인 시 자동 실행 · 종료 (Windows 트레이 메뉴와 같은 구성.
//!   녹화는 단축키 길게 누르기로만 시작한다)
//! - 한 번만 실행: 상주 소켓(`pb-capture-tray.sock`)을 이미 다른 프로세스가 받고 있으면 끝낸다.

use std::cell::OnceCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSEventMask, NSEventModifierFlags, NSEventType,
    NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSData, NSNotification, NSObject, NSObjectProtocol, NSString};

use super::{autostart, flow, hotkey, hotkey_ui, overlay, rt};
use crate::editor::ipc;
use crate::{metrics, util};

static ICON_PNG: &[u8] = include_bytes!("../../../../assets/icons/pb-capture-256.png");

#[derive(Default)]
struct Ivars {
    item: OnceCell<Retained<NSStatusItem>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PbCaptureTray"]
    #[ivars = Ivars]
    struct Tray;

    unsafe impl NSObjectProtocol for Tray {}

    unsafe impl NSApplicationDelegate for Tray {
        /// 다른 앱으로 넘어가면 영역 선택은 취소 (Windows: 오버레이가 비활성화되면 취소)
        #[unsafe(method(applicationDidResignActive:))]
        fn did_resign_active(&self, _n: &NSNotification) {
            overlay::cancel();
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _n: &NSNotification) {
            flow::shutdown();
            let _ = std::fs::remove_file(ipc::sock_path("tray"));
            metrics::log("=== exit ===");
        }
    }

    impl Tray {
        #[unsafe(method(trayClicked:))]
        fn tray_clicked(&self, _sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            let ev = NSApplication::sharedApplication(mtm).currentEvent();
            let menu = ev.is_some_and(|e| {
                e.r#type() == NSEventType::RightMouseUp || e.modifierFlags().contains(NSEventModifierFlags::Control)
            });
            if menu {
                self.show_menu();
            } else {
                flow::open_editor();
            }
        }

        #[unsafe(method(capture:))]
        fn capture(&self, _sender: Option<&AnyObject>) {
            // 메뉴가 닫힌 뒤에 찍는다 (메뉴가 화면에 남지 않게)
            rt::after_ms(150, flow::begin_capture);
        }

        #[unsafe(method(record:))]
        fn record(&self, _sender: Option<&AnyObject>) {
            if flow::is_recording() {
                flow::stop_recording();
            } else {
                rt::after_ms(150, flow::begin_record_select);
            }
        }

        #[unsafe(method(openEditor:))]
        fn open_editor(&self, _sender: Option<&AnyObject>) {
            flow::open_editor();
        }

        #[unsafe(method(changeHotkey:))]
        fn change_hotkey(&self, _sender: Option<&AnyObject>) {
            hotkey_ui::show(Box::new(refresh_tooltip));
        }

        #[unsafe(method(toggleAutostart:))]
        fn toggle_autostart(&self, _sender: Option<&AnyObject>) {
            let on = !matches!(autostart::state(), autostart::State::On);
            if let Err(e) = autostart::set(on) {
                util::message_box(&format!("자동 실행 설정을 바꾸지 못했어요.\n{e}"));
            }
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

impl Tray {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        unsafe { msg_send![super(this), init] }
    }

    fn item(&self, title: &str, action: Sel, key: &str, mods: NSEventModifierFlags) -> Retained<NSMenuItem> {
        let mtm = self.mtm();
        let it = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        };
        it.setKeyEquivalentModifierMask(mods);
        unsafe { it.setTarget(Some(self)) };
        it
    }

    fn show_menu(&self) {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        // 단축키를 메뉴 오른쪽에 macOS 기호로 보인다 (메뉴 안에서만 쓰이는 표시)
        let (key, mods) = hotkey::active().map_or((String::new(), NSEventModifierFlags::empty()), |h| key_equiv(h));
        menu.addItem(&self.item("영역 캡처", sel!(capture:), &key, mods));
        menu.addItem(&self.item("편집기 열기", sel!(openEditor:), "", NSEventModifierFlags::empty()));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&self.item(&format!("단축키 바꾸기… ({})", hotkey::label()), sel!(changeHotkey:), "", NSEventModifierFlags::empty()));
        let auto = self.item("로그인 시 자동 실행", sel!(toggleAutostart:), "", NSEventModifierFlags::empty());
        match autostart::state() {
            autostart::State::On => auto.setState(1),
            autostart::State::Off => auto.setState(0),
            autostart::State::Other(p) => {
                auto.setState(0);
                auto.setToolTip(Some(&NSString::from_str(&format!("다른 위치의 실행 파일로 등록됨: {p}\n누르면 지금 실행 파일로 바꿔요"))));
            }
        }
        menu.addItem(&auto);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&self.item("종료", sel!(quit:), "", NSEventModifierFlags::empty()));
        if let Some(item) = self.ivars().item.get() {
            #[allow(deprecated)]
            item.popUpStatusItemMenu(&menu);
        }
    }
}

/// 단축키 → 메뉴 표시용 키 글자와 보조 키
fn key_equiv(h: hotkey::Hotkey) -> (String, NSEventModifierFlags) {
    let mut m = NSEventModifierFlags::empty();
    for (bit, flag) in [
        (hotkey::CTRL, NSEventModifierFlags::Control),
        (hotkey::ALT, NSEventModifierFlags::Option),
        (hotkey::SHIFT, NSEventModifierFlags::Shift),
        (hotkey::CMD, NSEventModifierFlags::Command),
    ] {
        if h.mods & bit != 0 {
            m |= flag;
        }
    }
    let name = hotkey::key_name(h.code);
    // 글자 하나짜리만 메뉴 키로 보인다 (F키 등은 제목의 단축키 표시로 충분)
    let key = if name.chars().count() == 1 { name.to_lowercase() } else { String::new() };
    (key, m)
}

thread_local! {
    static TRAY: OnceCell<Retained<Tray>> = const { OnceCell::new() };
}

fn refresh_tooltip() {
    TRAY.with(|t| {
        let Some(t) = t.get() else { return };
        let Some(item) = t.ivars().item.get() else { return };
        if let Some(b) = item.button(t.mtm()) {
            b.setToolTip(Some(&NSString::from_str(&format!("pebbles-capture ({})", hotkey::label()))));
        }
    });
}

/// 알림 (Windows 트레이 풍선 자리). 앱 번들이 아니어도 되게 osascript로 띄운다.
pub fn notify(title: &str, text: &str) {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("display notification \"{}\" with title \"{}\"", esc(text), esc(title));
    let _ = std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).spawn();
}

pub fn run(just_installed: bool) {
    let mtm = MainThreadMarker::new().expect("main thread");
    // 한 번만 실행
    let served = ipc::serve("tray", |cmd| {
        match cmd {
            "capture" => rt::main_async(flow::capture_from_editor),
            // 점검용: 떠 있는 영역 선택 취소
            "cancel" => rt::main_async(overlay::cancel),
            "quit" => rt::main_async(|| NSApplication::sharedApplication(MainThreadMarker::new().unwrap()).terminate(None)),
            _ => return 0,
        }
        1
    });
    if served.is_err() {
        metrics::log("tray: 이미 실행 중");
        return;
    }
    metrics::log("=== start ===");

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let tray = Tray::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*tray)));

    let item = NSStatusBar::systemStatusBar().statusItemWithLength(-2.0);
    if let Some(button) = item.button(mtm) {
        if let Some(img) = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(ICON_PNG)) {
            img.setSize(CGSize::new(18.0, 18.0));
            button.setImage(Some(&img));
        }
        unsafe {
            button.setTarget(Some(&tray));
            button.setAction(Some(sel!(trayClicked:)));
        }
        button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
    }
    let _ = tray.ivars().item.set(item);
    TRAY.with(|t| {
        let _ = t.set(tray.clone());
    });

    hotkey::install(flow::on_hotkey);
    let registered = hotkey::register_at_startup();
    refresh_tooltip();
    if just_installed {
        notify("pb-capture를 설치했어요", "메뉴 막대 아이콘을 누르면 편집기가 열려요.");
    }
    match registered {
        hotkey::Startup::Ok => {}
        hotkey::Startup::Fallback { wanted } => notify(
            &format!("단축키를 대신 등록했어요: {}", hotkey::label()),
            &format!("{wanted} 키는 등록하지 못했어요. 메뉴 막대 아이콘 › 단축키 바꾸기에서 바꿀 수 있어요."),
        ),
        hotkey::Startup::None => util::message_box(
            "단축키를 등록하지 못했어요.\n메뉴 막대 아이콘 › 단축키 바꾸기에서 다른 조합을 누르거나, 메뉴에서 바로 캡처할 수 있어요.",
        ),
    }
    if !super::screen::ensure_permission() {
        notify("화면 기록 권한이 필요해요", "시스템 설정 › 개인정보 보호 및 보안 › 화면 및 시스템 오디오 기록에서 켜 주세요.");
    }
    rt::after_ms(3000, || metrics::log(&format!("idle 3s: {}", metrics::memory_summary())));
    app.run();
}

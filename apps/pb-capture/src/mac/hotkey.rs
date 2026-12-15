//! macOS 전역 단축키 (Windows는 `src/hotkey.rs`)
//!
//! - Carbon `RegisterEventHotKey`: 누른 순간과 뗀 순간을 모두 알려 준다 (Windows처럼 키 상태를 훑을 필요가 없다).
//! - 시작할 때: 저장해 둔 키 → Ctrl+Shift+C → Ctrl+Option+A 순서로 등록을 시도한다.
//! - 설정 파일에는 Windows와 같은 글자 표기(`Ctrl+Shift+C`)로 남기고, 메뉴에는 macOS 기호(⌃⇧C)로 보인다.
//! - macOS 15부터는 보조 키가 Option(⌥)뿐이거나 Shift+Option뿐인 단축키를 등록할 수 없다 → Ctrl·Cmd 중 하나를 요구한다.
//! - macOS는 다른 앱이 같은 조합을 등록했는지 알려 주지 않는다 (등록은 성공하고 먼저 등록한 앱이 받는다).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::metrics;

pub const CTRL: u32 = 1 << 12; // controlKey
pub const ALT: u32 = 1 << 11; // optionKey
pub const SHIFT: u32 = 1 << 9; // shiftKey
pub const CMD: u32 = 1 << 8; // cmdKey

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hotkey {
    /// CTRL | ALT | SHIFT | CMD (Carbon 보조 키 비트)
    pub mods: u32,
    /// macOS 가상 키 코드 (kVK_*)
    pub code: u16,
}

/// (키 코드, 이름). 이름은 설정 파일·표시에 같이 쓴다.
const KEYS: &[(u16, &str)] = &[
    (0x00, "A"), (0x0B, "B"), (0x08, "C"), (0x02, "D"), (0x0E, "E"), (0x03, "F"), (0x05, "G"), (0x04, "H"),
    (0x22, "I"), (0x26, "J"), (0x28, "K"), (0x25, "L"), (0x2E, "M"), (0x2D, "N"), (0x1F, "O"), (0x23, "P"),
    (0x0C, "Q"), (0x0F, "R"), (0x01, "S"), (0x11, "T"), (0x20, "U"), (0x09, "V"), (0x0D, "W"), (0x07, "X"),
    (0x10, "Y"), (0x06, "Z"),
    (0x1D, "0"), (0x12, "1"), (0x13, "2"), (0x14, "3"), (0x15, "4"), (0x17, "5"), (0x16, "6"), (0x1A, "7"),
    (0x1C, "8"), (0x19, "9"),
    (0x7A, "F1"), (0x78, "F2"), (0x63, "F3"), (0x76, "F4"), (0x60, "F5"), (0x61, "F6"), (0x62, "F7"), (0x64, "F8"),
    (0x65, "F9"), (0x6D, "F10"), (0x67, "F11"), (0x6F, "F12"), (0x69, "F13"), (0x6B, "F14"), (0x71, "F15"),
    (0x6A, "F16"), (0x40, "F17"), (0x4F, "F18"), (0x50, "F19"), (0x5A, "F20"),
    (0x31, "Space"), (0x24, "Enter"), (0x30, "Tab"), (0x33, "Backspace"), (0x35, "Esc"), (0x75, "Delete"),
    (0x73, "Home"), (0x77, "End"), (0x74, "PageUp"), (0x79, "PageDown"),
    (0x7B, "Left"), (0x7E, "Up"), (0x7C, "Right"), (0x7D, "Down"),
    (0x29, ";"), (0x27, "'"), (0x2B, ","), (0x2F, "."), (0x2C, "/"), (0x2A, "\\"), (0x21, "["), (0x1E, "]"),
    (0x32, "`"), (0x1B, "-"), (0x18, "="),
];

fn is_fkey(code: u16) -> bool {
    key_name(code).strip_prefix('F').is_some_and(|n| n.parse::<u8>().is_ok())
}

pub fn key_name(code: u16) -> String {
    KEYS.iter()
        .find(|(c, _)| *c == code)
        .map(|(_, n)| n.to_string())
        .unwrap_or_else(|| format!("Key{code:02X}"))
}

impl Hotkey {
    pub const fn new(mods: u32, code: u16) -> Self {
        Self { mods, code }
    }

    /// 설정 파일용 `Ctrl+Alt+Shift+Cmd+키` (Windows 표기와 같은 꼴, Alt = Option)
    pub fn name(&self) -> String {
        let mut parts: Vec<String> = [(CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift"), (CMD, "Cmd")]
            .iter()
            .filter(|(b, _)| self.mods & b != 0)
            .map(|(_, n)| n.to_string())
            .collect();
        parts.push(key_name(self.code));
        parts.join("+")
    }

    /// 메뉴 표시용 macOS 기호 `⌃⌥⇧⌘C`
    pub fn label(&self) -> String {
        let mut s: String = [(CTRL, "⌃"), (ALT, "⌥"), (SHIFT, "⇧"), (CMD, "⌘")]
            .iter()
            .filter(|(b, _)| self.mods & b != 0)
            .map(|(_, n)| *n)
            .collect();
        s += &key_name(self.code);
        s
    }

    pub fn parse(s: &str) -> Option<Self> {
        let mut mods = 0;
        let mut code = None;
        for t in s.split('+').map(str::trim) {
            match t.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods |= CTRL,
                "alt" | "option" | "opt" => mods |= ALT,
                "shift" => mods |= SHIFT,
                "cmd" | "command" | "win" => mods |= CMD,
                _ => code = KEYS.iter().find(|(_, n)| n.eq_ignore_ascii_case(t)).map(|(c, _)| *c),
            }
        }
        code.map(|code| Self { mods, code })
    }

    fn pack(self) -> u32 {
        (self.mods << 16) | self.code as u32 | 0x8000_0000
    }

    fn unpack(v: u32) -> Option<Self> {
        (v != 0).then_some(Self { mods: (v >> 16) & 0x7FFF, code: (v & 0xFFFF) as u16 })
    }

    /// 단축키로 쓸 수 있는 조합인지. 안 되면 이유.
    pub fn check(&self) -> Result<(), &'static str> {
        if !is_fkey(self.code) && self.mods & (CTRL | CMD) == 0 {
            return Err("⌃ Control · ⌘ Command 중 하나와 함께 눌러 주세요");
        }
        Ok(())
    }
}

const DEFAULTS: [Hotkey; 2] = [Hotkey::new(CTRL | SHIFT, 0x08), Hotkey::new(CTRL | ALT, 0x00)];

static ACTIVE: AtomicU32 = AtomicU32::new(0);

pub fn active() -> Option<Hotkey> {
    Hotkey::unpack(ACTIVE.load(Ordering::Relaxed))
}

fn set_active(hk: Option<Hotkey>) {
    ACTIVE.store(hk.map_or(0, Hotkey::pack), Ordering::Relaxed);
}

/// 메뉴 표시용 (기호)
pub fn label() -> String {
    active().map_or("단축키 없음".into(), |h| h.label())
}

// ---------- Carbon ----------

type OSStatus = i32;
type EventRef = *mut c_void;
type EventHandlerCallRef = *mut c_void;
type EventHotKeyRef = *mut c_void;

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const K_EVENT_HOTKEY_PRESSED: u32 = 5;
const K_EVENT_HOTKEY_RELEASED: u32 = 6;
const SIGNATURE: u32 = u32::from_be_bytes(*b"pbcp");

type Handler = extern "C" fn(EventHandlerCallRef, EventRef, *mut c_void) -> OSStatus;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        num_types: u32,
        list: *const EventTypeSpec,
        user_data: *mut c_void,
        out_ref: *mut *mut c_void,
    ) -> OSStatus;
    fn RegisterEventHotKey(
        code: u32,
        mods: u32,
        id: EventHotKeyID,
        target: *mut c_void,
        options: u32,
        out_ref: *mut EventHotKeyRef,
    ) -> OSStatus;
    fn UnregisterEventHotKey(r: EventHotKeyRef) -> OSStatus;
    fn GetEventKind(e: EventRef) -> u32;
}

thread_local! {
    static REF: std::cell::Cell<EventHotKeyRef> = const { std::cell::Cell::new(std::ptr::null_mut()) };
    static ON_EVENT: std::cell::RefCell<Option<Box<dyn Fn(bool)>>> = const { std::cell::RefCell::new(None) };
}

extern "C" fn on_carbon(_next: EventHandlerCallRef, event: EventRef, _user: *mut c_void) -> OSStatus {
    let pressed = match unsafe { GetEventKind(event) } {
        K_EVENT_HOTKEY_PRESSED => true,
        K_EVENT_HOTKEY_RELEASED => false,
        _ => return 0,
    };
    ON_EVENT.with(|f| {
        if let Some(f) = f.borrow().as_ref() {
            f(pressed);
        }
    });
    0
}

/// 누름·뗌 알림을 받을 함수를 연결한다 (메인 스레드, 한 번)
pub fn install(on_event: impl Fn(bool) + 'static) {
    ON_EVENT.with(|f| *f.borrow_mut() = Some(Box::new(on_event)));
    let specs = [
        EventTypeSpec { class: K_EVENT_CLASS_KEYBOARD, kind: K_EVENT_HOTKEY_PRESSED },
        EventTypeSpec { class: K_EVENT_CLASS_KEYBOARD, kind: K_EVENT_HOTKEY_RELEASED },
    ];
    let mut out = std::ptr::null_mut();
    let st = unsafe {
        InstallEventHandler(GetApplicationEventTarget(), on_carbon, specs.len() as u32, specs.as_ptr(), std::ptr::null_mut(), &mut out)
    };
    if st != 0 {
        metrics::log(&format!("hotkey: InstallEventHandler 실패 {st}"));
    }
}

fn register(hk: Hotkey) -> Result<EventHotKeyRef, OSStatus> {
    let mut r = std::ptr::null_mut();
    let id = EventHotKeyID { signature: SIGNATURE, id: 1 };
    let st = unsafe { RegisterEventHotKey(hk.code as u32, hk.mods, id, GetApplicationEventTarget(), 0, &mut r) };
    if st == 0 { Ok(r) } else { Err(st) }
}

fn unregister_current() {
    let r = REF.with(|c| c.replace(std::ptr::null_mut()));
    if !r.is_null() {
        unsafe {
            UnregisterEventHotKey(r);
        }
    }
}

pub enum Startup {
    Ok,
    Fallback { wanted: String },
    None,
}

pub fn register_at_startup() -> Startup {
    let mut order: Vec<Hotkey> = load().into_iter().collect();
    for d in DEFAULTS {
        if !order.contains(&d) {
            order.push(d);
        }
    }
    let wanted = order[0];
    for &hk in &order {
        match register(hk) {
            Ok(r) => {
                REF.with(|c| c.set(r));
                set_active(Some(hk));
                metrics::log(&format!("hotkey {} 등록", hk.name()));
                return if hk == wanted { Startup::Ok } else { Startup::Fallback { wanted: wanted.label() } };
            }
            Err(e) => metrics::log(&format!("hotkey {} 등록 실패: {e}", hk.name())),
        }
    }
    Startup::None
}

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Same,
    Changed,
    Taken,
}

/// 단축키를 바꾼다. 새 키 등록에 실패하면 지금 키를 그대로 둔다.
pub fn change(hk: Hotkey) -> Change {
    if active() == Some(hk) {
        return Change::Same;
    }
    let prev = active();
    unregister_current();
    match register(hk) {
        Ok(r) => {
            REF.with(|c| c.set(r));
            set_active(Some(hk));
            crate::settings::set("hotkey", &hk.name());
            metrics::log(&format!("hotkey {}로 바꿈", hk.name()));
            Change::Changed
        }
        Err(e) => {
            metrics::log(&format!("hotkey {}로 바꾸기 실패: {e}", hk.name()));
            match prev.map(register) {
                Some(Ok(r)) => REF.with(|c| c.set(r)),
                _ => set_active(None),
            }
            Change::Taken
        }
    }
}

fn load() -> Option<Hotkey> {
    Hotkey::parse(&crate::settings::get("hotkey")?)
}

//! 전역 단축키: 등록 · 바꾸기 · 설정 파일
//!
//! - 단축키 = 보조 키(Ctrl·Alt·Shift·Win) 조합 + 주 키 하나. 주 키는 길게 누르기(녹화) 판정에도 쓴다.
//! - 시작할 때: 저장해 둔 키 → PrintScreen → Ctrl+Alt+A 순서로 등록을 시도한다.
//! - 트레이 메뉴 › 단축키 바꾸기 → 화면 가운데 입력 팝업(`hotkey_ui`)에서 새 조합을 눌러 바꾼다.
//!   다른 앱이 이미 등록한 조합이면 바꾸지 않고 알린다.
//! - 고른 키는 `%LOCALAPPDATA%\pebbles\capture\settings.txt`에 남긴다 (`hotkey<TAB>Ctrl+Alt+A` 꼴).
//!
//! Windows에는 어느 앱이 단축키를 등록했는지 알려 주는 API가 없어서, "사용 중"은 직접 등록해 보고 판단한다.

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

use crate::metrics;

/// 트레이 창에 등록하는 단축키 번호 (WM_HOTKEY의 wParam)
pub const ID: i32 = 1;
/// 사용 중인지 확인할 때 잠깐 쓰는 번호
const PROBE_ID: i32 = 2;

pub const CTRL: u32 = MOD_CONTROL.0;
pub const ALT: u32 = MOD_ALT.0;
pub const SHIFT: u32 = MOD_SHIFT.0;
pub const WIN: u32 = MOD_WIN.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hotkey {
    /// CTRL | ALT | SHIFT | WIN
    pub mods: u32,
    pub vk: u16,
}

impl Hotkey {
    pub const fn new(mods: u32, vk: VIRTUAL_KEY) -> Self {
        Self { mods, vk: vk.0 }
    }

    /// `Win+Ctrl+Alt+Shift+키` (설정 파일·메뉴 표시용)
    pub fn label(&self) -> String {
        let mut parts = mod_names(self.mods);
        parts.push(key_name(self.vk));
        parts.join("+")
    }

    pub fn parse(s: &str) -> Option<Self> {
        let mut mods = 0;
        let mut key = None;
        for t in s.split('+').map(str::trim) {
            match t.to_ascii_lowercase().as_str() {
                "ctrl" => mods |= CTRL,
                "alt" => mods |= ALT,
                "shift" => mods |= SHIFT,
                "win" => mods |= WIN,
                _ => key = (1u16..=254).find(|&vk| !is_modifier(vk) && key_name(vk).eq_ignore_ascii_case(t)),
            }
        }
        key.map(|vk| Self { mods, vk })
    }

    fn pack(self) -> u32 {
        (self.mods << 16) | self.vk as u32
    }

    fn unpack(v: u32) -> Option<Self> {
        (v != 0).then_some(Self { mods: v >> 16, vk: (v & 0xFFFF) as u16 })
    }

    /// 단축키로 쓸 수 있는 조합인지. 안 되면 이유.
    /// 글자·숫자 같은 입력 키는 Ctrl·Alt·Win 중 하나와 함께여야 한다 (아니면 글을 쓸 때 가로챈다).
    pub fn check(&self) -> Result<(), &'static str> {
        let vk = self.vk;
        let alone_ok = vk == VK_SNAPSHOT.0 || vk == VK_PAUSE.0 || vk == VK_SCROLL.0 || (VK_F1.0..=VK_F24.0).contains(&vk);
        if !alone_ok && self.mods & (CTRL | ALT | WIN) == 0 {
            return Err("Ctrl · Alt · Win 중 하나와 함께 눌러 주세요");
        }
        Ok(())
    }
}

pub fn mod_names(mods: u32) -> Vec<String> {
    let mut v = Vec::new();
    // Windows 표기 순서 (Win+Shift+S, Ctrl+Alt+Del)
    for (bit, name) in [(WIN, "Win"), (CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift")] {
        if mods & bit != 0 {
            v.push(name.to_string());
        }
    }
    v
}

/// 보조 키(Shift·Ctrl·Alt·Win, 좌우 포함)인지
pub fn is_modifier(vk: u16) -> bool {
    matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C)
}

/// 보조 키 → CTRL/ALT/SHIFT/WIN 비트
pub fn modifier_bit(vk: u16) -> u32 {
    match vk {
        0x10 | 0xA0 | 0xA1 => SHIFT,
        0x11 | 0xA2 | 0xA3 => CTRL,
        0x12 | 0xA4 | 0xA5 => ALT,
        0x5B | 0x5C => WIN,
        _ => 0,
    }
}

/// 주 키 이름
pub fn key_name(vk: u16) -> String {
    let named = match vk {
        0x30..=0x39 | 0x41..=0x5A => return (vk as u8 as char).to_string(),
        0x70..=0x87 => return format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => return format!("Num{}", vk - 0x60),
        0x2C => "PrintScreen",
        0x13 => "Pause",
        0x91 => "ScrollLock",
        0x20 => "Space",
        0x0D => "Enter",
        0x09 => "Tab",
        0x08 => "Backspace",
        0x1B => "Esc",
        0x2D => "Insert",
        0x2E => "Delete",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x6A => "Num*",
        0x6B => "NumPlus", // '+'는 조합 구분자라 이름에 못 쓴다
        0x6D => "Num-",
        0x6E => "Num.",
        0x6F => "Num/",
        0x15 => "한/영",
        0x19 => "한자",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_string();
    }
    // 기호 키(; / ` [ 등)는 지금 자판 배열의 글자로
    let ch = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_CHAR) } & 0xFFFF;
    match char::from_u32(ch) {
        Some(c) if ch > 0x20 && c != '+' => c.to_string(),
        Some('+') => "Plus".into(),
        _ => format!("VK{vk:02X}"),
    }
}

/// 저장한 키가 없거나 못 쓸 때 차례로 시도
const DEFAULTS: [Hotkey; 2] = [Hotkey::new(0, VK_SNAPSHOT), Hotkey::new(CTRL | ALT, VK_A)];

/// 등록된 단축키 (Hotkey::pack, 없으면 0)
static ACTIVE: AtomicU32 = AtomicU32::new(0);

pub fn active() -> Option<Hotkey> {
    Hotkey::unpack(ACTIVE.load(Ordering::Relaxed))
}

fn set_active(hk: Option<Hotkey>) {
    ACTIVE.store(hk.map_or(0, Hotkey::pack), Ordering::Relaxed);
}

pub fn label() -> String {
    active().map_or("단축키 없음".into(), |h| h.label())
}

/// 길게 누르기 판정에 쓸 주 키
pub fn vk() -> Option<i32> {
    active().map(|h| h.vk as i32)
}

fn register(host: HWND, id: i32, hk: Hotkey) -> windows::core::Result<()> {
    unsafe { RegisterHotKey(Some(host), id, HOT_KEY_MODIFIERS(hk.mods | MOD_NOREPEAT.0), hk.vk as u32) }
}

/// 시작할 때 등록한 결과
pub enum Startup {
    /// 원하던 키 (저장한 키, 없으면 PrintScreen)
    Ok,
    /// 원하던 키는 다른 앱이 쓰고 있어서 다른 키로 등록함
    Fallback { wanted: String },
    /// 하나도 등록하지 못함
    None,
}

pub fn register_at_startup(host: HWND) -> Startup {
    let mut order: Vec<Hotkey> = load().into_iter().collect();
    for d in DEFAULTS {
        if !order.contains(&d) {
            order.push(d);
        }
    }
    let wanted = order[0];
    for &hk in &order {
        match register(host, ID, hk) {
            Ok(()) => {
                set_active(Some(hk));
                metrics::log(&format!("hotkey {} 등록", hk.label()));
                return if hk == wanted { Startup::Ok } else { Startup::Fallback { wanted: wanted.label() } };
            }
            Err(e) => metrics::log(&format!("hotkey {} 등록 실패 (다른 앱이 사용 중): {e}", hk.label())),
        }
    }
    Startup::None
}

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    /// 이미 그 키
    Same,
    Changed,
    /// 다른 앱이 이미 등록해 둔 키라 바꾸지 않음 (지금 키 그대로)
    Taken,
}

/// 단축키를 바꾼다. 새 키를 먼저 잡아 본 뒤에 지금 키를 놓으므로, 실패하면 지금 키가 그대로 남는다.
pub fn change(host: HWND, hk: Hotkey) -> Change {
    if active() == Some(hk) {
        return Change::Same;
    }
    let name = hk.label();
    if let Err(e) = register(host, PROBE_ID, hk) {
        metrics::log(&format!("hotkey {name}로 바꾸기 실패 (이미 등록됨): {e}"));
        return Change::Taken;
    }
    unsafe {
        let _ = UnregisterHotKey(Some(host), PROBE_ID);
        let _ = UnregisterHotKey(Some(host), ID);
    }
    let prev = active();
    match register(host, ID, hk) {
        Ok(()) => {
            set_active(Some(hk));
            save(&name);
            metrics::log(&format!("hotkey {name}로 바꿈"));
            Change::Changed
        }
        Err(e) => {
            // 확인한 사이에 다른 앱이 가져간 경우: 원래 키로 되돌린다
            metrics::log(&format!("hotkey {name}로 바꾸기 실패: {e}"));
            let back = prev.is_some_and(|p| register(host, ID, p).is_ok());
            if !back {
                set_active(None);
            }
            Change::Taken
        }
    }
}

// ---------- 설정 파일 ----------

/// 저장해 둔 단축키 (예전 버전의 "PrintScreen", "Ctrl+Alt+A" 같은 이름도 그대로 읽힌다)
fn load() -> Option<Hotkey> {
    Hotkey::parse(&crate::settings::get("hotkey")?)
}

fn save(name: &str) {
    crate::settings::set("hotkey", name);
}

/// `--hotkey-test`: 이름 변환 · 등록 · 바꾸기 · 저장을 창 없이 점검한다 (결과는 로그). 끝나면 저장값을 되돌린다.
pub fn run_test() {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};
    use windows::core::w;
    let log = |m: String| metrics::log(&format!("hotkey-test: {m}"));
    let saved = crate::settings::get("hotkey");
    for s in ["PrintScreen", "Ctrl+Alt+A", "ctrl+shift+f12", "Win+Shift+S", "Ctrl+Alt+Shift+Win+Num5", "Ctrl+;", "Ctrl+=", "Ctrl+NumPlus", "Ctrl+Nope"] {
        log(format!("parse {s:?} → {:?}", Hotkey::parse(s).map(|h| (h.label(), h.check()))));
    }
    for hk in [Hotkey::new(0, VK_A), Hotkey::new(SHIFT, VK_A), Hotkey::new(0, VK_F9), Hotkey::new(CTRL, VK_A)] {
        log(format!("check {} → {:?}", hk.label(), hk.check()));
    }
    let host = unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None)
    };
    let Ok(host) = host else { return log("창 만들기 실패".into()) };
    let start = match register_at_startup(host) {
        Startup::Ok => "Ok".to_string(),
        Startup::Fallback { wanted } => format!("Fallback (원한 키 {wanted})"),
        Startup::None => "None".to_string(),
    };
    log(format!("startup: {start}, 지금 {} / 저장 {:?}", label(), load().map(|h| h.label())));
    for s in ["Ctrl+PrintScreen", "Ctrl+Shift+F11", "Ctrl+Shift+F11", "Win+Shift+S", "Ctrl+Alt+A"] {
        let hk = Hotkey::parse(s).unwrap();
        log(format!("change → {s}: {:?}, 지금 {} / 저장 {:?}", change(host, hk), label(), load().map(|h| h.label())));
    }
    unsafe {
        let _ = UnregisterHotKey(Some(host), ID);
        let _ = DestroyWindow(host);
    }
    match saved {
        Some(v) => crate::settings::set("hotkey", &v),
        None => crate::settings::remove("hotkey"),
    }
    log(format!("저장값 되돌림: {:?}", crate::settings::get("hotkey")));
}

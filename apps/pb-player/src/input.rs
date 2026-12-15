//! 키보드·마우스 입력을 mpv로 넘긴다.
//!
//! `--wid`로 끼운 mpv 창은 mpv가 일부러 비활성(EnableWindow FALSE)으로 만든다. 그래서 입력은
//! 전부 우리 창으로 오고, 끼운 쪽이 넘겨줘야 한다. Win32 메시지를 mpv 창에 다시 보내는 대신
//! mpv의 입력 명령(keydown/keyup/keypress, mouse)으로 넘긴다 — mpv의 내부 Win32 처리(실제로
//! 눌린 키인지 확인 등)에 기대지 않아서 확실하다.
//!
//! 키 이름 규칙(mpv input.conf와 같다)
//! - 특수 키: 표의 이름 + 수정키 접두사 (Ctrl+ / Alt+ / Shift+)
//! - 글자 키: 자판 배열에 따른 글자 그대로. Shift는 글자에 이미 반영되므로(l → L) 붙이지 않는다

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

use crate::mpv::Mpv;

/// 마우스 버튼을 키보드 키와 같은 목록에 담기 위한 가짜 키 코드
const BUTTON_BASE: u32 = 0x1_0000;

pub struct Input {
    /// 눌려 있는 키: (가상 키 코드 또는 버튼, mpv에 보낸 이름). 뗄 때 같은 이름으로 보내야 한다
    held: Vec<(u32, String)>,
    wheel: i32,
    hwheel: i32,
    /// 마우스가 창 안에 있어 WM_MOUSELEAVE를 기다리는 중
    pub hovering: bool,
}

fn is_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

fn modifiers(with_shift: bool) -> String {
    let mut s = String::new();
    if is_down(VK_CONTROL) {
        s += "Ctrl+";
    }
    if is_down(VK_MENU) {
        s += "Alt+";
    }
    if with_shift && is_down(VK_SHIFT) {
        s += "Shift+";
    }
    s
}

fn special_name(vk: VIRTUAL_KEY, extended: bool) -> Option<String> {
    let name = match vk {
        VK_BACK => "BS",
        VK_TAB => "TAB",
        VK_RETURN if extended => "KP_ENTER",
        VK_RETURN => "ENTER",
        VK_ESCAPE => "ESC",
        VK_SPACE => "SPACE",
        VK_PRIOR => "PGUP",
        VK_NEXT => "PGDWN",
        VK_END => "END",
        VK_HOME => "HOME",
        VK_LEFT => "LEFT",
        VK_UP => "UP",
        VK_RIGHT => "RIGHT",
        VK_DOWN => "DOWN",
        VK_INSERT => "INS",
        VK_DELETE => "DEL",
        VK_PAUSE => "PAUSE",
        VK_PRINT | VK_SNAPSHOT => "PRINT",
        VK_NUMPAD0 => "KP0",
        VK_NUMPAD1 => "KP1",
        VK_NUMPAD2 => "KP2",
        VK_NUMPAD3 => "KP3",
        VK_NUMPAD4 => "KP4",
        VK_NUMPAD5 => "KP5",
        VK_NUMPAD6 => "KP6",
        VK_NUMPAD7 => "KP7",
        VK_NUMPAD8 => "KP8",
        VK_NUMPAD9 => "KP9",
        VK_DECIMAL => "KP_DEC",
        VK_ADD => "KP_ADD",
        VK_SUBTRACT => "KP_SUBTRACT",
        VK_MULTIPLY => "KP_MULTIPLY",
        VK_DIVIDE => "KP_DIVIDE",
        VK_VOLUME_MUTE => "MUTE",
        VK_VOLUME_UP => "VOLUME_UP",
        VK_VOLUME_DOWN => "VOLUME_DOWN",
        VK_MEDIA_PLAY_PAUSE => "PLAYPAUSE",
        VK_MEDIA_STOP => "STOP",
        VK_MEDIA_NEXT_TRACK => "NEXT",
        VK_MEDIA_PREV_TRACK => "PREV",
        _ if (VK_F1.0..=VK_F24.0).contains(&vk.0) => return Some(format!("F{}", vk.0 - VK_F1.0 + 1)),
        _ => return None,
    };
    Some(name.to_string())
}

/// 글자 키 → 지금 자판 배열에서 그 키가 내는 글자. Ctrl·Alt는 빼고(Ctrl+c가 제어 문자가 되지 않게)
/// Shift는 반영한다.
fn char_name(vk: VIRTUAL_KEY, scan: u32) -> Option<String> {
    unsafe {
        let mut state = [0u8; 256];
        GetKeyboardState(&mut state).ok()?;
        for k in [VK_CONTROL, VK_LCONTROL, VK_RCONTROL, VK_MENU, VK_LMENU, VK_RMENU] {
            state[k.0 as usize] = 0;
        }
        let mut buf = [0u16; 8];
        // 플래그 4: 데드 키 상태를 건드리지 않는다 (Windows 10 1607+)
        let n = ToUnicodeEx(vk.0 as u32, scan, &state, &mut buf, 4, Some(GetKeyboardLayout(0)));
        if n != 1 {
            return None;
        }
        let c = char::from_u32(buf[0] as u32)?;
        (!c.is_control() && c != ' ').then(|| c.to_string())
    }
}

impl Input {
    pub const fn new() -> Input {
        Input { held: Vec::new(), wheel: 0, hwheel: 0, hovering: false }
    }

    /// WM_KEYDOWN / WM_SYSKEYDOWN. 넘겼으면 true
    pub fn key_down(&mut self, m: &Mpv, vk: u32, lparam: isize) -> bool {
        // 길게 누를 때의 반복은 mpv가 직접 만든다
        if lparam & (1 << 30) != 0 {
            return true;
        }
        let vk_ = VIRTUAL_KEY(vk as u16);
        if matches!(vk_, VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN | VK_CAPITAL | VK_NUMLOCK | VK_SCROLL) {
            return false;
        }
        let extended = lparam & (1 << 24) != 0;
        let scan = ((lparam >> 16) & 0xFF) as u32 | if extended { 0xE000 } else { 0 };
        let name = if let Some(s) = special_name(vk_, extended) {
            modifiers(true) + &s
        } else if let Some(c) = char_name(vk_, scan) {
            modifiers(false) + &c
        } else {
            return false;
        };
        self.press(m, vk, name);
        true
    }

    /// WM_KEYUP / WM_SYSKEYUP
    pub fn key_up(&mut self, m: &Mpv, vk: u32) {
        self.lift(m, vk);
    }

    fn press(&mut self, m: &Mpv, id: u32, name: String) {
        self.lift(m, id);
        m.command_async(&["keydown", &name]);
        self.held.push((id, name));
    }

    fn lift(&mut self, m: &Mpv, id: u32) {
        if let Some(i) = self.held.iter().position(|(k, _)| *k == id) {
            let (_, name) = self.held.remove(i);
            m.command_async(&["keyup", &name]);
        }
    }

    /// 창이 포커스를 잃으면 눌린 키를 모두 뗀다 (안 그러면 mpv 쪽에서 계속 눌린 것으로 남는다)
    pub fn release_all(&mut self, m: &Mpv) {
        if !self.held.is_empty() {
            self.held.clear();
            m.command_async(&["keyup"]);
        }
    }

    pub fn mouse_move(&mut self, m: &Mpv, hwnd: HWND, x: i32, y: i32) {
        if !self.hovering {
            self.hovering = true;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        m.command_async(&["mouse", &x.to_string(), &y.to_string()]);
    }

    pub fn mouse_leave(&mut self, m: &Mpv) {
        self.hovering = false;
        // 창 밖으로 나가면 OSC가 숨도록
        m.command_async(&["keypress", "MOUSE_LEAVE"]);
    }

    /// 버튼 이름: MBTN_LEFT / MBTN_RIGHT / MBTN_MID / MBTN_BACK / MBTN_FORWARD.
    /// 더블클릭(MBTN_LEFT_DBL)은 mpv가 누름 간격을 보고 직접 만든다.
    pub fn button(&mut self, m: &Mpv, hwnd: HWND, button: &str, down: bool, x: i32, y: i32) {
        let id = BUTTON_BASE
            + match button {
                "MBTN_LEFT" => 0,
                "MBTN_RIGHT" => 1,
                "MBTN_MID" => 2,
                "MBTN_BACK" => 3,
                _ => 4,
            };
        m.command_async(&["mouse", &x.to_string(), &y.to_string()]);
        unsafe {
            if down {
                // 탐색 바를 끌다가 창 밖으로 나가도 계속 받도록
                SetCapture(hwnd);
            } else if !self.held.iter().any(|(k, _)| *k >= BUTTON_BASE && *k != id) {
                let _ = ReleaseCapture();
            }
        }
        if down {
            self.press(m, id, modifiers(true) + button);
        } else {
            self.lift(m, id);
        }
    }

    /// WM_MOUSEWHEEL(세로) / WM_MOUSEHWHEEL(가로). 한 칸(120)마다 한 번씩 보낸다.
    pub fn wheel(&mut self, m: &Mpv, delta: i32, horizontal: bool) {
        let (acc, pos, neg) = if horizontal {
            (&mut self.hwheel, "WHEEL_RIGHT", "WHEEL_LEFT")
        } else {
            (&mut self.wheel, "WHEEL_UP", "WHEEL_DOWN")
        };
        *acc += delta;
        while acc.abs() >= 120 {
            let name = if *acc > 0 { pos } else { neg };
            *acc -= 120 * acc.signum();
            m.command_async(&["keypress", &(modifiers(true) + name)]);
        }
    }
}

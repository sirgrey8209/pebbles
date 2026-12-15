//! 설정 저장: %LOCALAPPDATA%\pebbles\player\settings.txt
//! `이름=값` 한 줄씩. 모르는 줄·깨진 값은 무시하고 기본값을 쓴다.

use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Files,
    Frames,
}

#[derive(Clone, Copy)]
pub struct Settings {
    pub volume: f64,
    /// 창의 보통 상태(최대화 아닐 때) 위치·크기, 물리 픽셀. 처음 실행이면 None
    pub rect: Option<(i32, i32, i32, i32)>,
    pub maximized: bool,
    /// 왼쪽 패널: 열림 여부, 폭(egui 포인트), 고른 탭
    pub panel_open: bool,
    pub panel_width: f32,
    pub tab: Tab,
}

/// 머리의 탭 두 개 + 접기 버튼이 들어가는 폭
pub const PANEL_MIN: f32 = 250.0;
pub const PANEL_MAX: f32 = 600.0;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            volume: 100.0,
            rect: None,
            maximized: false,
            panel_open: true,
            panel_width: 270.0,
            tab: Tab::Files,
        }
    }
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("pebbles")
        .join("player")
}

fn file() -> PathBuf {
    data_dir().join("settings.txt")
}

pub fn load() -> Settings {
    let mut s = Settings::default();
    let Ok(text) = std::fs::read_to_string(file()) else { return s };
    let (mut x, mut y, mut w, mut h) = (None, None, None, None);
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "volume" => {
                if let Ok(n) = v.parse::<f64>() {
                    // mpv의 볼륨 상한(volume-max) 기본값이 130
                    if (0.0..=130.0).contains(&n) {
                        s.volume = n;
                    }
                }
            }
            "x" => x = v.parse().ok(),
            "y" => y = v.parse().ok(),
            "width" => w = v.parse().ok(),
            "height" => h = v.parse().ok(),
            "maximized" => s.maximized = v == "1",
            "panel" => s.panel_open = v == "1",
            "panel_width" => {
                if let Ok(n) = v.parse::<f32>() {
                    s.panel_width = n.clamp(PANEL_MIN, PANEL_MAX);
                }
            }
            "tab" => s.tab = if v == "frames" { Tab::Frames } else { Tab::Files },
            _ => {}
        }
    }
    if let (Some(x), Some(y), Some(w), Some(h)) = (x, y, w, h) {
        if w >= 200 && h >= 150 {
            s.rect = Some((x, y, w, h));
        }
    }
    s
}

pub fn save(s: &Settings) {
    let mut text = format!(
        "volume={}\nmaximized={}\npanel={}\npanel_width={}\ntab={}\n",
        s.volume,
        s.maximized as u8,
        s.panel_open as u8,
        s.panel_width.round(),
        if s.tab == Tab::Frames { "frames" } else { "files" },
    );
    if let Some((x, y, w, h)) = s.rect {
        text += &format!("x={x}\ny={y}\nwidth={w}\nheight={h}\n");
    }
    let _ = std::fs::create_dir_all(data_dir());
    let _ = std::fs::write(file(), text);
}

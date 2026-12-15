//! egui 화면: 왼쪽 패널(파일 목록 / 프레임 목록).
//! 모양은 pb-capture 편집기의 프레임 목록을 따른다 (어두운 테마, 20px 줄, 고정폭 숫자, 파란 강조).
//!
//! 영상은 늘 창 전체에 깔리고, 패널은 mpv 하단바(OSC)가 보일 때만 그 위에 겹쳐 나타난다.
//! 하단바가 보이는지는 OSC가 내놓는 `user-data/osc/margins`로 안다. 패널에 마우스가 있는
//! 동안에는 하단바가 숨지 않게 계속 띄워 둔다 (둘이 같이 보이고 같이 숨도록).

use std::sync::OnceLock;

use egui::{Align2, Color32, FontId, Panel, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::icons::{self, ACCENT, Icon};
use crate::mpv;
use crate::settings::{PANEL_MAX, PANEL_MIN, Settings, Tab};
use crate::shell;

const ROW_H: f32 = 20.0;
const RAIL_W: f32 = 38.0;

// observe_property 구분 번호
const P_FULLSCREEN: u64 = 1;
const P_TITLE: u64 = 2;
const P_FPS: u64 = 3;
const P_DURATION: u64 = 4;
const P_FRAME_COUNT: u64 = 5;
const P_TIME: u64 = 6;
const P_PL_POS: u64 = 7;
const P_PL_COUNT: u64 = 8;
const P_PATH: u64 = 9;
const P_OSC: u64 = 10;

/// 패널에 마우스가 있는 동안 하단바도 계속 보이게 이 간격으로 다시 띄운다
/// (OSC는 마우스가 멈추면 0.5초 뒤 숨는다)
const OSC_KEEP: std::time::Duration = std::time::Duration::from_millis(250);

/// mpv 기본 단축키 위에 덮어쓰는 단축키 (input.conf 형식: 키, 명령)
const BINDINGS: &[(&str, &str)] = &[
    ("SPACE", "cycle pause"),
    ("MBTN_LEFT", "cycle pause"),
    ("MBTN_LEFT_DBL", "cycle fullscreen"),
    ("LEFT", "seek -5"),
    ("RIGHT", "seek 5"),
    ("Shift+LEFT", "seek -1 exact"),
    ("Shift+RIGHT", "seek 1 exact"),
    ("Ctrl+LEFT", "seek -30"),
    ("Ctrl+RIGHT", "seek 30"),
    ("UP", "add volume 5"),
    ("DOWN", "add volume -5"),
    ("WHEEL_UP", "add volume 5"),
    ("WHEEL_DOWN", "add volume -5"),
    ("m", "cycle mute"),
    (",", "frame-back-step"),
    (".", "frame-step"),
    ("[", "add speed -0.1"),
    ("]", "add speed 0.1"),
    ("BS", "set speed 1.0"),
    ("l", "ab-loop"),
    ("PGUP", "playlist-prev"),
    ("PGDWN", "playlist-next"),
    ("ENTER", "cycle fullscreen"),
    ("KP_ENTER", "cycle fullscreen"),
    ("ESC", "set fullscreen no"),
];

/// mpv 스레드에서 오는 깨우기 → egui 다시 그리기 (그때 쌓인 이벤트를 읽는다)
static CTX: OnceLock<egui::Context> = OnceLock::new();

unsafe extern "C" fn wakeup(_: *mut std::ffi::c_void) {
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

/// mpv 옵션·단축키·지켜볼 속성을 정하고 시작한다. `wid`는 영상 칸.
pub fn setup_mpv(m: &mpv::Mpv, wid: isize, saved: &Settings) -> Result<(), String> {
    m.set_option("wid", &wid.to_string())?;
    let volume = saved.volume.to_string();
    let options: &[(&str, &str)] = &[
        // 파일이 없어도 창을 유지하고(안내 화면), 마지막 파일 끝에서 멈춘다(닫지 않음)
        ("idle", "yes"),
        ("force-window", "yes"),
        ("keep-open", "yes"),
        // libmpv는 기본으로 꺼 두는 것들: 재생 컨트롤, 기본 단축키
        ("osc", "yes"),
        ("input-default-bindings", "yes"),
        // 창 끌기는 우리 창이 아니라 mpv 자식 창을 끌려고 해서 끈다
        ("window-dragging", "no"),
        ("hwdec", "auto-safe"),
        // 한 파일만 열어도 같은 폴더의 영상들을 재생 목록으로 채운다 (PgUp/PgDn, 파일 목록)
        ("autocreate-playlist", "filter"),
        ("directory-filter-types", "video"),
        ("volume", &volume),
        // 하단바가 보이고 숨을 때마다 user-data/osc/margins를 갱신하게 한다 → 패널도 같이 보이고 숨는다
        ("script-opts", "osc-dynamic_margins=yes"),
    ];
    for (k, v) in options {
        // 하나가 안 먹어도 재생은 되므로 멈추지 않는다
        if let Err(e) = m.set_option(k, v) {
            eprintln!("{e}");
        }
    }
    // 문제 확인용: PB_PLAYER_DEBUG=1이면 mpv 로그를 데이터 폴더에 남긴다
    if std::env::var_os("PB_PLAYER_DEBUG").is_some() {
        let dir = crate::settings::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = m.set_option("log-file", &dir.join("mpv.log").to_string_lossy());
        let _ = m.set_option("msg-level", "all=v,input=trace");
    }
    m.initialize()?;
    for (key, cmd) in BINDINGS {
        if let Err(e) = m.command(&["keybind", key, cmd]) {
            eprintln!("{e}");
        }
    }
    m.observe(P_FULLSCREEN, "fullscreen", mpv::FORMAT_FLAG);
    m.observe(P_TITLE, "media-title", mpv::FORMAT_STRING);
    m.observe(P_FPS, "container-fps", mpv::FORMAT_DOUBLE);
    m.observe(P_DURATION, "duration", mpv::FORMAT_DOUBLE);
    m.observe(P_FRAME_COUNT, "estimated-frame-count", mpv::FORMAT_INT64);
    m.observe(P_TIME, "time-pos", mpv::FORMAT_DOUBLE);
    m.observe(P_PL_POS, "playlist-pos", mpv::FORMAT_INT64);
    m.observe(P_PL_COUNT, "playlist-count", mpv::FORMAT_INT64);
    m.observe(P_PATH, "path", mpv::FORMAT_STRING);
    m.observe(P_OSC, "user-data/osc/margins", mpv::FORMAT_STRING);
    m.set_wakeup(wakeup, std::ptr::null_mut());
    Ok(())
}

pub fn setup_style(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
    // 윈도우 테마(밝게/어둡게)와 상관없이 늘 어둡게 — 영상 옆이라 밝은 패널은 눈부시다
    ctx.set_theme(egui::Theme::Dark);
    // 한글: 맑은 고딕을 기본 글꼴 뒤에 붙인다 (pb-capture와 같음)
    let dir = std::path::Path::new(&std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
    if let Ok(bytes) = std::fs::read(dir.join("malgun.ttf")) {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("malgun".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
        for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.entry(fam).or_default().push("malgun".into());
        }
        ctx.set_fonts(fonts);
    }
}

/// 목록 하나의 스크롤 상태 (현재 줄 따라가기용)
#[derive(Default)]
struct ListScroll {
    /// 다음 화면에서 현재 줄이 보이게 스크롤
    follow: bool,
    offset: f32,
    view_h: f32,
}

pub struct PlayerApp {
    panel_open: bool,
    panel_width: f32,
    tab: Tab,
    fullscreen: bool,

    // mpv에서 받은 값 (없으면 None: 파일 없음·알 수 없음)
    fps: Option<f64>,
    duration: Option<f64>,
    frame_count: Option<i64>,
    time: Option<f64>,
    playlist_pos: Option<i64>,
    playlist_count: i64,
    /// 재생 목록 경로들. 개수·현재 파일이 바뀌면 다시 읽는다
    playlist: Vec<String>,
    playlist_dirty: bool,

    files_scroll: ListScroll,
    frames_scroll: ListScroll,
    /// 마지막으로 본 현재 프레임 (바뀌면 따라가기)
    last_frame: Option<i64>,

    /// 하단바(OSC)가 차지하는 높이 비율. 0이면 숨은 상태
    osc_bottom: f32,
    /// 마지막으로 본 하단바 높이 비율 — 패널을 하단바 위까지만 그린다
    bar_ratio: f32,
    /// 패널(또는 닫힌 띠)에 마우스가 있다 — 하단바가 숨어도 패널은 둔다
    panel_hover: bool,
    last_osc_keep: std::time::Instant,
}

enum Value {
    Flag(Option<bool>),
    F64(Option<f64>),
    I64(Option<i64>),
    Str(Option<String>),
}

impl PlayerApp {
    pub fn new(saved: &Settings) -> Self {
        PlayerApp {
            panel_open: saved.panel_open,
            panel_width: saved.panel_width,
            tab: saved.tab,
            fullscreen: false,
            fps: None,
            duration: None,
            frame_count: None,
            time: None,
            playlist_pos: None,
            playlist_count: 0,
            playlist: Vec::new(),
            playlist_dirty: true,
            files_scroll: ListScroll { follow: true, ..Default::default() },
            frames_scroll: ListScroll { follow: true, ..Default::default() },
            last_frame: None,
            osc_bottom: 0.0,
            bar_ratio: 0.0,
            panel_hover: false,
            last_osc_keep: std::time::Instant::now(),
        }
    }

    /// 쌓인 mpv 이벤트를 읽어 값을 갱신한다
    fn poll(&mut self, ctx: &egui::Context) {
        let mut changes: Vec<(u64, Value)> = Vec::new();
        let mut shutdown = false;
        shell::with_mpv(|m| {
            while let Some(e) = m.next_event() {
                match e.event_id {
                    mpv::EVENT_SHUTDOWN => shutdown = true,
                    mpv::EVENT_PROPERTY_CHANGE if !e.data.is_null() => {
                        let p = unsafe { &*(e.data as *const mpv::EventProperty) };
                        let v = unsafe {
                            match e.reply_userdata {
                                P_FULLSCREEN => Value::Flag(mpv::prop_flag(p)),
                                P_TITLE | P_PATH | P_OSC => Value::Str(mpv::prop_string(p)),
                                P_FRAME_COUNT | P_PL_POS | P_PL_COUNT => Value::I64(mpv::prop_i64(p)),
                                _ => Value::F64(mpv::prop_f64(p)),
                            }
                        };
                        changes.push((e.reply_userdata, v));
                    }
                    _ => {}
                }
            }
        });
        for (id, v) in changes {
            match (id, v) {
                (P_FULLSCREEN, Value::Flag(on)) => {
                    let on = on.unwrap_or(false);
                    if on != self.fullscreen {
                        self.fullscreen = on;
                        shell::note_fullscreen(on);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
                    }
                }
                (P_TITLE, Value::Str(t)) => {
                    let title = match t.filter(|t| !t.is_empty()) {
                        Some(t) => format!("{t} - {}", crate::APP_NAME),
                        None => crate::APP_NAME.to_string(),
                    };
                    ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
                }
                (P_PATH, Value::Str(_)) => {
                    // 새 파일: 목록 위치를 다시 맞춘다
                    self.playlist_dirty = true;
                    self.files_scroll.follow = true;
                    self.frames_scroll.follow = true;
                }
                (P_OSC, Value::Str(s)) => {
                    self.osc_bottom = s.as_deref().and_then(margin_bottom).unwrap_or(0.0);
                    if self.osc_bottom > 0.0 {
                        self.bar_ratio = self.osc_bottom;
                    }
                }
                (P_FPS, Value::F64(v)) => self.fps = v.filter(|f| *f > 0.0),
                (P_DURATION, Value::F64(v)) => self.duration = v,
                (P_TIME, Value::F64(v)) => self.time = v,
                (P_FRAME_COUNT, Value::I64(v)) => self.frame_count = v.filter(|n| *n > 0),
                (P_PL_POS, Value::I64(v)) => {
                    self.playlist_pos = v.filter(|p| *p >= 0);
                    self.files_scroll.follow = true;
                }
                (P_PL_COUNT, Value::I64(v)) => {
                    self.playlist_count = v.unwrap_or(0);
                    self.playlist_dirty = true;
                }
                _ => {}
            }
        }
        if shutdown {
            shell::request_close();
        }
        if self.playlist_dirty {
            self.playlist_dirty = false;
            let n = self.playlist_count;
            self.playlist = shell::with_mpv(|m| (0..n).map(|i| m.get_string(&format!("playlist/{i}/filename")).unwrap_or_default()).collect())
                .unwrap_or_default();
        }
    }

    /// 전체 프레임 수 (모르면 길이×fps)
    fn frames_total(&self) -> Option<i64> {
        let fps = self.fps?;
        self.frame_count.or_else(|| self.duration.map(|d| (d * fps).round() as i64)).filter(|n| *n > 0)
    }

    fn current_frame(&self) -> Option<i64> {
        let (fps, t) = (self.fps?, self.time?);
        let n = self.frames_total()?;
        Some(((t * fps + 0.5).floor() as i64).clamp(0, n - 1))
    }

    fn panel_ui(&mut self, ui: &mut egui::Ui) {
        // 머리: 탭 두 개 + 접기
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icons::button(ui, Icon::Folder, Some("파일 목록"), self.tab == Tab::Files).clicked() {
                self.tab = Tab::Files;
                self.files_scroll.follow = true;
            }
            if icons::button(ui, Icon::Film, Some("프레임 목록"), self.tab == Tab::Frames).clicked() {
                self.tab = Tab::Frames;
                self.frames_scroll.follow = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::button(ui, Icon::Collapse, None, false).on_hover_text("패널 닫기").clicked() {
                    self.panel_open = false;
                }
            });
        });
        ui.add_space(2.0);
        ui.separator();
        match self.tab {
            Tab::Files => self.files_ui(ui),
            Tab::Frames => self.frames_ui(ui),
        }
    }

    /// 닫힌 패널 자리: 탭 아이콘만 세로로. 누르면 그 탭으로 패널을 연다
    fn rail_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.vertical_centered(|ui| {
            for (icon, tab, tip) in [(Icon::Folder, Tab::Files, "파일 목록"), (Icon::Film, Tab::Frames, "프레임 목록")] {
                if icons::button(ui, icon, None, false).on_hover_text(tip).clicked() {
                    self.panel_open = true;
                    self.tab = tab;
                    self.files_scroll.follow = true;
                    self.frames_scroll.follow = true;
                }
            }
        });
    }

    fn files_ui(&mut self, ui: &mut egui::Ui) {
        if self.playlist.is_empty() {
            empty_note(ui, "영상 파일을 끌어다 놓으면\n같은 폴더의 영상이 여기에 보여요");
            return;
        }
        header(ui, "번호", "파일");
        let cur = self.playlist_pos;
        let num_w = num_width(self.playlist.len() as i64);
        let mut clicked = None;
        let text_color = ui.visuals().text_color();
        list(ui, &mut self.files_scroll, self.playlist.len(), cur.map(|c| c as usize), |ui, i, rect, resp| {
            let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
            row_bg(&p, rect, &resp, cur == Some(i as i64));
            p.text(pos2(rect.left() + num_w, rect.center().y), Align2::RIGHT_CENTER, format!("{}", i + 1), FontId::monospace(12.0), text_color);
            let path = &self.playlist[i];
            let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
            p.text(pos2(rect.left() + num_w + 16.0, rect.center().y), Align2::LEFT_CENTER, name, FontId::proportional(13.0), text_color);
            if resp.on_hover_text(path).clicked() {
                clicked = Some(i);
            }
        });
        if let Some(i) = clicked {
            if cur != Some(i as i64) {
                shell::with_mpv(|m| m.command_async(&["playlist-play-index", &i.to_string()]));
            }
        }
    }

    fn frames_ui(&mut self, ui: &mut egui::Ui) {
        let (Some(fps), Some(n)) = (self.fps, self.frames_total()) else {
            let msg = if self.playlist.is_empty() { "영상을 열면 프레임이 여기에 보여요" } else { "이 파일은 프레임 정보가 없어요" };
            empty_note(ui, msg);
            return;
        };
        header(ui, "번호", "시각");
        let cur = self.current_frame();
        if cur != self.last_frame {
            self.last_frame = cur;
            self.frames_scroll.follow = true;
        }
        let num_w = num_width(n);
        let long = self.duration.unwrap_or(0.0) >= 3600.0;
        let second = |i: i64| ((i as f64 / fps) + 1e-6).floor() as i64;
        let mut clicked = None;
        let text_color = ui.visuals().text_color();
        let weak = ui.visuals().weak_text_color();
        list(ui, &mut self.frames_scroll, n as usize, cur.map(|c| c as usize), |ui, i, rect, resp| {
            let i = i as i64;
            let p = ui.painter();
            row_bg(p, rect, &resp, cur == Some(i));
            p.text(pos2(rect.left() + num_w, rect.center().y), Align2::RIGHT_CENTER, format!("{}", i + 1), FontId::monospace(12.0), text_color);
            // 시각은 초가 바뀌는 프레임에만
            let s = second(i);
            if i == 0 || s != second(i - 1) {
                p.text(pos2(rect.left() + num_w + 16.0, rect.center().y), Align2::LEFT_CENTER, fmt_time(s, long), FontId::monospace(12.0), weak);
            }
            if resp.clicked() {
                clicked = Some(i);
            }
        });
        if let Some(i) = clicked {
            // 프레임을 고르면 멈추고 그 프레임으로 (mpv의 정확 탐색은 이 시각 이후 첫 프레임을 보여 준다)
            let t = i as f64 / fps;
            self.time = Some(t);
            self.last_frame = Some(i);
            shell::with_mpv(|m| {
                m.command_async(&["set", "pause", "yes"]);
                m.command_async(&["seek", &format!("{t:.6}"), "absolute+exact"]);
            });
        }
    }
}

/// OSC가 알려 주는 여백 `{"l":0,"r":0,"t":0,"b":0.0875}`에서 아래(b) 값
fn margin_bottom(json: &str) -> Option<f32> {
    let rest = &json[json.find("\"b\"")? + 3..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))).unwrap_or(rest.len());
    rest[..end].parse::<f32>().ok().filter(|b| b.is_finite() && *b >= 0.0 && *b < 0.9)
}

/// 0:05 / 1:02:03
fn fmt_time(s: i64, long: bool) -> String {
    if long { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// 번호 칸 오른쪽 끝 위치 (자릿수에 맞춰)
fn num_width(n: i64) -> f32 {
    let digits = n.max(1).to_string().len().max(2);
    8.0 + digits as f32 * 7.3
}

fn header(ui: &mut egui::Ui, a: &str, b: &str) {
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(a).strong());
        ui.add_space(10.0);
        ui.label(egui::RichText::new(b).strong());
    });
    ui.separator();
}

fn empty_note(ui: &mut egui::Ui, text: &str) {
    ui.add_space(16.0);
    ui.vertical_centered(|ui| ui.label(egui::RichText::new(text).weak()));
}

/// 줄 바탕: 현재 줄은 파란 채움 + 테두리, 마우스 올리면 살짝 밝게 (pb-capture와 같은 색)
fn row_bg(p: &egui::Painter, rect: egui::Rect, resp: &egui::Response, current: bool) {
    if current {
        p.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(10, 132, 255, 70));
        p.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
    } else if resp.hovered() {
        p.rect_filled(rect, 0.0, Color32::from_white_alpha(10));
    }
}

/// 보이는 줄만 그리는 목록. `cur`가 화면 밖이면 (follow일 때) 보이게 스크롤한다
fn list(
    ui: &mut egui::Ui,
    scroll: &mut ListScroll,
    n: usize,
    cur: Option<usize>,
    mut row: impl FnMut(&mut egui::Ui, usize, egui::Rect, egui::Response),
) {
    let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
    if scroll.follow && scroll.view_h > 0.0 {
        if let Some(c) = cur {
            let top = c as f32 * ROW_H;
            if top < scroll.offset {
                area = area.vertical_scroll_offset(top);
            } else if top + ROW_H * 2.0 > scroll.offset + scroll.view_h {
                area = area.vertical_scroll_offset(top + ROW_H * 2.0 - scroll.view_h);
            }
        }
    }
    let out = ui
        .scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            area.show_rows(ui, ROW_H, n, |ui, range| {
                for i in range {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
                    row(ui, i, rect, resp);
                }
            })
        })
        .inner;
    scroll.offset = out.state.clamped_offset().y;
    // 목록 크기를 알기 전(첫 화면)에는 따라가기를 다음 화면으로 미룬다
    if scroll.view_h > 0.0 {
        scroll.follow = false;
    }
    scroll.view_h = out.inner_rect.height();
}

impl eframe::App for PlayerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);

        // 끌어다 놓은 파일
        let dropped: Vec<String> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path()).filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_string_lossy().into_owned()).collect()
        });
        if !dropped.is_empty() {
            shell::open_files(&dropped);
        }

        // 영상 칸은 늘 창 전체. 패널은 그 위에 겹쳐 보인다 — 영상 칸에 패널 모양의 구멍을 내서
        // 그 자리에 egui가 그린 패널이 드러나게 한다 (패널이 오가도 영상 크기는 그대로)
        let full = ui.max_rect();
        let ppp = ctx.pixels_per_point();
        let px = |v: f32| (v * ppp).round() as i32;
        shell::place_video(px(full.left()), px(full.top()), px(full.right()) - px(full.left()), px(full.bottom()) - px(full.top()));

        // 하단바가 보일 때만, 또는 마우스가 패널 위에 있는 동안
        let mut hole = None;
        if self.osc_bottom > 0.0 || self.panel_hover {
            // 하단바를 가리지 않게 그 위까지만
            let area = egui::Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - full.height() * self.bar_ratio));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
            let rect = if self.panel_open {
                let resp = Panel::left("panel")
                    .resizable(true)
                    .default_size(self.panel_width)
                    .size_range(PANEL_MIN..=PANEL_MAX)
                    .show(&mut ui, |ui| self.panel_ui(ui));
                if self.panel_open {
                    self.panel_width = resp.response.rect.width().clamp(PANEL_MIN, PANEL_MAX);
                }
                // 오른쪽 가장자리의 폭 조절 손잡이도 잡히도록 조금 넓게
                resp.response.rect.with_max_x(resp.response.rect.right() + 4.0)
            } else {
                Panel::left("rail").resizable(false).exact_size(RAIL_W).show(&mut ui, |ui| self.rail_ui(ui)).response.rect
            };
            hole = Some(rect);
        }
        shell::set_panel(self.panel_open, self.panel_width, self.tab);
        shell::set_video_hole(hole.map(|r| {
            let (x0, y0) = (px(r.left() - full.left()), px(r.top() - full.top()));
            (x0, y0, px(r.right() - full.left()) - x0, px(r.bottom() - full.top()) - y0)
        }));

        // 패널 위의 마우스: 폭을 끄는 중이면 밖으로 나가도 유지
        let pointer = ctx.pointer_hover_pos();
        let dragging = self.panel_hover && ctx.input(|i| i.pointer.primary_down());
        self.panel_hover = hole.is_some_and(|r| pointer.is_some_and(|p| r.contains(p))) || dragging;
        if self.panel_hover {
            // 그동안 하단바도 계속 보이게
            if self.last_osc_keep.elapsed() >= OSC_KEEP {
                self.last_osc_keep = std::time::Instant::now();
                shell::with_mpv(|m| m.command_async(&["script-message", "osc-show"]));
            }
            ctx.request_repaint_after(OSC_KEEP);
        }
    }
}

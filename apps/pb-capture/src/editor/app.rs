//! 편집기 UI (egui)
//!
//! - 위 3줄: ① 파일 정보 ② 편집 도구 (도구 · 색 · 굵기 · 글자 크기 · 실행 취소/다시 실행)
//!          ③ 복사·저장 (녹화: MP4/GIF 저장 · 소리 넣기 · 속도 · 크기)
//! - 가운데: 캔버스 (휠 확대/축소, 가운데 버튼 드래그 이동, 0 = 화면 맞춤, 1 = 100%)
//! - 녹화일 때 (꿀캠 구조): 왼쪽 프레임 목록, 캔버스 아래 재생바
//! - 녹화에서 프레임을 여러 개 고른 채 그리면 고른 프레임 전부에 붙는다
//! 단축키: V 선택 · A 화살표 · L 선 · E 원 · R 박스 · T 텍스트 · S 자막,
//!        Ctrl+Z/Y 실행 취소/다시 실행, Ctrl+C 복사, Ctrl+S 저장, Delete 삭제, Esc 닫기
//! 녹화(기획 §5.3): ←/→·↑/↓ 한 프레임, Shift+←/→ 10프레임, Shift+↑/↓ 선택 넓히기, Home/End, Space 재생,
//!        프레임 목록: 클릭·Ctrl+클릭·Shift+클릭으로 여러 개 선택, 드래그로 순서 이동, Alt+↑/↓ 한 칸 이동,
//!        Delete 선택한 프레임 삭제, Ctrl+A 전체 선택,
//!        [ / ] 현재 프레임 앞/뒤를 모두 삭제 (표시 객체를 골랐으면 그 표시 구간의 시작/끝),
//!        Ctrl+C 현재 프레임 복사
//! 이미지: 닫을 때 복사하지 않은 변경이 있으면 자동으로 클립보드에 복사한다.
//! 녹화: 저장하지 않은 편집이 있으면 닫기 전에 묻는다.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use egui::{
    CentralPanel, Color32, ColorImage, CursorIcon, Event, FontId, Frame, Key, Panel, PointerButton,
    Pos2, Rect, Sense, Slider, Stroke, StrokeKind, TextEdit, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(not(windows))]
use crate::util::HWND;

use super::doc::{Annot, Doc, Frames, Shape, Tool};
use super::export::{self, Kind};
use super::history::{self, Entry as HistEntry};
use super::icons::{self, Icon};
use super::{Opened, ipc};
use super::raster::{self, Sprite};
use super::video::{FrameServer, Index, Msg};
use crate::metrics;

pub(super) const PALETTE: [Color32; 8] = [
    Color32::from_rgb(0xFF, 0x3B, 0x30), // 빨강
    Color32::from_rgb(0xFF, 0x95, 0x00), // 주황
    Color32::from_rgb(0xFF, 0xD6, 0x0A), // 노랑
    Color32::from_rgb(0x34, 0xC7, 0x59), // 초록
    Color32::from_rgb(0x0A, 0x84, 0xFF), // 파랑
    Color32::from_rgb(0xBF, 0x5A, 0xF2), // 보라
    Color32::WHITE,
    Color32::BLACK,
];

struct SpriteEntry {
    /// 이 스프라이트를 그릴 때의 객체 상태 (위치 비교 기준)
    look: Annot,
    sprite: Sprite,
    tex: TextureHandle,
}

enum Drag {
    None,
    Create,
    Move { id: u64, last: Pos2, moved: bool },
}

struct TextEditing {
    pos: Pos2,
    text: String,
    /// 기존 텍스트를 고치는 중이면 그 id
    id: Option<u64>,
    color: Color32,
    size: f32,
    /// 자막 (배경 + 아래 가운데 배치)
    bg: bool,
    focus_requested: bool,
}

const SPEEDS: [f32; 7] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0];
const SCALES: [f32; 5] = [1.0, 0.75, 0.5, 0.33, 0.25];

pub enum Source {
    Image { w: u32, h: u32, px: Arc<Vec<u32>> },
    Video { path: PathBuf, w: u32, h: u32, server: FrameServer },
    /// 아직 연 게 없음 (캡처·파일 열기·히스토리를 기다림)
    Empty,
}

struct Play {
    t0: Instant,
    /// 재생 시작 위치 (출력 순서로 이은 원본 시간, 100ns)
    from: i64,
    /// (목록 위치, 누적 시작 시각)
    list: Vec<(usize, i64)>,
    total: i64,
}

/// 프레임 목록 드래그 (순서 이동)
struct ListDrag {
    start: Pos2,
    active: bool,
    /// 이 위치 앞에 끼워 넣는다 (0..=len)
    drop: usize,
}

struct Video {
    path: PathBuf,
    server: FrameServer,
    index: Option<Arc<Index>>,
    /// 마지막으로 요청한 원본 프레임
    requested: Option<usize>,
    play: Option<Play>,
    /// 고른 프레임 (목록 위치)
    sel: BTreeSet<usize>,
    anchor: usize,
    drag: Option<ListDrag>,
    /// 현재 프레임이 목록에 보이게 스크롤
    follow: bool,
    list_offset: f32,
    list_view_h: f32,
    job: Option<export::Job>,
    close_prompt: bool,
    close_after_export: bool,
    allow_close: bool,
    first_frame_logged: bool,
}

const ROW_H: f32 = 20.0;

enum Act {
    TogglePlay,
    /// 현재 위치 이동 (선택도 그 프레임 하나로)
    Step(i64),
    Seek(usize),
    /// 목록 클릭
    Click { pos: usize, ctrl: bool, shift: bool },
    /// 선택 넓히기 (Shift+↑/↓)
    Extend(i64),
    SelectAll,
    MarkStart,
    MarkEnd,
    DeleteFrames,
    /// 선택한 프레임을 이 위치 앞으로 옮김
    MoveSel(usize),
    /// 선택한 프레임을 한 칸 위/아래로
    Nudge(i64),
    SetSpeed(f32),
    SetScale(f32),
    Export(Kind),
    CancelExport,
    SelectAnnot(u64),
    ShowOut,
}

/// 편집이 확정된 뒤 이만큼 멈추면 클립보드에 자동 복사 (되돌리기 연타 등을 한 번으로 묶음)
const AUTO_COPY_MS: u64 = 250;

pub struct EditorApp {
    w: u32,
    h: u32,
    /// 지금 보이는 프레임 (이미지는 그 자체)
    base: Arc<Vec<u32>>,
    /// base가 몇 번 프레임인지 (녹화를 아직 못 읽었으면 None)
    base_frame: Option<usize>,
    base_tex: Option<TextureHandle>,
    base_dirty: bool,
    /// 현재 프레임 (출력 순서 목록의 위치. 원본 프레임 번호는 `cur_src()`)
    cur: usize,
    video: Option<Video>,
    egui_ctx: egui::Context,
    doc: Doc,
    sprites: HashMap<u64, SpriteEntry>,

    tool: Tool,
    color: Color32,
    width: f32,
    text_size: f32,

    zoom: f32,
    pan: Vec2,
    fit_pending: bool,
    /// 사용자가 확대/이동하기 전에는 캔버스 크기가 바뀌면 다시 화면 맞춤
    auto_fit: bool,
    canvas: Rect,

    drag: Drag,
    draft: Option<Annot>,
    draft_entry: Option<(Sprite, TextureHandle)>,
    selected: Option<u64>,
    editing: Option<TextEditing>,

    toast: Option<(String, Instant)>,
    dirty: bool,
    clip_owner: HWND,
    /// 이미지 자동 복사: 클립보드에 넣은(또는 넣을 필요 없는) 문서 버전
    clip_version: u64,
    /// 기록 제외로 자동 복사한 뒤의 클립보드 순번. 포커스를 잃거나 닫을 때 그대로면 기록에 남게 다시 넣는다.
    clip_transient: Option<u32>,
    /// 편집기가 마지막으로 본 클립보드 순번 (포커스가 있을 때·직접 넣었을 때 갱신).
    /// 마무리 복사 때 이것과 다르면 그 사이 다른 앱(새 캡처 포함)이 복사한 것이니 덮어쓰지 않는다.
    clip_seq: u32,
    /// 지난 화면에서 창이 포커스를 갖고 있었는지
    was_focused: bool,
    /// 마지막으로 저장한 파일 (폴더 열기)
    last_out: Option<PathBuf>,
    /// MP4로 저장할 때 소리를 넣을지
    with_audio: bool,

    /// 지금 문서의 히스토리 항목
    entry: Option<HistEntry>,
    /// 녹화: 저장해 둔 프레임 편집 (프레임 목록을 다 읽으면 적용)
    pending_edits: Option<super::doc::Edits>,
    /// 히스토리 파일에 저장한 문서 버전
    saved_version: u64,
    /// 마지막으로 본 문서 버전과 그 시각 (조금 기다렸다가 저장)
    seen_version: (u64, Instant),
    /// 녹화 미리보기를 만들었는지
    thumb_written: bool,
    /// 히스토리 목록 (목록을 열 때 새로 읽음)
    hist: Vec<HistEntry>,
    thumbs: HashMap<String, Option<TextureHandle>>,
    /// 점검용: 히스토리 목록을 열어 둔다
    hist_force_open: bool,
    /// 다른 문서로 바꾼 뒤에도 계속되는 저장(내보내기)
    bg_jobs: Vec<export::Job>,
    /// 문서를 연 뒤 창을 그림 크기에 맞출지 (화면 배치를 한 번 해 본 뒤에 맞춘다)
    snap_pending: bool,
    /// 위 3줄이 실제로 차지한 폭 (창을 이보다 좁게 만들지 않는다)
    toolbar_w: f32,
    /// 창을 맞춘 뒤 이 화면 번호에서 한 번 더 확인 (아래 재생바 등이 한 화면 늦게 자리 잡는 경우)
    snap_check_at: Option<u64>,
    /// 빈 편집기 (연 문서 없음)
    empty: bool,
    /// GIF를 MP4로 바꾸는 중 (상태줄에 보임)
    opening: Option<String>,

    t_start: Instant,
    t_spawn: Option<u128>,
    frame_no: u64,
    mem_logged: bool,
    /// 점검용: CM_EDITOR_SHOT=<png> 이면 편집 몇 가지를 적용하고 화면을 저장한 뒤 닫는다
    shot: Option<(PathBuf, u64)>,
    shot_done: Arc<std::sync::atomic::AtomicBool>,
}

impl EditorApp {
    pub fn new(ctx: &egui::Context, opened: Opened, clip_owner: HWND, t_start: Instant, t_spawn: Option<u128>) -> Self {
        ipc::set_ctx(ctx);
        let mut app = EditorApp {
            w: 1,
            h: 1,
            base: Arc::new(Vec::new()),
            base_frame: None,
            base_tex: None,
            base_dirty: true,
            cur: 0,
            video: None,
            egui_ctx: ctx.clone(),
            doc: Doc::new(1),
            sprites: HashMap::new(),
            tool: Tool::Arrow,
            color: PALETTE[0],
            width: 4.0,
            text_size: 28.0,
            zoom: 1.0,
            pan: Vec2::ZERO,
            fit_pending: true,
            auto_fit: true,
            canvas: Rect::NOTHING,
            drag: Drag::None,
            draft: None,
            draft_entry: None,
            selected: None,
            editing: None,
            toast: None,
            dirty: false,
            clip_owner,
            clip_version: 0,
            clip_transient: None,
            clip_seq: 0,
            was_focused: false,
            last_out: None,
            with_audio: true,
            entry: None,
            pending_edits: None,
            saved_version: 0,
            seen_version: (0, Instant::now()),
            thumb_written: false,
            hist: Vec::new(),
            thumbs: HashMap::new(),
            hist_force_open: false,
            bg_jobs: Vec::new(),
            snap_pending: true,
            toolbar_w: 0.0,
            snap_check_at: None,
            empty: false,
            opening: None,
            t_start,
            t_spawn,
            frame_no: 0,
            mem_logged: false,
            shot: std::env::var_os("CM_EDITOR_SHOT").map(|p| (PathBuf::from(p), 0)),
            shot_done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        app.load(opened);
        app
    }

    /// 문서를 바꾼다 (새 캡처·새 녹화·히스토리 항목). 도구·색·굵기 같은 설정은 그대로 둔다.
    fn load(&mut self, o: Opened) {
        self.empty = matches!(o.src, Source::Empty);
        let (w, h, base, base_frame, video, frames) = match o.src {
            Source::Empty => (1, 1, Arc::new(vec![0xFF1C_1C1C]), Some(0), None, 1),
            Source::Image { w, h, px } => (w, h, px, Some(0), None, 1),
            Source::Video { path, w, h, server } => {
                server.set_ctx(&self.egui_ctx);
                let v = Video {
                    path,
                    server,
                    index: None,
                    requested: Some(0),
                    play: None,
                    sel: BTreeSet::new(),
                    anchor: 0,
                    drag: None,
                    follow: false,
                    list_offset: 0.0,
                    list_view_h: 0.0,
                    job: None,
                    close_prompt: false,
                    close_after_export: false,
                    allow_close: false,
                    first_frame_logged: false,
                };
                (w, h, Arc::new(Vec::new()), None, Some(v), 0)
            }
        };
        let is_video = video.is_some();
        self.w = w;
        self.h = h;
        self.base = base;
        self.base_frame = base_frame;
        self.base_tex = None;
        self.base_dirty = true;
        self.cur = 0;
        self.video = video;
        self.doc = if o.annots.is_empty() {
            Doc::new(frames)
        } else {
            Doc::with_state(o.annots, super::doc::Edits::new(frames))
        };
        self.pending_edits = if is_video { o.edits } else { None };
        self.saved_version = self.doc.version;
        self.seen_version = (self.doc.version, Instant::now());
        self.sprites.clear();
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
        self.fit_pending = true;
        self.auto_fit = true;
        self.drag = Drag::None;
        self.draft = None;
        self.draft_entry = None;
        self.selected = None;
        self.editing = None;
        self.dirty = false;
        // 연 그대로는 복사하지 않는다 (캡처는 찍을 때 이미 복사됨). 앞 문서의 자동 복사는 leave_current에서 마무리됨.
        self.clip_version = self.doc.version;
        self.clip_transient = None;
        self.clip_seq = crate::clipboard::sequence();
        self.thumb_written = o.entry.as_ref().is_some_and(|e| e.thumb_path().exists());
        self.entry = o.entry;
        self.snap_pending = !self.empty;
    }

    /// 다른 문서로 바꾸기 전에: 편집 상태를 저장하고, 저장(내보내기) 중이면 뒤에서 계속하게 둔다
    fn leave_current(&mut self) {
        self.commit_text();
        self.persist();
        self.finalize_clipboard();
        if let Some(j) = self.video.as_mut().and_then(|v| v.job.take()) {
            self.bg_jobs.push(j);
        }
    }

    /// 열린 문서를 바꾼다 (창 크기는 다음 화면에서 그림에 맞춘다)
    fn switch_to(&mut self, ctx: &egui::Context, o: Opened) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(super::title(&o.src)));
        self.leave_current();
        self.load(o);
    }

    /// 창을 그림에 딱 맞춘다: 캔버스 = 그림 × k (k ≤ 1, 작업 영역의 92% 안에 들어가게).
    /// 위 3줄·프레임 목록·재생바 같은 나머지 자리는 지금 화면에서 실제로 잰 값을 쓴다.
    /// 창 가운데는 그대로 두고 작업 영역 밖으로 나가지 않게 옮긴다.
    #[cfg(windows)]
    fn snap_window(&mut self, frame: &eframe::Frame, ppp: f32) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        let Ok(RawWindowHandle::Win32(h)) = frame.window_handle().map(|h| h.as_raw()) else { return };
        let hwnd = HWND(h.hwnd.get() as *mut _);
        unsafe {
            let (mut rc, mut wr) = (RECT::default(), RECT::default());
            if GetClientRect(hwnd, &mut rc).is_err() || GetWindowRect(hwnd, &mut wr).is_err() {
                return;
            }
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
                return;
            }
            let work = mi.rcWork;
            let (cw, ch) = (rc.right as f32, rc.bottom as f32);
            // 캔버스 밖 자리 (물리 픽셀)
            let chrome = vec2((cw - self.canvas.width() * ppp).max(0.0), (ch - self.canvas.height() * ppp).max(0.0));
            // 창 테두리·제목 줄
            let nc = vec2((wr.right - wr.left) as f32 - cw, (wr.bottom - wr.top) as f32 - ch);
            let avail = vec2(
                (work.right - work.left) as f32 * 0.92 - nc.x - chrome.x,
                (work.bottom - work.top) as f32 * 0.92 - nc.y - chrome.y,
            );
            let (iw, ih) = (self.w as f32, self.h as f32);
            let k = (avail.x / iw).min(avail.y / ih).clamp(0.05, 1.0);
            let canvas = vec2((iw * k).round(), (ih * k).round());
            // 도구 줄보다 좁게, 너무 낮게는 만들지 않는다 (그때는 양옆/위아래에 배경이 남음)
            let client = vec2(
                (canvas.x + chrome.x).max((self.toolbar_w + 16.0) * ppp),
                (canvas.y + chrome.y).max(320.0 * ppp),
            );
            let outer = client + nc;
            let (cx, cy) = ((wr.left + wr.right) as f32 * 0.5, (wr.top + wr.bottom) as f32 * 0.5);
            let x = (cx - outer.x * 0.5).clamp(work.left as f32, (work.right as f32 - outer.x).max(work.left as f32));
            let y = (cy - outer.y * 0.5).clamp(work.top as f32, (work.bottom as f32 - outer.y).max(work.top as f32));
            let _ = SetWindowPos(
                hwnd,
                None,
                x.round() as i32,
                y.round() as i32,
                outer.x.round() as i32,
                outer.y.round() as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            metrics::log(&format!(
                "editor snap: image {}x{} × {k:.3} → client {:.0}x{:.0} (chrome {:.0}x{:.0})",
                self.w, self.h, client.x, client.y, chrome.x, chrome.y
            ));
        }
        self.fit_pending = true;
        self.auto_fit = true;
    }

    /// macOS: 같은 계산을 egui가 아는 창·화면 크기(논리 좌표)로 한다. 창 테두리·제목 줄은 어림값.
    #[cfg(not(windows))]
    fn snap_window(&mut self, _frame: &eframe::Frame, ppp: f32) {
        let ctx = self.egui_ctx.clone();
        let (inner, outer, monitor) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect, i.viewport().monitor_size));
        let (Some(inner), Some(monitor)) = (inner, monitor) else { return };
        // 제목 줄 (outer를 모르면 macOS 기본 28pt)
        let nc = outer.map_or(vec2(0.0, 28.0), |o| (o.size() - inner.size()).max(Vec2::ZERO));
        // 메뉴 막대·Dock 자리는 정확히 모르므로 92%보다 조금 더 남긴다
        let work = vec2(monitor.x, monitor.y - 25.0);
        let chrome = (inner.size() - self.canvas.size()).max(Vec2::ZERO);
        let avail = work * 0.9 - nc - chrome;
        // k: 원본 픽셀 대비 화면 픽셀 비율 (1 = 100%)
        let (iw, ih) = (self.w as f32 / ppp, self.h as f32 / ppp);
        let k = (avail.x / iw).min(avail.y / ih).clamp(0.05, 1.0);
        let canvas = vec2((iw * k).round(), (ih * k).round());
        let client = vec2((canvas.x + chrome.x).max(self.toolbar_w + 16.0), (canvas.y + chrome.y).max(320.0));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(client));
        // 가운데는 그대로, 화면 밖으로 나가지 않게
        if let Some(o) = outer {
            let size = client + nc;
            let c = o.center();
            let x = (c.x - size.x * 0.5).clamp(0.0, (work.x - size.x).max(0.0));
            let y = (c.y - size.y * 0.5).clamp(25.0, (25.0 + work.y - size.y).max(25.0));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos2(x, y)));
        }
        metrics::log(&format!(
            "editor snap: image {}x{} × {k:.3} → client {:.0}x{:.0} (chrome {:.0}x{:.0})",
            self.w, self.h, client.x, client.y, chrome.x, chrome.y
        ));
        self.fit_pending = true;
        self.auto_fit = true;
    }

    /// 다른 프로세스가 넘겨준 새 캡처·녹화
    fn handle_cmd(&mut self, ctx: &egui::Context, cmd: &str) {
        let f: Vec<&str> = cmd.split('\t').collect();
        let t = Instant::now();
        let opened = match f.as_slice() {
            ["image", raw, ..] => super::open_image_capture(std::path::Path::new(raw)),
            ["video", mp4, size, ..] => {
                let size = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                super::open_video_recording(std::path::Path::new(mp4), size)
            }
            // 파일 열기 (점검용으로 밖에서도)
            ["open", path] => {
                self.open_path(ctx, std::path::Path::new(path));
                return;
            }
            // 백그라운드 작업의 알림 (GIF 열기 실패 등)
            ["toast", msg] => {
                self.opening = None;
                self.toast(msg);
                return;
            }
            // MCP가 표시를 고친 항목: 지금 열려 있으면 히스토리 파일에서 다시 읽는다 (보던 위치는 그대로)
            ["reload", id] => {
                if self.entry.as_ref().is_some_and(|e| e.id == *id) {
                    let e = self.entry.clone().unwrap();
                    match super::open_entry(&e) {
                        Ok(o) => {
                            let (zoom, pan, auto_fit) = (self.zoom, self.pan, self.auto_fit);
                            self.editing = None;
                            self.load(o);
                            (self.zoom, self.pan, self.auto_fit) = (zoom, pan, auto_fit);
                            self.fit_pending = auto_fit;
                            self.snap_pending = false;
                            metrics::log(&format!("editor: {id} 다시 읽음 (MCP 편집)"));
                        }
                        Err(err) => self.toast(&err),
                    }
                }
                return;
            }
            // 히스토리 항목 열기 (GIF 변환이 끝났을 때, 점검용)
            ["hist", id] => {
                self.opening = None;
                if let Some(e) = history::list().into_iter().find(|e| e.id == *id) {
                    self.open_hist_entry(ctx, e);
                }
                return;
            }
            // 점검용: 화면을 찍고 닫기 (히스토리 목록을 연 채로 찍을 수도)
            ["shot", png, open_hist] => {
                self.shot = Some((PathBuf::from(png), 1));
                self.hist_force_open = *open_hist == "1";
                self.hist = history::list();
                self.thumbs.clear();
                return;
            }
            _ => {
                metrics::log(&format!("editor: 모르는 명령 {cmd:?}"));
                return;
            }
        };
        match opened {
            Ok(o) => {
                self.switch_to(ctx, o);
                metrics::log(&format!("editor: 새 문서 받음 {:.1}ms ({})", metrics::ms(t), f[0]));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            Err(e) => self.toast(&e),
        }
    }

    /// [열기] 버튼 · Ctrl+O
    fn open_dialog(&mut self, ctx: &egui::Context) {
        if let Some(p) = pick_file(ipc::main_hwnd()) {
            self.open_path(ctx, &p);
        }
    }

    /// PNG · MP4는 바로, GIF는 MP4로 바꾼 뒤에 열린다
    fn open_path(&mut self, ctx: &egui::Context, path: &std::path::Path) {
        self.commit_text();
        self.persist();
        match super::open_file(path) {
            Ok(Some(o)) => {
                self.switch_to(ctx, o);
                metrics::log(&format!("editor: 파일 열기 {}", path.display()));
            }
            Ok(None) => {
                let name = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                self.opening = Some(format!("{name} 여는 중… (GIF를 MP4로 바꾸고 있어요)"));
            }
            Err(e) => self.toast(&e),
        }
    }

    /// 히스토리에서 고른 항목 열기
    fn open_hist_entry(&mut self, ctx: &egui::Context, e: HistEntry) {
        if self.entry.as_ref().is_some_and(|c| c.id == e.id) {
            return;
        }
        // 지금 문서의 편집을 먼저 저장해야 목록에서 다시 골랐을 때 그대로 나온다
        self.commit_text();
        self.persist();
        match super::open_entry(&e) {
            Ok(o) => self.switch_to(ctx, o),
            Err(err) => self.toast(&err),
        }
    }

    /// 편집 상태를 히스토리 파일에 저장 (바뀐 게 있을 때만)
    fn persist(&mut self) {
        let Some(e) = &self.entry else { return };
        if self.doc.version == self.saved_version {
            return;
        }
        // 녹화는 프레임 목록을 다 읽기 전에는 프레임 편집이 없다
        if self.video.as_ref().is_some_and(|v| v.index.is_none()) {
            return;
        }
        let t = Instant::now();
        match history::save_state(e, &self.doc.annots, &self.doc.edits) {
            Ok(()) => self.saved_version = self.doc.version,
            Err(err) => metrics::log(&format!("history 저장 실패: {err}")),
        }
        // 스크린샷은 미리보기를 표시 포함으로 다시 만든다
        if self.video.is_none() && self.base_frame.is_some() {
            let (e2, w, h, px) = (e.clone(), self.w, self.h, self.composite());
            std::thread::spawn(move || {
                let _ = history::write_thumb(&e2, w, h, &px);
            });
        }
        metrics::log(&format!("history state saved in {:.1}ms", metrics::ms(t)));
    }

    // ---------- 좌표 ----------

    fn to_screen(&self, p: Pos2) -> Pos2 {
        self.canvas.min + self.pan + p.to_vec2() * self.zoom
    }

    fn to_image(&self, s: Pos2) -> Pos2 {
        ((s - self.canvas.min - self.pan) / self.zoom).to_pos2()
    }

    fn fit(&mut self, ppp: f32) {
        // 여백 없이 캔버스에 맞춘다 (창을 그림에 맞춰 두면 가장자리에 배경이 남지 않음)
        let margin = 0.0;
        let avail = (self.canvas.size() - vec2(margin, margin) * 2.0).max(vec2(1.0, 1.0));
        let z = (avail.x / self.w as f32).min(avail.y / self.h as f32).min(1.0 / ppp);
        self.zoom = z;
        self.pan = (self.canvas.size() - vec2(self.w as f32, self.h as f32) * z) * 0.5;
    }

    fn zoom_at(&mut self, factor: f32, anchor: Pos2, ppp: f32) {
        self.auto_fit = false;
        let img_p = self.to_image(anchor);
        self.zoom = (self.zoom * factor).clamp(0.05 / ppp, 16.0 / ppp);
        self.pan = anchor - self.canvas.min - img_p.to_vec2() * self.zoom;
    }

    // ---------- 스프라이트 ----------

    fn upload(ctx: &egui::Context, name: String, s: &Sprite) -> TextureHandle {
        let img = ColorImage::from_rgba_premultiplied([s.w as usize, s.h as usize], &s.rgba);
        ctx.load_texture(name, img, TextureOptions::LINEAR)
    }

    /// 객체의 스프라이트를 최신으로 맞춘다. 모양이 같으면 재사용.
    fn ensure_sprite(&mut self, ctx: &egui::Context, a: &Annot) {
        if let Some(e) = self.sprites.get(&a.id) {
            if e.look.same_look(a) {
                return;
            }
        }
        match raster::render(a) {
            Some(sprite) => {
                let tex = Self::upload(ctx, format!("annot-{}", a.id), &sprite);
                self.sprites.insert(
                    a.id,
                    SpriteEntry {
                        look: a.clone(),
                        sprite,
                        tex,
                    },
                );
            }
            None => {
                self.sprites.remove(&a.id);
            }
        }
    }

    /// 객체의 현재 위치 기준 스프라이트 영역 (이미지 좌표)
    fn sprite_rect(&self, a: &Annot) -> Option<Rect> {
        let e = self.sprites.get(&a.id)?;
        Some(e.sprite.rect().translate(a.anchor() - e.look.anchor()))
    }

    fn text_rect(&self, a: &Annot) -> Option<Rect> {
        match &a.shape {
            Shape::Text { pos, text, size, bg } => raster::measure_text(text, *size).map(|(w, h)| {
                let r = Rect::from_min_size(*pos, vec2(w, h));
                if *bg { r.expand(raster::text_bg_pad(*size)) } else { r }
            }),
            _ => None,
        }
    }

    fn hit_test(&self, p: Pos2) -> Option<u64> {
        let tol = 6.0 / self.zoom.max(0.01) * 0.5;
        self.doc
            .annots
            .iter()
            .rev()
            .filter(|a| a.visible_at(self.cur_src()))
            .find(|a| a.hit(p, tol, self.text_rect(a)))
            .map(|a| a.id)
    }

    // ---------- 결과물 ----------

    fn composite(&self) -> Vec<u32> {
        let f = self.base_frame.unwrap_or_else(|| self.cur_src());
        let parts: Vec<(&Sprite, Vec2)> = self
            .doc
            .annots
            .iter()
            .filter(|a| a.visible_at(f))
            .filter_map(|a| {
                let e = self.sprites.get(&a.id)?;
                Some((&e.sprite, a.anchor() - e.look.anchor()))
            })
            .collect();
        raster::composite(&self.base, self.w, self.h, &parts)
    }

    /// 지금 모습을 클립보드에 넣는다. `history`가 false면 클립보드 기록에 남지 않는다.
    fn put_clipboard(&mut self, history: bool) -> Result<(), String> {
        let t = Instant::now();
        let px = self.composite();
        let seq = crate::clipboard::copy_bgra_ex(self.clip_owner, self.w as i32, self.h as i32, &px, history)?;
        self.clip_seq = seq;
        if self.video.is_none() {
            self.dirty = false;
            self.clip_version = self.doc.version;
            self.clip_transient = (!history).then_some(seq);
        }
        metrics::log(&format!(
            "editor copy{} {}x{} in {:.1}ms",
            if history { "" } else { " (auto)" },
            self.w,
            self.h,
            metrics::ms(t)
        ));
        Ok(())
    }

    /// [복사] 버튼 · Ctrl+C
    fn copy_to_clipboard(&mut self) {
        if self.base_frame.is_none() || self.base.is_empty() {
            self.toast("아직 프레임을 읽는 중이에요");
            return;
        }
        match self.put_clipboard(true) {
            Ok(()) => self.toast(match self.base_frame {
                Some(f) if self.video.is_some() => format!("{}번 프레임을 클립보드에 복사했어요", f + 1),
                _ => "클립보드에 복사했어요".to_string(),
            }
            .as_str()),
            Err(e) => self.toast(&format!("복사 실패: {e}")),
        }
    }

    /// 이미지 자동 복사가 가능한 상태인지 (녹화는 어느 프레임을 넣을지 애매해서 하지 않는다)
    fn auto_copy_ready(&self) -> bool {
        !self.empty && self.video.is_none() && self.base_frame.is_some() && !self.base.is_empty()
    }

    /// 편집이 확정된 뒤 잠깐 멈추면: 클립보드 기록에 남지 않게 복사한다
    fn auto_copy(&mut self) {
        if !self.auto_copy_ready() || self.doc.version == self.clip_version {
            return;
        }
        if let Err(e) = self.put_clipboard(false) {
            // 다음 편집 때 다시 시도
            self.clip_version = self.doc.version;
            metrics::log(&format!("editor auto copy 실패: {e}"));
        }
    }

    /// 포커스를 잃거나 닫거나 다른 문서로 넘어갈 때: 최종본만 클립보드 기록에 남긴다.
    /// - 아직 복사하지 않은 편집이 있으면 바로 넣는다.
    /// - 기록 제외로 넣어 둔 게 그대로 클립보드에 있으면 기록에 남게 다시 넣는다.
    /// 편집기가 마지막으로 본 뒤 다른 앱이 복사했으면 (순번이 다르면) 건드리지 않는다.
    /// (예: 편집 직후 캡처 단축키 → 숨은 동안 새 캡처가 복사됨 → 다시 나타날 때 옛 편집본으로 덮어쓰면 안 됨)
    fn finalize_clipboard(&mut self) {
        let unchanged = crate::clipboard::sequence() == self.clip_seq;
        let transient = self.clip_transient.take().is_some();
        if !self.auto_copy_ready() {
            return;
        }
        if !unchanged {
            // 이 편집본은 자동 복사하지 않는다 (다음 편집부터 다시)
            self.clip_version = self.doc.version;
            return;
        }
        let pending = self.dirty || self.doc.version != self.clip_version;
        if pending || transient {
            if let Err(e) = self.put_clipboard(true) {
                metrics::log(&format!("editor final copy 실패: {e}"));
            }
        }
        self.clip_transient = None;
    }

    fn save_png(&mut self) {
        if self.video.is_some() {
            self.apply(Act::Export(Kind::Mp4));
            return;
        }
        let px = self.composite();
        let mut rgba = Vec::with_capacity(px.len() * 4);
        for p in px {
            rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, 255]);
        }
        match super::save::save_png(self.w, self.h, &rgba) {
            Ok(path) => {
                self.toast(&format!("저장했어요: {}", path.display()));
                self.last_out = Some(path);
            }
            Err(e) => self.toast(&format!("저장 실패: {e}")),
        }
    }

    fn toast(&mut self, msg: &str) {
        self.toast = Some((msg.to_string(), Instant::now()));
    }

    // ---------- 편집 동작 ----------

    fn new_annot(&mut self, shape: Shape) -> Annot {
        Annot {
            id: 0,
            shape,
            color: self.color,
            width: self.width,
            frames: self.target_frames(),
        }
    }

    /// 새로 그리는 객체가 붙을 원본 프레임: 여러 프레임을 골랐으면 그 전부 (지금 보는 프레임 포함)
    fn target_frames(&self) -> Frames {
        let seq = &self.doc.edits.seq;
        match &self.video {
            Some(v) if v.sel.len() > 1 => {
                Frames::from_iter(v.sel.iter().chain([&self.cur]).filter_map(|p| seq.get(*p).copied()))
            }
            _ => Frames::one(self.cur_src()),
        }
    }

    /// 객체를 새로 붙였을 때: 여러 프레임에 붙었으면 알려 준다
    fn added(&mut self, a: Annot) {
        let n = a.frames.count();
        self.doc.annots.push(a);
        self.doc.commit();
        self.dirty = true;
        if n > 1 {
            self.toast(&format!("고른 {n}프레임에 함께 그렸어요"));
        }
    }

    fn undo(&mut self) {
        self.commit_text();
        if self.doc.undo() {
            self.dirty = true;
            self.selected = None;
            self.stop_play();
            self.clamp_after_history();
        }
    }

    fn redo(&mut self) {
        self.commit_text();
        if self.doc.redo() {
            self.dirty = true;
            self.selected = None;
            self.stop_play();
            self.clamp_after_history();
        }
    }

    fn apply_style_to_selected(&mut self, commit: bool) {
        let Some(id) = self.selected else { return };
        let (color, width, text_size) = (self.color, self.width, self.text_size);
        if let Some(a) = self.doc.get_mut(id) {
            a.color = color;
            a.width = width;
            if let Shape::Text { size, .. } = &mut a.shape {
                *size = text_size;
            }
        }
        if commit {
            self.doc.commit();
            self.dirty = true;
        }
    }

    fn delete_selected(&mut self) {
        if let Some(id) = self.selected.take() {
            if self.doc.remove(id).is_some() {
                self.doc.commit();
                self.dirty = true;
            }
        }
    }

    fn begin_text(&mut self, pos: Pos2, existing: Option<u64>, subtitle: bool) {
        self.commit_text();
        let (text, color, size, bg) = existing
            .and_then(|id| self.doc.annots.iter().find(|a| a.id == id))
            .and_then(|a| match &a.shape {
                Shape::Text { text, size, bg, .. } => Some((text.clone(), a.color, *size, *bg)),
                _ => None,
            })
            .unwrap_or((String::new(), self.color, self.text_size, subtitle));
        self.editing = Some(TextEditing {
            pos,
            text,
            id: existing,
            color,
            size,
            bg,
            focus_requested: false,
        });
    }

    /// 자막 위치: 아래 가운데
    fn subtitle_pos(&self, text: &str, size: f32) -> Pos2 {
        let (tw, th) = raster::measure_text(text, size).unwrap_or((0.0, size));
        let pad = raster::text_bg_pad(size);
        pos2(
            ((self.w as f32 - tw) * 0.5).max(pad),
            (self.h as f32 - th - pad - self.h as f32 * 0.05).max(pad),
        )
    }

    fn commit_text(&mut self) {
        let Some(ed) = self.editing.take() else { return };
        let empty = ed.text.trim().is_empty();
        match ed.id {
            Some(id) => {
                if empty {
                    self.doc.remove(id);
                } else if let Some(a) = self.doc.get_mut(id) {
                    if let Shape::Text { text, .. } = &mut a.shape {
                        *text = ed.text;
                    }
                }
                self.doc.commit();
                self.dirty = true;
            }
            None if !empty => {
                let pos = if ed.bg { self.subtitle_pos(&ed.text, ed.size) } else { ed.pos };
                let mut a = self.new_annot(Shape::Text {
                    pos,
                    text: ed.text,
                    size: ed.size,
                    bg: ed.bg,
                });
                a.color = ed.color;
                a.id = self.doc.alloc_id();
                self.added(a);
            }
            None => {}
        }
    }

    fn constrain(tool: Tool, a: Pos2, b: Pos2) -> Pos2 {
        let d = b - a;
        match tool {
            Tool::Line | Tool::Arrow => {
                // 45° 단위로 스냅
                let ang = d.y.atan2(d.x);
                let step = std::f32::consts::FRAC_PI_4;
                let snapped = (ang / step).round() * step;
                let len = d.length();
                a + vec2(snapped.cos(), snapped.sin()) * len
            }
            Tool::Rect | Tool::Ellipse => {
                let s = d.x.abs().max(d.y.abs());
                a + vec2(s * d.x.signum(), s * d.y.signum())
            }
            _ => b,
        }
    }

    fn shape_for(tool: Tool, a: Pos2, b: Pos2) -> Option<Shape> {
        Some(match tool {
            Tool::Arrow => Shape::Arrow { a, b },
            Tool::Line => Shape::Line { a, b },
            Tool::Ellipse => Shape::Ellipse { a, b },
            Tool::Rect => Shape::Rect { a, b },
            _ => return None,
        })
    }

    // ---------- UI ----------

    fn tool_icon(t: Tool) -> Icon {
        match t {
            Tool::Select => Icon::Select,
            Tool::Arrow => Icon::Arrow,
            Tool::Line => Icon::Line,
            Tool::Ellipse => Icon::Ellipse,
            Tool::Rect => Icon::Rect,
            Tool::Text => Icon::Text,
            Tool::Subtitle => Icon::Subtitle,
        }
    }

    /// 1줄: 파일 정보 + 오른쪽 히스토리 버튼
    fn info_row(&mut self, ui: &mut egui::Ui) {
        let mut open: Option<HistEntry> = None;
        let mut capture = false;
        let mut open_file = false;
        ui.horizontal(|ui| {
            ui.set_min_height(22.0);
            ui.add_space(4.0);
            // 오른쪽 끝: 히스토리 (먼저 자리를 잡아 둔다)
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                open = self.history_button(ui);
                if icons::button(ui, Icon::Capture, Some("캡처"), false, true)
                    .on_hover_text("편집기를 숨기고 새로 캡처해요 (Esc로 취소하면 다시 나타나요)")
                    .clicked()
                {
                    capture = true;
                }
                if icons::button(ui, Icon::Folder, Some("열기"), false, true)
                    .on_hover_text("PNG · MP4 · GIF 파일 열기 (Ctrl+O)")
                    .clicked()
                {
                    open_file = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| self.info_text(ui));
            });
        });
        if let Some(e) = open {
            let ctx = ui.ctx().clone();
            self.open_hist_entry(&ctx, e);
        }
        if open_file {
            let ctx = ui.ctx().clone();
            self.open_dialog(&ctx);
        }
        if capture {
            self.commit_text();
            self.persist();
            if !ipc::request_capture() {
                self.toast("pebbles-capture(트레이)가 실행 중이 아니에요");
            }
        }
    }

    /// 히스토리 버튼과 풀다운 목록. 고른 항목을 돌려준다.
    fn history_button(&mut self, ui: &mut egui::Ui) -> Option<HistEntry> {
        let resp = icons::button(ui, Icon::History, Some("히스토리"), false, true)
            .on_hover_text(format!("최근 캡처·녹화 {}개 (편집한 내용까지 남아요)", history::MAX));
        if resp.clicked() {
            // 열 때마다 새로 읽는다 (미리보기도 다시)
            self.hist = history::list();
            self.thumbs.clear();
        }
        let mut popup = egui::Popup::menu(&resp).width(330.0);
        if self.hist_force_open {
            popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
        }
        let mut picked = None;
        let cur_id = self.entry.as_ref().map(|e| e.id.clone());
        let hist = std::mem::take(&mut self.hist);
        let mut thumbs = std::mem::take(&mut self.thumbs);
        popup.show(|ui| {
            if hist.is_empty() {
                ui.label(egui::RichText::new("아직 히스토리가 없어요").weak());
                return;
            }
            ui.label(egui::RichText::new(format!("최근 {}개 (최대 {})", hist.len(), history::MAX)).weak());
            egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
                for e in &hist {
                    let current = cur_id.as_deref() == Some(e.id.as_str());
                    if Self::hist_row(ui, e, current, &mut thumbs).clicked() && !current {
                        picked = Some(e.clone());
                        ui.close();
                    }
                }
            });
        });
        self.hist = hist;
        self.thumbs = thumbs;
        picked
    }

    /// 히스토리 한 줄: 미리보기 · 종류 · 시각 · 크기
    fn hist_row(
        ui: &mut egui::Ui,
        e: &HistEntry,
        current: bool,
        thumbs: &mut HashMap<String, Option<TextureHandle>>,
    ) -> egui::Response {
        let row_h = history::THUMB_H as f32 * 0.6 + 10.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
        let p = ui.painter();
        if current {
            p.rect_filled(rect, 4.0, icons::ACCENT.gamma_multiply(0.35));
        } else if resp.hovered() {
            p.rect_filled(rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        // 미리보기 (처음 보일 때 파일에서 읽는다)
        let tex = thumbs
            .entry(e.id.clone())
            .or_insert_with(|| {
                history::read_png(&e.thumb_path()).ok().map(|(w, h, px)| {
                    let rgba: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect();
                    let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    ui.ctx().load_texture(format!("thumb-{}", e.id), img, TextureOptions::LINEAR)
                })
            })
            .clone();
        let box_sz = vec2(history::THUMB_W as f32 * 0.6, history::THUMB_H as f32 * 0.6);
        let tb = Rect::from_min_size(pos2(rect.left() + 5.0, rect.center().y - box_sz.y * 0.5), box_sz);
        p.rect_filled(tb, 2.0, Color32::from_gray(30));
        match &tex {
            Some(t) => {
                let s = t.resolution_vec2();
                let k = (box_sz.x / s.x).min(box_sz.y / s.y);
                let r = Rect::from_center_size(tb.center(), s * k);
                p.image(t.id(), r, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                p.text(tb.center(), egui::Align2::CENTER_CENTER, "…", FontId::proportional(14.0), Color32::from_gray(140));
            }
        }
        // 종류 · 시각 / 크기
        let x = tb.right() + 10.0;
        let text = ui.visuals().text_color();
        let weak = ui.visuals().weak_text_color();
        let ir = Rect::from_min_size(pos2(x, rect.top() + 8.0), vec2(16.0, 16.0));
        let video = e.kind == history::Kind::Video;
        icons::paint(p, ir, if video { Icon::Film } else { Icon::Image }, text);
        p.text(
            pos2(ir.right() + 6.0, ir.center().y),
            egui::Align2::LEFT_CENTER,
            format!("{} · {}", Self::hist_kind_label(e), e.time_label()),
            FontId::proportional(13.0),
            text,
        );
        let sub = if current { format!("{} × {} · 지금 편집 중", e.w, e.h) } else { format!("{} × {}", e.w, e.h) };
        p.text(pos2(x, ir.bottom() + 14.0), egui::Align2::LEFT_CENTER, sub, FontId::proportional(12.0), weak);
        resp
    }

    /// 히스토리 목록의 종류: 스크린샷 / 녹화 / 연 영상·GIF 이름
    fn hist_kind_label(e: &HistEntry) -> String {
        if e.kind == history::Kind::Image {
            return "스크린샷".into();
        }
        let name = super::display_name(&e.src);
        if name.starts_with("rec-") {
            return "녹화".into();
        }
        let mut chars = name.chars();
        let short: String = chars.by_ref().take(20).collect();
        if chars.next().is_some() { format!("{short}…") } else { short }
    }

    /// 1줄 왼쪽: 파일 정보
    fn info_text(&self, ui: &mut egui::Ui) {
        if self.empty {
            icons::glyph(ui, Icon::Image, 16.0);
            ui.label(egui::RichText::new("열린 파일 없음").weak());
            return;
        }
        match &self.video {
            None => {
                icons::glyph(ui, Icon::Image, 16.0);
                ui.label(egui::RichText::new("캡처 이미지").strong());
                ui.separator();
                ui.label(format!("{} × {}", self.w, self.h));
                ui.separator();
                ui.label(egui::RichText::new("닫으면 클립보드에 자동으로 복사돼요").weak());
            }
            Some(v) => {
                icons::glyph(ui, Icon::Film, 16.0);
                let name = super::display_name(&v.path);
                ui.label(egui::RichText::new(name).strong()).on_hover_text(v.path.display().to_string());
                ui.separator();
                ui.label(format!("{} × {}", self.w, self.h));
                ui.separator();
                match &v.index {
                    None => {
                        ui.label(egui::RichText::new("프레임 목록을 읽는 중…").weak());
                    }
                    Some(index) => {
                        let e = &self.doc.edits;
                        let total: i64 = e.seq.iter().map(|&i| index.dur(i)).sum();
                        ui.label(format!("프레임 {} / 원본 {}", e.seq.len(), index.frames.len()));
                        ui.separator();
                        ui.label(format!("{:.2}초", total as f64 / 1e7 / e.speed as f64));
                        ui.separator();
                        ui.label(if index.has_audio { "소리 있음" } else { "소리 없음" });
                    }
                }
            }
        }
    }

    /// 2줄: 편집 도구
    /// 내용 폭을 돌려준다
    fn edit_row(&mut self, ui: &mut egui::Ui) -> f32 {
        ui.horizontal(|ui| {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for t in Tool::ALL {
                    let tip = format!("{} ({:?})", t.label(), t.key());
                    if icons::button(ui, Self::tool_icon(t), None, self.tool == t, true).on_hover_text(tip).clicked() {
                        self.commit_text();
                        self.tool = t;
                    }
                }
            });
            ui.separator();

            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 1.0;
                for c in PALETTE {
                    let (rect, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                    ui.painter().rect_filled(rect.shrink(3.0), 3.0, c);
                    let ring = if self.color == c {
                        Color32::WHITE
                    } else if resp.hovered() {
                        Color32::from_gray(140)
                    } else {
                        Color32::from_gray(70)
                    };
                    let w = if self.color == c { 2.0 } else { 1.0 };
                    ui.painter().rect_stroke(rect.shrink(1.0), 4.0, Stroke::new(w, ring), StrokeKind::Inside);
                    if resp.clicked() {
                        self.color = c;
                        if let Some(ed) = &mut self.editing {
                            ed.color = c;
                        }
                        self.apply_style_to_selected(true);
                    }
                }
            });
            ui.separator();

            ui.spacing_mut().slider_width = 70.0;
            icons::glyph(ui, Icon::Width, 16.0).on_hover_text("선 굵기");
            let r = ui.add(Slider::new(&mut self.width, 1.0..=24.0).step_by(1.0)).on_hover_text("선 굵기");
            if r.changed() {
                self.apply_style_to_selected(false);
            }
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                self.apply_style_to_selected(true);
            }
            ui.add_space(6.0);
            icons::glyph(ui, Icon::TextSize, 16.0).on_hover_text("글자 크기");
            let r = ui.add(Slider::new(&mut self.text_size, 10.0..=120.0).step_by(1.0)).on_hover_text("글자 크기");
            if r.changed() {
                if let Some(ed) = &mut self.editing {
                    ed.size = self.text_size;
                }
                self.apply_style_to_selected(false);
            }
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                self.apply_style_to_selected(true);
            }
            ui.separator();

            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let can_undo = self.doc.can_undo() || self.editing.is_some();
                if icons::button(ui, Icon::Undo, None, false, can_undo).on_hover_text("실행 취소 (Ctrl+Z)").clicked() {
                    self.undo();
                }
                if icons::button(ui, Icon::Redo, None, false, self.doc.can_redo())
                    .on_hover_text("다시 실행 (Ctrl+Y)")
                    .clicked()
                {
                    self.redo();
                }
            });
        })
        .response
        .rect
        .width()
    }

    /// 3줄: 복사·저장
    fn output_row(&mut self, ui: &mut egui::Ui) -> f32 {
        let mut acts = Vec::new();
        let (mut copy, mut save_png, mut toggle_audio) = (false, false, false);
        let ready = self.base_frame.is_some();
        let row_w = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let Some(v) = &self.video else {
                // 이미지
                if icons::button(ui, Icon::Copy, Some("복사"), false, ready).on_hover_text("클립보드에 복사 (Ctrl+C)").clicked() {
                    copy = true;
                }
                if icons::button(ui, Icon::Save, Some("PNG로 저장"), false, ready).on_hover_text("Ctrl+S").clicked() {
                    save_png = true;
                }
                if self.last_out.is_some() && icons::button(ui, Icon::Folder, Some("폴더 열기"), false, true).clicked() {
                    acts.push(Act::ShowOut);
                }
                return;
            };

            // 녹화
            let index = v.index.clone();
            let has_index = index.is_some();
            let has_audio = index.as_ref().is_some_and(|i| i.has_audio);
            let job = v.job.as_ref().map(|j| (j.kind, j.progress.load(Ordering::Relaxed)));
            let edits = self.doc.edits.clone();
            let speed1 = (edits.speed - 1.0).abs() < 1e-3;

            if icons::button(ui, Icon::Copy, Some("프레임 복사"), false, ready)
                .on_hover_text("지금 보이는 프레임을 클립보드에 복사 (Ctrl+C)")
                .clicked()
            {
                copy = true;
            }
            ui.separator();
            match job {
                Some((kind, p)) => {
                    ui.add(
                        egui::ProgressBar::new(p as f32 / 1000.0)
                            .desired_width(160.0)
                            .text(format!("{} 저장 중 {:.0}%", kind.label(), p as f32 / 10.0)),
                    );
                    if icons::button(ui, Icon::Cancel, Some("취소"), false, true).clicked() {
                        acts.push(Act::CancelExport);
                    }
                }
                None => {
                    if icons::button(ui, Icon::Film, Some("MP4로 저장"), false, has_index)
                        .on_hover_text("Ctrl+S")
                        .clicked()
                    {
                        acts.push(Act::Export(Kind::Mp4));
                    }
                    if icons::button(ui, Icon::Gif, Some("GIF로 저장"), false, has_index)
                        .on_hover_text("GIF에는 소리가 들어가지 않아요")
                        .clicked()
                    {
                        acts.push(Act::Export(Kind::Gif));
                    }
                }
            }
            ui.separator();

            // 저장 옵션: 소리 · 속도 · 크기
            let audio_ok = has_audio && speed1;
            let on = audio_ok && self.with_audio;
            let tip = if !has_audio {
                "이 녹화에는 소리가 없어요"
            } else if !speed1 {
                "속도를 바꾸면 소리는 빠져요"
            } else if on {
                "MP4에 소리를 넣어요 (누르면 빼기)"
            } else {
                "MP4에 소리를 넣지 않아요 (누르면 넣기)"
            };
            let icon = if on { Icon::Sound } else { Icon::Mute };
            if icons::button(ui, icon, Some("소리"), on, audio_ok).on_hover_text(tip).clicked() {
                toggle_audio = true;
            }

            let mut speed = edits.speed;
            egui::ComboBox::from_id_salt("speed")
                .selected_text(format!("속도 ×{speed}"))
                .width(84.0)
                .show_ui(ui, |ui| {
                    for s in SPEEDS {
                        ui.selectable_value(&mut speed, s, format!("×{s}"));
                    }
                });
            if speed != edits.speed {
                acts.push(Act::SetSpeed(speed));
            }
            let mut scale = edits.scale;
            let (ow, oh) = export::out_size(self.w, self.h, scale);
            egui::ComboBox::from_id_salt("scale")
                .selected_text(format!("크기 {:.0}%  {ow}×{oh}", scale * 100.0))
                .width(150.0)
                .show_ui(ui, |ui| {
                    for s in SCALES {
                        let (w, h) = export::out_size(self.w, self.h, s);
                        ui.selectable_value(&mut scale, s, format!("{:.0}%  {w}×{h}", s * 100.0));
                    }
                });
            if scale != edits.scale {
                acts.push(Act::SetScale(scale));
            }

            if self.last_out.is_some() && job.is_none() {
                ui.separator();
                if icons::button(ui, Icon::Folder, Some("폴더 열기"), false, true)
                    .on_hover_text("마지막으로 저장한 파일 위치")
                    .clicked()
                {
                    acts.push(Act::ShowOut);
                }
            }
        })
        .response
        .rect
        .width();
        if copy {
            self.commit_text();
            self.copy_to_clipboard();
        }
        if save_png {
            self.commit_text();
            self.save_png();
        }
        if toggle_audio {
            self.with_audio = !self.with_audio;
            self.toast(if self.with_audio { "MP4에 소리를 넣어요" } else { "MP4에 소리를 넣지 않아요" });
        }
        for a in acts {
            self.apply(a);
        }
        row_w
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.editing.is_some() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let has_video = self.video.as_ref().is_some_and(|v| v.index.is_some());
        let (copy, undo, redo, save, del, esc, fit, actual, tool) = ctx.input(|i| {
            let cmd = i.modifiers.command;
            let tool = if !cmd && !i.modifiers.alt {
                Tool::ALL.into_iter().find(|t| i.key_pressed(t.key()))
            } else {
                None
            };
            (
                i.events.iter().any(|e| matches!(e, Event::Copy)),
                cmd && !i.modifiers.shift && i.key_pressed(Key::Z),
                cmd && (i.key_pressed(Key::Y) || (i.modifiers.shift && i.key_pressed(Key::Z))),
                cmd && i.key_pressed(Key::S),
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                i.key_pressed(Key::Escape),
                !cmd && i.key_pressed(Key::Num0),
                !cmd && i.key_pressed(Key::Num1),
                tool,
            )
        });
        if let Some(t) = tool {
            self.tool = t;
        }
        if copy {
            self.copy_to_clipboard();
        }
        if undo {
            self.undo();
        }
        if redo {
            self.redo();
        }
        if save {
            self.save_png();
        }
        if del {
            if self.selected.is_some() || !has_video {
                self.delete_selected();
            } else {
                self.apply(Act::DeleteFrames);
            }
        }
        if fit {
            self.fit_pending = true;
            self.auto_fit = true;
        }
        if actual {
            let ppp = ctx.pixels_per_point();
            let c = self.canvas.center();
            self.zoom_at(1.0 / ppp / self.zoom, c, ppp);
        }
        if has_video {
            // 키를 가져가서 (consume) 버튼 등 다른 위젯이 같은 키에 반응하지 않게 한다
            let k = ctx.input_mut(|i| {
                use egui::Modifiers as M;
                let mut step = 0i64;
                let mut extend = 0i64;
                let mut nudge = 0i64;
                for (key, d) in [(Key::ArrowLeft, -1i64), (Key::ArrowRight, 1)] {
                    if i.consume_key(M::NONE, key) {
                        step += d;
                    }
                    if i.consume_key(M::SHIFT, key) {
                        step += d * 10;
                    }
                }
                for (key, d) in [(Key::ArrowUp, -1i64), (Key::ArrowDown, 1)] {
                    if i.consume_key(M::NONE, key) {
                        step += d;
                    }
                    if i.consume_key(M::SHIFT, key) {
                        extend += d;
                    }
                    if i.consume_key(M::ALT, key) {
                        nudge += d;
                    }
                }
                (
                    step,
                    extend,
                    nudge,
                    i.consume_key(M::NONE, Key::Home),
                    i.consume_key(M::NONE, Key::End),
                    i.consume_key(M::NONE, Key::Space),
                    i.consume_key(M::NONE, Key::OpenBracket),
                    i.consume_key(M::NONE, Key::CloseBracket),
                    i.consume_key(M::COMMAND, Key::A),
                )
            });
            let (step, extend, nudge, home, end, space, lb, rb, all) = k;
            if step != 0 {
                self.apply(Act::Step(step));
            }
            if extend != 0 {
                self.apply(Act::Extend(extend));
            }
            if nudge != 0 {
                self.apply(Act::Nudge(nudge));
            }
            if home {
                self.apply(Act::Seek(0));
            }
            if end {
                self.apply(Act::Seek(usize::MAX));
            }
            if space {
                self.apply(Act::TogglePlay);
            }
            if lb {
                self.apply(Act::MarkStart);
            }
            if rb {
                self.apply(Act::MarkEnd);
            }
            if all {
                self.apply(Act::SelectAll);
            }
        }
        if esc {
            let multi = self.video.as_ref().is_some_and(|v| v.sel.len() > 1);
            if self.selected.is_some() {
                self.selected = None;
            } else if multi {
                self.apply(Act::Seek(self.cur));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    // ---------- 녹화 ----------

    /// 지금 위치의 원본 프레임 번호
    fn cur_src(&self) -> usize {
        self.doc.edits.seq.get(self.cur).copied().unwrap_or(0)
    }

    fn seq_len(&self) -> usize {
        self.doc.edits.seq.len().max(1)
    }

    fn stop_play(&mut self) {
        if let Some(v) = &mut self.video {
            v.play = None;
        }
    }

    /// 출력 순서대로 이은 재생 목록 (원본 시간)
    fn play_list(&self) -> Option<(Vec<(usize, i64)>, i64)> {
        let index = self.video.as_ref()?.index.as_ref()?;
        let mut t = 0i64;
        let list: Vec<(usize, i64)> = self
            .doc
            .edits
            .seq
            .iter()
            .enumerate()
            .map(|(pos, &i)| {
                let e = (pos, t);
                t += index.dur(i);
                e
            })
            .collect();
        if list.is_empty() { None } else { Some((list, t)) }
    }

    fn tick_play(&mut self, ctx: &egui::Context) {
        let speed = self.doc.edits.speed as f64;
        let Some(v) = &mut self.video else { return };
        let Some(p) = &v.play else { return };
        let pos = (p.from + (p.t0.elapsed().as_secs_f64() * 1e7 * speed) as i64).rem_euclid(p.total.max(1));
        let k = match p.list.binary_search_by_key(&pos, |e| e.1) {
            Ok(k) => k,
            Err(k) => k.saturating_sub(1),
        };
        let cur = p.list[k].0;
        if cur != self.cur {
            self.cur = cur;
            v.follow = true;
        }
        ctx.request_repaint();
    }

    /// 선택을 현재 위치 하나로
    fn select_cur(&mut self) {
        let cur = self.cur;
        if let Some(v) = &mut self.video {
            v.sel = BTreeSet::from([cur]);
            v.anchor = cur;
            v.follow = true;
        }
    }

    /// 프레임 목록 편집을 확정한다. `cur`/`sel`은 호출한 쪽이 새 목록 기준으로 맞춘다.
    fn commit_seq(&mut self) {
        let n = self.doc.edits.seq.len();
        self.cur = self.cur.min(n.saturating_sub(1));
        let cur = self.cur;
        if let Some(v) = &mut self.video {
            v.sel.retain(|p| *p < n);
            if v.sel.is_empty() {
                v.sel.insert(cur);
            }
            v.follow = true;
        }
        self.doc.commit();
        self.dirty = true;
        self.stop_play();
    }

    /// 실행 취소·다시 실행 뒤 위치·선택이 목록 범위를 넘지 않게
    fn clamp_after_history(&mut self) {
        let n = self.doc.edits.seq.len();
        self.cur = self.cur.min(n.saturating_sub(1));
        if self.video.is_some() {
            self.select_cur();
        }
    }

    fn apply(&mut self, act: Act) {
        let last = self.seq_len() - 1;
        match act {
            Act::TogglePlay => {
                let playing = self.video.as_ref().is_some_and(|v| v.play.is_some());
                if playing {
                    self.stop_play();
                } else if let Some((list, total)) = self.play_list() {
                    let from = list.get(self.cur).map(|e| e.1).unwrap_or(0);
                    if let Some(v) = &mut self.video {
                        v.play = Some(Play {
                            t0: Instant::now(),
                            from,
                            list,
                            total,
                        });
                    }
                }
            }
            Act::Step(d) => {
                self.stop_play();
                self.cur = (self.cur as i64 + d).clamp(0, last as i64) as usize;
                self.select_cur();
            }
            Act::Seek(i) => {
                self.stop_play();
                self.cur = i.min(last);
                self.select_cur();
            }
            Act::Click { pos, ctrl, shift } => {
                self.stop_play();
                let pos = pos.min(last);
                let Some(v) = &mut self.video else { return };
                if shift {
                    let (a, b) = (v.anchor.min(pos), v.anchor.max(pos));
                    if !ctrl {
                        v.sel.clear();
                    }
                    v.sel.extend(a..=b);
                } else if ctrl {
                    if !v.sel.remove(&pos) {
                        v.sel.insert(pos);
                    }
                    v.anchor = pos;
                } else {
                    v.sel = BTreeSet::from([pos]);
                    v.anchor = pos;
                }
                self.cur = pos;
            }
            Act::Extend(d) => {
                self.stop_play();
                self.cur = (self.cur as i64 + d).clamp(0, last as i64) as usize;
                let cur = self.cur;
                if let Some(v) = &mut self.video {
                    let (a, b) = (v.anchor.min(cur), v.anchor.max(cur));
                    v.sel = (a..=b).collect();
                    v.follow = true;
                }
            }
            Act::SelectAll => {
                if let Some(v) = &mut self.video {
                    v.sel = (0..=last).collect();
                }
            }
            Act::MarkStart | Act::MarkEnd => {
                let start = matches!(act, Act::MarkStart);
                if let Some(id) = self.selected {
                    // 고른 표시 객체의 표시 구간 (원본 프레임 번호)
                    let src = self.cur_src();
                    if let Some(a) = self.doc.get_mut(id) {
                        if start {
                            a.frames.set_start(src);
                        } else {
                            a.frames.set_end(src);
                        }
                        self.doc.commit();
                        self.dirty = true;
                        self.toast(if start { "표시 구간 시작을 여기로" } else { "표시 구간 끝을 여기로" });
                    }
                } else {
                    // 앞/뒤 자르기 = 현재 프레임 앞/뒤를 모두 삭제
                    let cur = self.cur;
                    let seq = &mut self.doc.edits.seq;
                    let cnt = if start {
                        seq.drain(..cur).count()
                    } else {
                        seq.drain((cur + 1).min(seq.len())..).count()
                    };
                    if cnt == 0 {
                        return;
                    }
                    if start {
                        self.cur = 0;
                    }
                    self.select_cur();
                    self.commit_seq();
                    self.toast(&format!(
                        "{} {cnt}프레임을 잘라냈어요 (Ctrl+Z로 되돌리기)",
                        if start { "앞" } else { "뒤" }
                    ));
                }
            }
            Act::DeleteFrames => {
                let sel: Vec<usize> = match &self.video {
                    Some(v) if !v.sel.is_empty() => v.sel.iter().copied().collect(),
                    _ => vec![self.cur],
                };
                let seq = &mut self.doc.edits.seq;
                if sel.len() >= seq.len() {
                    self.toast("프레임을 모두 지울 수는 없어요");
                    return;
                }
                let set: BTreeSet<usize> = sel.iter().copied().collect();
                let mut p = 0;
                seq.retain(|_| {
                    let keep = !set.contains(&p);
                    p += 1;
                    keep
                });
                self.cur = sel[0].min(seq.len() - 1);
                self.select_cur();
                self.commit_seq();
                self.toast(&format!("{}프레임을 삭제했어요 (Ctrl+Z로 되돌리기)", sel.len()));
            }
            Act::MoveSel(drop) => {
                let Some(v) = &self.video else { return };
                let sel: Vec<usize> = v.sel.iter().copied().filter(|p| *p <= last).collect();
                if sel.is_empty() {
                    return;
                }
                let seq = self.doc.edits.seq.clone();
                let drop = drop.min(seq.len());
                let moved: Vec<usize> = sel.iter().map(|&p| seq[p]).collect();
                let cur_item = seq[self.cur.min(seq.len() - 1)];
                let rest: Vec<usize> = seq
                    .iter()
                    .enumerate()
                    .filter(|(p, _)| !v.sel.contains(p))
                    .map(|(_, s)| *s)
                    .collect();
                let ins = drop - sel.iter().filter(|&&p| p < drop).count();
                let mut new = rest[..ins].to_vec();
                new.extend_from_slice(&moved);
                new.extend_from_slice(&rest[ins..]);
                if new == seq {
                    return;
                }
                self.doc.edits.seq = new;
                // 옮긴 프레임을 계속 선택, 현재 프레임은 원래 보던 그 프레임
                self.cur = self.doc.edits.seq.iter().position(|s| *s == cur_item).unwrap_or(ins);
                if let Some(v) = &mut self.video {
                    v.sel = (ins..ins + moved.len()).collect();
                    v.anchor = ins;
                }
                self.commit_seq();
                self.toast(&format!("{}프레임을 옮겼어요", moved.len()));
            }
            Act::Nudge(d) => {
                let Some(v) = &self.video else { return };
                let (Some(&a), Some(&b)) = (v.sel.first(), v.sel.last()) else { return };
                if d < 0 && a > 0 {
                    self.apply(Act::MoveSel(a - 1));
                } else if d > 0 && b < last {
                    self.apply(Act::MoveSel(b + 2));
                }
            }
            Act::SetSpeed(sp) => {
                self.doc.edits.speed = sp;
                self.doc.commit();
                self.dirty = true;
                self.stop_play();
            }
            Act::SetScale(sc) => {
                self.doc.edits.scale = sc;
                self.doc.commit();
                self.dirty = true;
            }
            Act::Export(kind) => self.start_export(kind),
            Act::CancelExport => {
                if let Some(j) = self.video.as_ref().and_then(|v| v.job.as_ref()) {
                    j.cancel.store(true, Ordering::Relaxed);
                }
            }
            Act::SelectAnnot(id) => {
                self.selected = Some(id);
                // 지금 프레임에서 안 보이면 보이는 첫 프레임으로
                let vis = self.doc.get(id).map(|a| (a.visible_at(self.cur_src()), a.frames.clone()));
                if let Some((false, frames)) = vis {
                    if let Some(p) = self.doc.edits.seq.iter().position(|s| frames.contains(*s)) {
                        self.cur = p;
                        self.select_cur();
                    }
                }
                self.stop_play();
            }
            Act::ShowOut => {
                if let Some(p) = &self.last_out {
                    let _ = std::process::Command::new("explorer")
                        .arg(format!("/select,{}", p.display()))
                        .spawn();
                }
            }
        }
    }

    fn start_export(&mut self, kind: Kind) {
        self.commit_text();
        let Some(v) = &self.video else { return };
        if v.job.is_some() {
            self.toast("이미 저장하는 중이에요");
            return;
        }
        let Some(index) = v.index.clone() else { return };
        let keep = self.doc.edits.seq.clone();
        if keep.is_empty() {
            self.toast("남은 프레임이 없어요");
            return;
        }
        let (out_w, out_h) = export::out_size(self.w, self.h, self.doc.edits.scale);
        let plan = export::Plan {
            src: v.path.clone(),
            kind,
            index,
            keep,
            speed: self.doc.edits.speed,
            with_audio: self.with_audio,
            out_w,
            out_h,
            annots: self.doc.annots.clone(),
        };
        let job = export::start(plan, self.egui_ctx.clone());
        if let Some(v) = &mut self.video {
            v.job = Some(job);
        }
    }

    /// 디코더·내보내기 결과 받기
    fn poll(&mut self, ctx: &egui::Context) {
        // 다른 문서로 바꾼 뒤에도 계속된 저장
        let mut finished = Vec::new();
        self.bg_jobs.retain(|j| match j.done.try_recv() {
            Ok(r) => {
                finished.push((j.kind, r));
                false
            }
            Err(_) => true,
        });
        for (kind, r) in finished {
            match r {
                Ok(p) => {
                    let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    self.last_out = Some(p);
                    self.toast(&format!("{} 저장했어요: {name}", kind.label()));
                }
                Err(e) => self.toast(&format!("{} 저장 실패: {e}", kind.label())),
            }
        }
        let Some(v) = &mut self.video else { return };
        let mut msgs = Vec::new();
        while let Ok(m) = v.server.rx.try_recv() {
            msgs.push(m);
        }
        let mut done = None;
        if let Some(j) = &v.job {
            if let Ok(r) = j.done.try_recv() {
                done = Some((j.kind, r));
            }
        }
        for m in msgs {
            match m {
                Msg::Index(ix) => {
                    let n = ix.frames.len();
                    if let Some(v) = &mut self.video {
                        v.index = Some(ix);
                        v.sel = BTreeSet::from([0]);
                    }
                    // 히스토리에서 다시 연 녹화면 저장해 둔 프레임 편집을 적용
                    match self.pending_edits.take() {
                        Some(e) => self.doc.set_edits_base(e, n),
                        None => self.doc.set_frame_count(n),
                    }
                }
                Msg::Frame(i, px) => {
                    let v = self.video.as_mut().unwrap();
                    if !v.first_frame_logged {
                        v.first_frame_logged = true;
                        metrics::log(&format!(
                            "editor video first frame: {:.1}ms after process start",
                            metrics::ms(self.t_start)
                        ));
                    }
                    // 녹화 미리보기: 처음 받은 프레임으로 한 번
                    if !self.thumb_written {
                        self.thumb_written = true;
                        if let Some(e) = self.entry.clone() {
                            let (w, h, px) = (self.w, self.h, px.clone());
                            std::thread::spawn(move || {
                                if px.len() == (w * h) as usize {
                                    let _ = history::write_thumb(&e, w, h, &px);
                                }
                            });
                        }
                    }
                    self.base = px;
                    self.base_frame = Some(i);
                    self.base_dirty = true;
                }
                Msg::Error(e) => self.toast(&format!("영상을 읽지 못했어요: {e}")),
            }
        }
        if let Some((kind, r)) = done {
            let v = self.video.as_mut().unwrap();
            v.job = None;
            match r {
                Ok(p) => {
                    let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    self.last_out = Some(p);
                    self.dirty = false;
                    self.toast(&format!("{} 저장했어요: {name}", kind.label()));
                    if self.video.as_ref().unwrap().close_after_export {
                        self.video.as_mut().unwrap().allow_close = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                Err(e) => {
                    v.close_after_export = false;
                    self.toast(&format!("{} 저장 실패: {e}", kind.label()));
                }
            }
        }
        // 보여 줄 프레임 요청
        let src = self.cur_src();
        if let Some(v) = &mut self.video {
            if v.index.is_some() && v.requested != Some(src) {
                v.server.request(src);
                v.requested = Some(src);
            }
        }
    }

    /// 왼쪽: 프레임 목록 (번호 · 프레임 시간). 여러 개 선택, 드래그로 순서 이동.
    fn frame_list_ui(&mut self, ui: &mut egui::Ui) {
        let Some(v) = &self.video else { return };
        let Some(index) = v.index.clone() else { return };
        let seq = self.doc.edits.seq.clone();
        let n = seq.len();
        let cur = self.cur;
        let sel = v.sel.clone();
        let follow = v.follow;
        let (list_offset, list_view_h) = (v.list_offset, v.list_view_h);
        let drag_active = v.drag.as_ref().is_some_and(|d| d.active);
        let drop_at = v.drag.as_ref().filter(|d| d.active).map(|d| d.drop);
        let mut acts = Vec::new();

        // 아래 버튼
        Panel::bottom("frame-list-buttons").show(ui, |ui| {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if icons::button(ui, Icon::Trash, None, false, true)
                    .on_hover_text("고른 프레임 삭제 (Delete)")
                    .clicked()
                {
                    acts.push(Act::DeleteFrames);
                }
                let first = sel.first().is_some_and(|p| *p > 0);
                let last = sel.last().is_some_and(|p| *p + 1 < n);
                if icons::button(ui, Icon::Up, None, false, first)
                    .on_hover_text("고른 프레임을 한 칸 위로 (Alt+↑)")
                    .clicked()
                {
                    acts.push(Act::Nudge(-1));
                }
                if icons::button(ui, Icon::Down, None, false, last)
                    .on_hover_text("고른 프레임을 한 칸 아래로 (Alt+↓)")
                    .clicked()
                {
                    acts.push(Act::Nudge(1));
                }
                ui.add_space(6.0);
                if sel.len() > 1 {
                    ui.label(egui::RichText::new(format!("{}개 선택", sel.len())).color(icons::ACCENT))
                        .on_hover_text("이 상태로 그리면 고른 프레임 전부에 함께 그려져요");
                } else {
                    ui.label(egui::RichText::new("1개 선택").weak());
                }
            });
            ui.add_space(2.0);
        });

        // 머리글
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(egui::RichText::new("번호").strong());
            ui.add_space(10.0);
            ui.label(egui::RichText::new("프레임 시간").strong());
        });
        ui.separator();

        // 현재 프레임 따라가기 (재생·키 이동 중)
        let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if follow && list_view_h > 0.0 {
            let top = cur as f32 * ROW_H;
            if top < list_offset {
                area = area.vertical_scroll_offset(top);
            } else if top + ROW_H * 2.0 > list_offset + list_view_h {
                area = area.vertical_scroll_offset(top + ROW_H * 2.0 - list_view_h);
            }
        }
        let mut content_top = None;
        let mut pressed_on: Option<(usize, Pos2)> = None;
        let mods = ui.input(|i| i.modifiers);
        let primary_pressed = ui.input(|i| i.pointer.primary_pressed());
        let text_color = ui.visuals().text_color();
        let annots = &self.doc.annots;
        let out = ui
            .scope(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                area.show_rows(ui, ROW_H, n, |ui, range| {
                    for pos in range.clone() {
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click_and_drag());
                        if pos == range.start {
                            content_top = Some(rect.top() - pos as f32 * ROW_H);
                        }
                        let p = ui.painter();
                        if sel.contains(&pos) {
                            p.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(10, 132, 255, 70));
                        } else if resp.hovered() && !drag_active {
                            p.rect_filled(rect, 0.0, Color32::from_white_alpha(10));
                        }
                        if pos == cur {
                            p.rect_stroke(
                                rect.shrink(0.5),
                                0.0,
                                Stroke::new(1.0, Color32::from_rgb(10, 132, 255)),
                                StrokeKind::Inside,
                            );
                        }
                        let src = seq[pos];
                        p.text(
                            pos2(rect.left() + 34.0, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            format!("{}", pos + 1),
                            FontId::monospace(12.0),
                            text_color,
                        );
                        p.text(
                            pos2(rect.left() + 50.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            format!("{:.3}s", index.dur(src) as f64 / 1e7),
                            FontId::monospace(12.0),
                            text_color,
                        );
                        // 이 프레임에 보이는 표시 객체
                        let mut x = rect.right() - 8.0;
                        for a in annots.iter().filter(|a| a.visible_at(src)).take(3) {
                            p.circle_filled(pos2(x, rect.center().y), 3.0, a.color);
                            x -= 8.0;
                        }
                        // 원래 순서에서 옮겨진 프레임은 원본 번호를 표시
                        if (pos == 0 && src != 0) || (pos > 0 && seq[pos - 1] + 1 != src) {
                            p.text(
                                pos2(x - 2.0, rect.center().y),
                                egui::Align2::RIGHT_CENTER,
                                format!("#{}", src + 1),
                                FontId::proportional(10.0),
                                Color32::from_gray(130),
                            );
                        }
                        if resp.clicked() {
                            acts.push(Act::Click {
                                pos,
                                ctrl: mods.command,
                                shift: mods.shift,
                            });
                        }
                        if primary_pressed && resp.is_pointer_button_down_on() {
                            pressed_on = resp.interact_pointer_pos().map(|pp| (pos, pp));
                        }
                    }
                })
            })
            .inner;
        let list_rect = out.inner_rect;
        let content_top = content_top.unwrap_or(list_rect.top() - out.state.clamped_offset().y);
        if let Some(v) = &mut self.video {
            v.list_offset = out.state.clamped_offset().y;
            // 목록 크기를 알기 전(첫 화면)에는 따라가기를 다음 화면으로 미룬다
            if v.list_view_h > 0.0 {
                v.follow = false;
            }
            v.list_view_h = list_rect.height();
        }

        // --- 드래그로 순서 이동 ---
        let (pointer, down) = ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down()));
        if let Some((pos, pp)) = pressed_on {
            if !mods.command && !mods.shift {
                if !sel.contains(&pos) {
                    acts.push(Act::Click { pos, ctrl: false, shift: false });
                }
                if let Some(v) = &mut self.video {
                    v.drag = Some(ListDrag {
                        start: pp,
                        active: false,
                        drop: pos,
                    });
                }
            }
        }
        if let Some(v) = &mut self.video {
            if let (Some(d), Some(pp)) = (&mut v.drag, pointer) {
                if !d.active && (pp.y - d.start.y).abs() > 6.0 {
                    d.active = true;
                }
                if d.active {
                    d.drop = (((pp.y - content_top) / ROW_H).round().max(0.0) as usize).min(n);
                    // 가장자리에서 자동 스크롤
                    if pp.y < list_rect.top() + ROW_H {
                        ui.scroll_with_delta(vec2(0.0, 8.0));
                    } else if pp.y > list_rect.bottom() - ROW_H {
                        ui.scroll_with_delta(vec2(0.0, -8.0));
                    }
                    ui.ctx().request_repaint();
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                }
            }
            if !down {
                if let Some(d) = v.drag.take() {
                    if d.active {
                        acts.push(Act::MoveSel(d.drop));
                    }
                }
            }
        }
        if let Some(d) = drop_at {
            let y = (content_top + d as f32 * ROW_H).clamp(list_rect.top(), list_rect.bottom());
            ui.painter().with_clip_rect(list_rect.expand(2.0)).line_segment(
                [pos2(list_rect.left(), y), pos2(list_rect.right(), y)],
                Stroke::new(2.0, Color32::from_rgb(255, 214, 10)),
            );
        }

        for a in acts {
            self.apply(a);
        }
    }

    /// 캔버스 아래: 재생바 (위에 표시 객체 구간)
    fn play_bar(&mut self, ui: &mut egui::Ui) {
        let Some(v) = &self.video else { return };
        if v.index.is_none() {
            return;
        }
        let seq = self.doc.edits.seq.clone();
        let n = seq.len().max(1);
        let playing = v.play.is_some();
        let cur = self.cur;
        let mut acts = Vec::new();

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icons::button(ui, Icon::First, None, false, true).on_hover_text("처음 (Home)").clicked() {
                acts.push(Act::Seek(0));
            }
            if icons::button(ui, Icon::Prev, None, false, true).on_hover_text("이전 프레임 (←)").clicked() {
                acts.push(Act::Step(-1));
            }
            let (icon, tip) = if playing { (Icon::Pause, "정지 (Space)") } else { (Icon::Play, "재생 (Space)") };
            if icons::button(ui, icon, None, playing, true).on_hover_text(tip).clicked() {
                acts.push(Act::TogglePlay);
            }
            if icons::button(ui, Icon::Next, None, false, true).on_hover_text("다음 프레임 (→)").clicked() {
                acts.push(Act::Step(1));
            }
            if icons::button(ui, Icon::Last, None, false, true).on_hover_text("끝 (End)").clicked() {
                acts.push(Act::Seek(usize::MAX));
            }
            ui.spacing_mut().item_spacing.x = 8.0;
            let label = format!("{}/{}", cur + 1, n);
            let label_w = 80.0;
            let w = (ui.available_width() - label_w).max(60.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click_and_drag());
            let p = ui.painter_at(rect.expand(2.0));
            let track = Rect::from_center_size(rect.center() + vec2(0.0, 3.0), vec2(rect.width() - 14.0, 6.0));
            p.rect_filled(track, 3.0, Color32::from_gray(150));
            let cell = track.width() / n as f32;
            // 표시 객체 구간 줄 바탕 (흰색 표시도 보이게)
            if !self.doc.annots.is_empty() {
                p.rect_filled(
                    Rect::from_x_y_ranges(track.x_range(), (track.top() - 8.0)..=(track.top() - 2.0)),
                    1.0,
                    Color32::from_gray(90),
                );
            }
            let x_of = |pos: usize| track.left() + (pos as f32 + 0.5) * cell;
            // 표시 객체가 보이는 구간 (고른 것만 밝게)
            for a in &self.doc.annots {
                let c = if self.selected == Some(a.id) { a.color } else { a.color.gamma_multiply(0.45) };
                let mut pos = 0;
                while pos < n {
                    if seq.get(pos).is_some_and(|s| a.visible_at(*s)) {
                        let start = pos;
                        while pos < n && seq.get(pos).is_some_and(|s| a.visible_at(*s)) {
                            pos += 1;
                        }
                        let x0 = track.left() + start as f32 * cell;
                        let x1 = (track.left() + pos as f32 * cell).max(x0 + 2.0);
                        p.rect_filled(
                            Rect::from_x_y_ranges(x0..=x1, (track.top() - 7.0)..=(track.top() - 3.0)),
                            1.0,
                            c,
                        );
                    } else {
                        pos += 1;
                    }
                }
            }
            let blue = Color32::from_rgb(10, 132, 255);
            p.rect_filled(Rect::from_x_y_ranges(track.left()..=x_of(cur), track.y_range()), 3.0, blue);
            p.circle_filled(pos2(x_of(cur), track.center().y), 7.0, blue);
            p.circle_filled(pos2(x_of(cur), track.center().y), 3.0, Color32::WHITE);
            if let Some(pp) = resp.interact_pointer_pos() {
                let pos = (((pp.x - track.left()) / cell).floor().max(0.0) as usize).min(n - 1);
                // 위의 색 막대를 누르면 그 표시 객체를 고른다
                let on_strip = pp.y < track.top() - 1.0;
                let hit = seq.get(pos).and_then(|s| self.doc.annots.iter().rev().find(|a| a.visible_at(*s)).map(|a| a.id));
                if resp.clicked() && on_strip && hit.is_some() {
                    acts.push(Act::SelectAnnot(hit.unwrap()));
                } else if (resp.clicked() || resp.dragged()) && pos != cur {
                    acts.push(Act::Seek(pos));
                }
            }
            resp.on_hover_text("드래그로 이동 · 위의 색 막대는 표시 객체가 보이는 구간 (누르면 그 표시를 골라요)");
            ui.add_sized([label_w, 20.0], egui::Label::new(egui::RichText::new(label).monospace()));
        });

        for a in acts {
            self.apply(a);
        }
    }

    fn shot_script(&mut self, ctx: &egui::Context) {
        let Some((path, step)) = self.shot.clone() else { return };
        let ready = self.base_frame.is_some() && self.video.as_ref().is_none_or(|v| v.index.is_some());
        if !ready {
            return;
        }
        let n = self.video.as_ref().and_then(|v| v.index.as_ref()).map(|i| i.frames.len()).unwrap_or(1);
        match step {
            0 if n > 1 => {
                // 앞뒤 10% 자르기, 가운데 일부 삭제, 한 묶음을 앞으로 옮기기
                let seq = &mut self.doc.edits.seq;
                seq.truncate(n - n / 10);
                seq.drain(..n / 10);
                let m = seq.len();
                seq.drain(m / 3..m / 3 + m / 20);
                let moved: Vec<usize> = seq.drain(m / 2..m / 2 + 5).collect();
                for (k, x) in moved.into_iter().enumerate() {
                    seq.insert(10 + k, x);
                }
                let mut a = self.new_annot(Shape::Arrow { a: pos2(60.0, 60.0), b: pos2(220.0, 160.0) });
                a.id = self.doc.alloc_id();
                a.frames = Frames::range(n / 2 - 20, n / 2 + 40);
                self.doc.annots.push(a);
                // 여러 프레임을 고른 채 그리기: 12번과 28..34번 위치에 붙어야 한다
                self.cur = 30;
                if let Some(v) = &mut self.video {
                    v.sel = (28..34).collect();
                    v.sel.insert(12);
                }
                let mut r = self.new_annot(Shape::Rect { a: pos2(300.0, 80.0), b: pos2(460.0, 200.0) });
                r.id = self.doc.alloc_id();
                r.color = PALETTE[2];
                metrics::log(&format!("shot: multi-frame rect frames = {:?}", r.frames));
                self.doc.annots.push(r);
                let size = self.text_size;
                let mut t = self.new_annot(Shape::Text { pos: Pos2::ZERO, text: "자막 미리보기".into(), size, bg: true });
                if let Shape::Text { pos, .. } = &mut t.shape {
                    *pos = self.subtitle_pos("자막 미리보기", size);
                }
                t.id = self.doc.alloc_id();
                t.color = Color32::WHITE;
                t.frames = Frames::range(n / 2, n - 1);
                self.selected = Some(t.id);
                self.doc.annots.push(t);
                self.doc.commit();
                self.dirty = true;
                if let Some(v) = &mut self.video {
                    v.follow = true;
                }
            }
            40 => {
                let done = self.shot_done.clone();
                let path = path.clone();
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
                    move |img: Arc<ColorImage>| {
                        let [w, h] = img.resolution();
                        let rgba: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                        if let Ok(f) = std::fs::File::create(&path) {
                            let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
                            enc.set_color(png::ColorType::Rgba);
                            enc.set_depth(png::BitDepth::Eight);
                            let _ = enc.write_header().and_then(|mut wr| wr.write_image_data(&rgba));
                        }
                        metrics::log(&format!("editor shot saved {w}x{h} → {}", path.display()));
                        done.store(true, Ordering::Release);
                    },
                )));
            }
            _ => {}
        }
        if step <= 40 {
            self.shot = Some((path.clone(), step + 1));
        }
        ctx.request_repaint();
        if self.shot_done.load(Ordering::Acquire) {
            if let Some(v) = &mut self.video {
                v.allow_close = true;
            }
            self.dirty = false;
            self.shot = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn close_prompt_ui(&mut self, ctx: &egui::Context) {
        let mut act = None;
        egui::Window::new("저장하는 중이에요")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label("MP4/GIF로 저장하는 중이에요. 지금 닫으면 저장이 끊겨요.");
                ui.label(egui::RichText::new("편집 내용은 히스토리에 남아 있어요.").weak());
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("저장이 끝나면 닫기").clicked() {
                        act = Some(1);
                    }
                    if ui.button("저장을 멈추고 닫기").clicked() {
                        act = Some(3);
                    }
                    if ui.button("취소").clicked() {
                        act = Some(4);
                    }
                });
            });
        let Some(a) = act else { return };
        if let Some(v) = &mut self.video {
            v.close_prompt = false;
        }
        match a {
            1 => {
                // 지금 문서의 저장이 끝나면 닫는다 (다른 문서에서 넘어온 저장은 이어서 기다리지 않음)
                let running = self.video.as_ref().is_some_and(|v| v.job.is_some());
                if let Some(v) = &mut self.video {
                    v.close_after_export = running;
                    v.allow_close = !running;
                }
                if !running {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            3 => {
                if let Some(v) = &mut self.video {
                    v.allow_close = true;
                    if let Some(j) = &v.job {
                        j.cancel.store(true, Ordering::Relaxed);
                    }
                }
                for j in &self.bg_jobs {
                    j.cancel.store(true, Ordering::Relaxed);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            _ => {}
        }
    }

    /// 빈 편집기 가운데: 캡처 · 열기 안내
    fn empty_ui(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
        let (mut capture, mut open) = (false, false);
        let inner = egui::Rect::from_center_size(rect.center(), vec2(360.0, 110.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new("아직 연 파일이 없어요").size(18.0));
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add_space(((ui.available_width() - 170.0) * 0.5).max(0.0));
                    capture = icons::button(ui, Icon::Capture, Some("캡처"), false, true).clicked();
                    ui.add_space(8.0);
                    open = icons::button(ui, Icon::Folder, Some("파일 열기"), false, true).clicked();
                });
                ui.add_space(10.0);
                ui.label(egui::RichText::new("PNG · MP4 · GIF").weak());
            });
        });
        if open {
            let ctx = ui.ctx().clone();
            self.open_dialog(&ctx);
        }
        if capture && !ipc::request_capture() {
            self.toast("pebbles-capture(트레이)가 실행 중이 아니에요");
        }
    }

    fn canvas_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let ppp = ctx.pixels_per_point();
        let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        if self.auto_fit && self.canvas.size() != resp.rect.size() {
            self.fit_pending = true;
        }
        self.canvas = resp.rect;
        if self.fit_pending && self.canvas.is_positive() {
            self.fit(ppp);
            self.fit_pending = false;
        }
        painter.rect_filled(self.canvas, 0.0, Color32::from_gray(28));

        // --- 확대/축소, 이동 ---
        if resp.hovered() {
            let (scroll, zd, hover) = ctx.input(|i| (i.smooth_scroll_delta().y, i.zoom_delta(), i.pointer.hover_pos()));
            let factor = zd * (scroll * 0.0015).exp();
            if (factor - 1.0).abs() > 1e-4 {
                if let Some(p) = hover {
                    self.zoom_at(factor, p, ppp);
                }
            }
        }
        if resp.dragged_by(PointerButton::Middle) {
            self.pan += resp.drag_delta();
            self.auto_fit = false;
        }

        // --- 그리기 / 선택 ---
        let pointer_img = resp.interact_pointer_pos().map(|p| self.to_image(p));
        let shift = ctx.input(|i| i.modifiers.shift);

        if resp.drag_started_by(PointerButton::Primary) {
            if let Some(p) = pointer_img {
                self.commit_text();
                match self.tool {
                    Tool::Select => {
                        self.selected = self.hit_test(p);
                        self.drag = match self.selected {
                            Some(id) => Drag::Move { id, last: p, moved: false },
                            None => Drag::None,
                        };
                    }
                    Tool::Text | Tool::Subtitle => {}
                    t => {
                        if let Some(shape) = Self::shape_for(t, p, p) {
                            self.draft = Some(self.new_annot(shape));
                            self.drag = Drag::Create;
                        }
                    }
                }
            }
        } else if resp.dragged_by(PointerButton::Primary) {
            if let Some(p) = pointer_img {
                match &mut self.drag {
                    Drag::Create => {
                        let tool = self.tool;
                        if let Some(d) = &mut self.draft {
                            let a = d.anchor();
                            let b = if shift { Self::constrain(tool, a, p) } else { p };
                            if let Some(s) = Self::shape_for(tool, a, b) {
                                d.shape = s;
                            }
                        }
                        self.draft_entry = self.draft.as_ref().and_then(raster::render).map(|s| {
                            let tex = Self::upload(&ctx, "draft".into(), &s);
                            (s, tex)
                        });
                    }
                    Drag::Move { id, last, moved } => {
                        let d = p - *last;
                        *last = p;
                        if d != Vec2::ZERO {
                            *moved = true;
                            let id = *id;
                            if let Some(a) = self.doc.get_mut(id) {
                                a.translate(d);
                            }
                        }
                    }
                    Drag::None => {}
                }
            }
        }
        if resp.drag_stopped_by(PointerButton::Primary) {
            match std::mem::replace(&mut self.drag, Drag::None) {
                Drag::Create => {
                    if let Some(mut a) = self.draft.take() {
                        if !a.is_degenerate() {
                            a.id = self.doc.alloc_id();
                            self.added(a);
                        }
                    }
                    self.draft_entry = None;
                }
                Drag::Move { moved: true, .. } => {
                    self.doc.commit();
                    self.dirty = true;
                }
                _ => {}
            }
        }
        if resp.clicked_by(PointerButton::Primary) {
            if let Some(p) = pointer_img {
                match self.tool {
                    Tool::Text | Tool::Subtitle => {
                        // 기존 텍스트를 누르면 고치기, 빈 곳이면 새로 쓰기
                        let hit = self.hit_test(p).filter(|id| {
                            self.doc
                                .annots
                                .iter()
                                .any(|a| a.id == *id && matches!(a.shape, Shape::Text { .. }))
                        });
                        match hit {
                            Some(id) => {
                                let pos = self.doc.annots.iter().find(|a| a.id == id).unwrap().anchor();
                                self.begin_text(pos, Some(id), false);
                            }
                            None => self.begin_text(p, None, self.tool == Tool::Subtitle),
                        }
                    }
                    Tool::Select => {
                        self.commit_text();
                        self.selected = self.hit_test(p);
                    }
                    _ => self.commit_text(),
                }
            }
        }
        if resp.double_clicked() && self.tool == Tool::Select {
            if let Some(id) = self.selected {
                let is_text = self.doc.annots.iter().find(|a| a.id == id).map(|a| (matches!(a.shape, Shape::Text { .. }), a.anchor()));
                if let Some((true, pos)) = is_text {
                    self.begin_text(pos, Some(id), false);
                }
            }
        }

        // 커서
        let hover_img = resp.hover_pos().map(|p| self.to_image(p));
        let cursor = match self.tool {
            Tool::Select => {
                if hover_img.and_then(|p| self.hit_test(p)).is_some() {
                    CursorIcon::Move
                } else {
                    CursorIcon::Default
                }
            }
            Tool::Text | Tool::Subtitle => CursorIcon::Text,
            _ => CursorIcon::Crosshair,
        };
        if resp.hovered() {
            ctx.set_cursor_icon(cursor);
        }

        // --- 그리기 ---
        let painter = painter.with_clip_rect(self.canvas);
        let img_rect = Rect::from_min_max(self.to_screen(Pos2::ZERO), self.to_screen(pos2(self.w as f32, self.h as f32)));
        if self.base_dirty && self.base_frame.is_some() && self.base.len() == (self.w * self.h) as usize {
            self.base_dirty = false;
            let mut rgba = Vec::with_capacity(self.base.len() * 4);
            for p in self.base.iter() {
                rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
            }
            let img = ColorImage::from_rgba_unmultiplied([self.w as usize, self.h as usize], &rgba);
            match &mut self.base_tex {
                Some(t) => t.set(img, TextureOptions::LINEAR),
                None => self.base_tex = Some(ctx.load_texture("base", img, TextureOptions::LINEAR)),
            }
        }
        match &self.base_tex {
            // 100% 이상 확대 시 픽셀이 보이도록 nearest가 좋지만 지금은 linear 유지
            Some(t) => {
                painter.image(t.id(), img_rect, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                painter.rect_filled(img_rect, 0.0, Color32::from_gray(40));
                painter.text(
                    self.canvas.center(),
                    egui::Align2::CENTER_CENTER,
                    "불러오는 중…",
                    FontId::proportional(16.0),
                    Color32::from_gray(160),
                );
            }
        }

        let editing_id = self.editing.as_ref().and_then(|e| e.id);
        let annots: Vec<Annot> = self.doc.annots.clone();
        self.sprites.retain(|id, _| annots.iter().any(|a| a.id == *id));
        let shown = self.base_frame.unwrap_or_else(|| self.cur_src());
        for a in &annots {
            if Some(a.id) == editing_id || !a.visible_at(shown) {
                continue;
            }
            self.ensure_sprite(&ctx, a);
            if let (Some(e), Some(r)) = (self.sprites.get(&a.id), self.sprite_rect(a)) {
                let sr = Rect::from_min_max(self.to_screen(r.min), self.to_screen(r.max));
                painter.image(e.tex.id(), sr, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
            }
        }
        if let Some((s, tex)) = &self.draft_entry {
            let r = s.rect();
            let sr = Rect::from_min_max(self.to_screen(r.min), self.to_screen(r.max));
            painter.image(tex.id(), sr, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        }
        if let Some(id) = self.selected {
            if let Some(r) = self
                .doc
                .annots
                .iter()
                .find(|a| a.id == id && a.visible_at(shown))
                .and_then(|a| self.sprite_rect(a))
            {
                let sr = Rect::from_min_max(self.to_screen(r.min), self.to_screen(r.max)).expand(3.0);
                painter.rect_stroke(sr, 2.0, Stroke::new(1.5, Color32::from_rgb(0x5A, 0xC8, 0xFA)), StrokeKind::Outside);
            }
        }

        // --- 텍스트 입력 ---
        if let Some(ed) = &mut self.editing {
            let screen = self.canvas.min + self.pan + ed.pos.to_vec2() * self.zoom;
            let font = FontId::proportional((ed.size * self.zoom).max(6.0));
            let mut commit = false;
            let mut cancel = false;
            egui::Area::new(egui::Id::unique("text-edit"))
                .order(egui::Order::Foreground)
                .fixed_pos(screen)
                .show(&ctx, |ui| {
                    let te = TextEdit::singleline(&mut ed.text)
                        .font(font)
                        .text_color(ed.color)
                        .background_color(Color32::from_black_alpha(90))
                        .desired_width((ed.size * self.zoom * 8.0).max(120.0));
                    let r = ui.add(te);
                    if !ed.focus_requested {
                        r.request_focus();
                        ed.focus_requested = true;
                    }
                    if r.lost_focus() {
                        if ui.input(|i| i.key_pressed(Key::Escape)) {
                            cancel = true;
                        } else {
                            commit = true;
                        }
                    }
                });
            if cancel {
                self.editing = None;
            } else if commit {
                self.commit_text();
            }
        }
    }
}

impl eframe::App for EditorApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame_no += 1;
        if self.frame_no == 1 {
            let since_spawn = self
                .t_spawn
                .map(|t| format!("{}ms", crate::handoff::unix_ms().saturating_sub(t)))
                .unwrap_or_else(|| "?".into());
            metrics::log(&format!(
                "editor first frame: {:.1}ms after process start, {} after capture release ({}x{})",
                metrics::ms(self.t_start),
                since_spawn,
                self.w,
                self.h
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            // 트레이가 "show"/"hide"로 이 창을 다룰 수 있게
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(RawWindowHandle::Win32(h)) = frame.window_handle().map(|h| h.as_raw()) {
                    let hwnd = HWND(h.hwnd.get() as *mut _);
                    ipc::set_main(hwnd);
                    crate::util::set_window_icon(hwnd);                }
            }
        }
        if self.frame_no == 3 {
            metrics::log(&format!("editor frame 3: {}", metrics::memory_summary()));
        }
        if !self.mem_logged && self.t_start.elapsed().as_secs_f32() > 2.0 {
            self.mem_logged = true;
            metrics::log(&format!("editor 2s: {}", metrics::memory_summary()));
        }

        // 다른 프로세스가 넘겨준 새 캡처·녹화
        for cmd in ipc::take() {
            self.handle_cmd(&ctx, &cmd);
        }
        self.poll(&ctx);
        self.tick_play(&ctx);
        self.shot_script(&ctx);

        // 편집 상태는 바뀐 뒤 잠깐 기다렸다가 히스토리에 저장 (드래그 중 매번 쓰지 않게)
        if self.doc.version != self.seen_version.0 {
            self.seen_version = (self.doc.version, Instant::now());
            ctx.request_repaint_after(std::time::Duration::from_millis(AUTO_COPY_MS + 50));
        } else {
            let idle = self.seen_version.1.elapsed().as_millis();
            // 이미지: 편집이 잠깐 멈추면 클립보드에 (기록 제외). 되돌리기를 연달아 누르는 동안은 한 번만.
            if idle >= AUTO_COPY_MS as u128 && self.was_focused {
                self.auto_copy();
            }
            if self.doc.version != self.saved_version {
                if idle >= 800 {
                    self.persist();
                } else {
                    // 자동 복사 때 다시 그린 뒤에도 저장 시점에 한 번 더 깨어나게
                    ctx.request_repaint_after(std::time::Duration::from_millis((800 - idle) as u64 + 50));
                }
            }
        }

        // 다른 창으로 넘어가면 최종본을 클립보드 기록에 남긴다 (캡처하려고 숨을 때도)
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(self.was_focused);
        if self.was_focused && !focused {
            self.finalize_clipboard();
        }
        if focused {
            self.clip_seq = crate::clipboard::sequence();
        }
        self.was_focused = focused;

        if ctx.input(|i| i.viewport().close_requested()) {
            self.commit_text();
            // 편집 내용은 히스토리에 남으므로 묻지 않고 닫는다
            self.persist();
            let saving = !self.bg_jobs.is_empty();
            match &mut self.video {
                // 이미지: 복사하지 않은 변경이나 기록 제외로 넣어 둔 복사본이 있으면 최종본으로 넣는다
                None => self.finalize_clipboard(),
                // 녹화: MP4/GIF로 저장하는 중일 때만 묻는다 (닫으면 저장이 끊기므로)
                Some(v) => {
                    if !v.allow_close && (v.job.is_some() || saving) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                        v.close_prompt = true;
                    }
                }
            }
        }

        let prompt = self.video.as_ref().is_some_and(|v| v.close_prompt);
        if !prompt
            && self.editing.is_none()
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(Key::O))
        {
            self.open_dialog(&ctx);
        }
        if !prompt && !self.empty {
            self.handle_shortcuts(&ctx);
        }

        Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(3.0);
            self.info_row(ui);
            if !self.empty {
                ui.separator();
                // 1줄은 오른쪽 끝 버튼 때문에 창 폭만큼 늘어나므로 2·3줄의 내용 폭만 잰다
                let w2 = self.edit_row(ui);
                ui.separator();
                let w3 = self.output_row(ui);
                self.toolbar_w = w2.max(w3);
            }
            ui.add_space(3.0);
        });
        Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                let pct = self.zoom * ctx.pixels_per_point() * 100.0;
                ui.label(format!("{pct:.0}%")).on_hover_text("0: 화면 맞춤 · 1: 100%");
                ui.separator();
                let msg = match &self.toast {
                    Some((m, t)) if t.elapsed().as_secs_f32() < 2.5 => m.clone(),
                    _ if self.opening.is_some() => self.opening.clone().unwrap_or_default(),
                    _ if self.empty => "[캡처]로 새로 찍거나 [열기]·Ctrl+O로 PNG · MP4 · GIF를 열어요. 지난 캡처는 [히스토리]에 있어요".into(),
                    _ if self.video.is_some() => {
                        "↑/↓ 프레임 이동 · Space 재생 · Ctrl/Shift+클릭 여러 개 선택 (고른 프레임에 함께 그려짐) · 드래그로 순서 이동 · Delete 삭제 · [ / ] 앞뒤 자르기".into()
                    }
                    _ => "휠: 확대/축소 · 가운데 버튼 드래그: 이동 · 0: 화면 맞춤 · 1: 100% · Shift: 각도/정비율 고정 · 편집하면 자동 복사".into(),
                };
                ui.label(msg);
            });
        });
        if self.video.is_some() {
            Panel::left("frames")
                .resizable(false)
                .exact_size(210.0)
                .show(ui, |ui| self.frame_list_ui(ui));
            Panel::bottom("play-bar").show(ui, |ui| {
                ui.add_space(4.0);
                self.play_bar(ui);
                ui.add_space(4.0);
            });
        }
        if self.empty {
            CentralPanel::no_frame().frame(Frame::NONE).show(ui, |ui| self.empty_ui(ui));
        } else {
            CentralPanel::no_frame().frame(Frame::NONE).show(ui, |ui| self.canvas_ui(ui));
        }
        if prompt {
            self.close_prompt_ui(&ctx);
        }

        // 문서를 연 직후: 이번 화면 배치로 잰 크기로 창을 그림에 맞춘다
        // (녹화는 프레임 목록을 다 읽어 재생바까지 자리 잡은 뒤)
        let ready = !self.empty && self.canvas.is_positive() && self.video.as_ref().is_none_or(|v| v.index.is_some());
        if self.snap_pending && ready {
            self.snap_pending = false;
            self.snap_window(frame, ctx.pixels_per_point());
            self.snap_check_at = Some(self.frame_no + 3);
            ctx.request_repaint();
        } else if self.snap_check_at.is_some_and(|f| self.frame_no >= f) {
            self.snap_check_at = None;
            // 그 사이 사용자가 확대·이동했으면 건드리지 않는다
            if self.auto_fit {
                self.snap_window(frame, ctx.pixels_per_point());
            }
        } else if self.snap_check_at.is_some() {
            ctx.request_repaint();
        }

        if self.frame_no <= 3 {
            metrics::log(&format!(
                "editor frame {} built at {:.1}ms",
                self.frame_no,
                metrics::ms(self.t_start)
            ));
        }
        if let Some((_, t)) = &self.toast {
            let left = 2.5 - t.elapsed().as_secs_f32();
            if left > 0.0 {
                ctx.request_repaint_after(std::time::Duration::from_secs_f32(left));
            }
        }
    }
}

/// 파일 열기 창 (PNG · MP4 · GIF). 취소하면 None.
#[cfg(windows)]
fn pick_file(owner: Option<HWND>) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows::core::w;
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let specs = [
            COMDLG_FILTERSPEC { pszName: w!("PNG · MP4 · GIF"), pszSpec: w!("*.png;*.mp4;*.gif") },
            COMDLG_FILTERSPEC { pszName: w!("PNG 그림"), pszSpec: w!("*.png") },
            COMDLG_FILTERSPEC { pszName: w!("MP4 영상"), pszSpec: w!("*.mp4") },
            COMDLG_FILTERSPEC { pszName: w!("GIF"), pszSpec: w!("*.gif") },
        ];
        dlg.SetFileTypes(&specs).ok()?;
        let _ = dlg.SetTitle(w!("열기"));
        if let Ok(o) = dlg.GetOptions() {
            let _ = dlg.SetOptions(o | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        }
        dlg.Show(owner).ok()?;
        let name = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// macOS 파일 열기 창. 1단계는 동영상을 열 수 없으므로 PNG만 고른다. 취소하면 None.
#[cfg(not(windows))]
fn pick_file(_owner: Option<HWND>) -> Option<PathBuf> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setTitle(Some(&NSString::from_str("열기")));
    #[allow(deprecated)]
    panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&["png", "mp4", "gif"].map(NSString::from_str))));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    let url = panel.URLs().firstObject()?;
    url.path().map(|p| PathBuf::from(p.to_string()))
}

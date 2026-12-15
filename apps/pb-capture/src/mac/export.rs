//! macOS용 `editor::export` 자리 (Windows는 `src/editor/export.rs`, Media Foundation).
//!
//! 1단계(편집기만)에서는 MP4/GIF 내보내기가 없다. 편집기 코드가 그대로 빌드되도록 같은 이름만 두고,
//! 시작하면 바로 "아직 지원하지 않아요" 오류로 끝난다. 동영상은 열리지 않으므로 실제로 불릴 일은 없다.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::mpsc::{Receiver, channel};

use super::doc::Annot;
use super::video::{Index, UNSUPPORTED};

pub use super::resize::resize;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Mp4,
    Gif,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Mp4 => "MP4",
            Kind::Gif => "GIF",
        }
    }
}

#[allow(dead_code)]
pub struct Plan {
    pub src: PathBuf,
    pub kind: Kind,
    pub index: Arc<Index>,
    pub keep: Vec<usize>,
    pub speed: f32,
    pub with_audio: bool,
    pub out_w: u32,
    pub out_h: u32,
    pub annots: Vec<Annot>,
}

pub struct Job {
    pub kind: Kind,
    pub progress: Arc<AtomicU32>,
    pub cancel: Arc<AtomicBool>,
    pub done: Receiver<Result<PathBuf, String>>,
}

pub fn start(plan: Plan, ctx: egui::Context) -> Job {
    let (tx, rx) = channel();
    let _ = tx.send(Err(UNSUPPORTED.to_string()));
    ctx.request_repaint();
    Job {
        kind: plan.kind,
        progress: Arc::new(AtomicU32::new(0)),
        cancel: Arc::new(AtomicBool::new(false)),
        done: rx,
    }
}

/// 짝수 크기로 맞춘 출력 크기 (Windows와 같은 계산: 녹화 화면의 크기 표시에 쓴다)
pub fn out_size(w: u32, h: u32, scale: f32) -> (u32, u32) {
    let f = |v: u32| (((v as f32 * scale).round() as u32) & !1).clamp(16, v.max(16) & !1);
    (f(w), f(h))
}

/// GIF 열기 자리 (Windows는 GIF를 MP4로 바꿔 연다)
pub fn gif_to_mp4(
    _src: &Path,
    _first: impl FnOnce(u32, u32, &[u32]) -> Result<PathBuf, String>,
) -> Result<(u32, u32, usize), String> {
    Err(UNSUPPORTED.into())
}

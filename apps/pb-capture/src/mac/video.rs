//! macOS용 `editor::video` 자리 (Windows는 `src/editor/video.rs`, Media Foundation).
//!
//! 1단계(편집기만)에서는 동영상을 읽지 않는다. 편집기 코드가 그대로 빌드되도록 같은 이름의 타입만 두고,
//! 영상을 열면 바로 "아직 지원하지 않아요" 오류를 돌려준다.
//! 녹화 단계에서 AVFoundation 구현으로 바꾸면서 `Index`는 Windows와 함께 쓰는 파일로 옮길 예정이다.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::Arc;

pub const UNSUPPORTED: &str = "macOS에서는 아직 동영상을 열 수 없어요";

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    /// 표시 시각 (100ns)
    pub ts: i64,
    pub key: bool,
}

#[allow(dead_code)]
pub struct Index {
    pub w: u32,
    pub h: u32,
    pub frames: Vec<FrameMeta>,
    pub duration: i64,
    pub has_audio: bool,
}

#[allow(dead_code)]
impl Index {
    pub fn dur(&self, i: usize) -> i64 {
        let n = self.frames.len();
        let end = if i + 1 < n { self.frames[i + 1].ts } else { self.duration.max(self.frames[i].ts + 166_667) };
        (end - self.frames[i].ts).max(1)
    }

    pub fn nearest(&self, ts: i64) -> usize {
        match self.frames.binary_search_by_key(&ts, |f| f.ts) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) if i >= self.frames.len() => self.frames.len() - 1,
            Err(i) => {
                if ts - self.frames[i - 1].ts <= self.frames[i].ts - ts { i - 1 } else { i }
            }
        }
    }

    pub fn key_before(&self, i: usize) -> usize {
        let i = i.min(self.frames.len().saturating_sub(1));
        (0..=i).rev().find(|&k| self.frames[k].key).unwrap_or(0)
    }
}

#[allow(dead_code)]
pub enum Msg {
    Index(Arc<Index>),
    Frame(usize, Arc<Vec<u32>>),
    Error(String),
}

pub fn probe_size(_path: &Path) -> Result<(u32, u32), String> {
    Err(UNSUPPORTED.into())
}

/// 디코딩 스레드 자리: 만들자마자 오류 하나를 보낸다.
pub struct FrameServer {
    pub rx: Receiver<Msg>,
}

impl FrameServer {
    pub fn spawn(_path: PathBuf) -> FrameServer {
        let (tx, rx) = channel();
        let _ = tx.send(Msg::Error(UNSUPPORTED.into()));
        FrameServer { rx }
    }

    pub fn set_ctx(&self, _ctx: &egui::Context) {}

    pub fn request(&self, _i: usize) {}
}

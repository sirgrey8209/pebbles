//! 작업 공통: 진행률·취소·오류·암호 묻기

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Debug)]
pub enum Error {
    Cancelled,
    Msg(String),
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Msg(io_msg(&e))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("취소했어요"),
            Error::Msg(m) => f.write_str(m),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn msg(s: impl Into<String>) -> Error {
    Error::Msg(s.into())
}

/// 자주 보는 I/O 오류는 우리말로
pub fn io_msg(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        NotFound => "파일을 찾을 수 없어요".into(),
        PermissionDenied => "접근 권한이 없거나 다른 프로그램이 쓰고 있어요".into(),
        StorageFull => "디스크 공간이 부족해요".into(),
        UnexpectedEof => "압축 파일이 중간에 끊겨 있어요".into(),
        InvalidData => format!("데이터가 손상됐어요 ({e})"),
        _ => e.to_string(),
    }
}

/// UI 스레드와 작업 스레드가 함께 보는 진행 상태
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    /// 지금 처리 중인 것 (창 첫 줄)
    pub label: Mutex<String>,
}

impl Progress {
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }
    pub fn reset(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
    }
    pub fn set_label(&self, s: String) {
        *self.label.lock().unwrap() = s;
    }
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) }
    }
}

/// 암호를 물어볼 곳 (진행 창 또는 MCP 인자)
pub trait Prompt: Sync {
    /// `wrong`: 앞서 넣은 암호가 틀렸음. 취소하면 Err.
    fn ask(&self, archive: &str, wrong: bool) -> Result<String>;
}

pub struct Ctx<'a> {
    pub prog: &'a Progress,
    pub prompt: &'a dyn Prompt,
    /// 묶음 작업에서 마지막으로 맞은 암호 — 다음 압축 파일에 먼저 조용히 써 본다
    pub last_password: Mutex<Option<String>>,
}

impl<'a> Ctx<'a> {
    pub fn new(prog: &'a Progress, prompt: &'a dyn Prompt) -> Self {
        Ctx { prog, prompt, last_password: Mutex::new(None) }
    }
}

/// 압축 파일 하나에서 암호를 차례로 시도하는 흐름
pub struct PwFlow<'c, 'a> {
    ctx: &'c Ctx<'a>,
    name: String,
    tried_remembered: bool,
    asked: u32,
    pub current: Option<String>,
}

impl<'c, 'a> PwFlow<'c, 'a> {
    pub fn new(ctx: &'c Ctx<'a>, name: &str) -> Self {
        PwFlow { ctx, name: name.to_string(), tried_remembered: false, asked: 0, current: None }
    }

    /// 다음에 써 볼 암호. 처음엔 기억해 둔 암호, 그다음부터는 사용자에게 묻는다.
    /// (기억한 암호를 조용히 써 본 직후에는 "틀렸어요"라고 하지 않는다)
    pub fn next(&mut self) -> Result<String> {
        if !self.tried_remembered {
            self.tried_remembered = true;
            if let Some(p) = self.ctx.last_password.lock().unwrap().clone() {
                self.current = Some(p.clone());
                return Ok(p);
            }
        }
        let wrong = self.asked > 0;
        self.asked += 1;
        let pw = self.ctx.prompt.ask(&self.name, wrong)?;
        self.current = Some(pw.clone());
        Ok(pw)
    }

    /// 맞은 암호를 묶음 작업에 기억
    pub fn accepted(&self) {
        if let Some(p) = &self.current {
            *self.ctx.last_password.lock().unwrap() = Some(p.clone());
        }
    }
}

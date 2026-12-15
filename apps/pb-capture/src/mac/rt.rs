//! 메인 스레드 실행·타이머 (Windows의 PostMessage·SetTimer 자리)
//!
//! 상주 프로세스의 상태(단축키 홀드, 오버레이, 녹화)는 모두 메인 스레드에서만 다룬다 (thread_local).
//! 다른 스레드(소켓·캡처 완료 콜백)는 `main_async`로 메인 스레드에 일을 넘긴다.

use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};

/// 메인 스레드에서 나중에 실행
pub fn main_async(f: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(f);
}

/// `ms` 뒤에 메인 스레드에서 실행
pub fn after_ms(ms: u64, f: impl FnOnce() + Send + 'static) {
    let when = DispatchTime::try_from(Duration::from_millis(ms)).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, f);
}

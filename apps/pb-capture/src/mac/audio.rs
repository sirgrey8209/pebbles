//! macOS용 `crate::audio` 자리 (Windows는 `src/audio.rs`, WASAPI loopback).
//!
//! macOS는 녹화할 때 ScreenCaptureKit이 소리를 함께 주므로 따로 캡처하지 않는다.
//! 편집기(소리 읽기·내보내기)가 쓰는 형식 상수만 Windows와 같게 둔다: 48kHz 스테레오 16비트.

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;

/// 100ns 단위 → 샘플 수
pub fn hns_to_samples(hns: i64) -> i64 {
    (hns as i128 * RATE as i128 / 10_000_000) as i64
}

/// 샘플 수 → 100ns 단위
pub fn samples_to_hns(samples: i64) -> i64 {
    (samples as i128 * 10_000_000 / RATE as i128) as i64
}

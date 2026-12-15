//! AVFoundation 공용 도우미 (녹화 · 편집기 영상 읽기 · 내보내기)
//!
//! - 설정 사전 만들기 (`dict`, `num_i` …)와 H.264 / AAC 인코더 설정
//! - 시각 변환: 편집기는 Windows와 같은 100ns 단위를 쓴다 (`hns` ↔ `CMTime`)
//! - CoreMedia / CoreVideo C 함수 (바인딩 기능을 켜지 않고 직접 선언)

use std::ffi::c_void;
use std::path::Path;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVVideoAllowFrameReorderingKey, AVVideoAverageBitRateKey, AVVideoCodecKey, AVVideoCodecTypeH264,
    AVVideoCompressionPropertiesKey, AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalKey,
    AVVideoProfileLevelH264HighAutoLevel, AVVideoProfileLevelKey, AVVideoWidthKey,
};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_foundation::{NSArray, NSCopying, NSDictionary, NSError, NSNumber, NSString, NSURL};

/// 'BGRA' (kCVPixelFormatType_32BGRA)
pub const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

#[allow(non_snake_case)]
#[repr(C)]
pub struct AudioStreamBasicDescription {
    pub mSampleRate: f64,
    pub mFormatID: u32,
    pub mFormatFlags: u32,
    pub mBytesPerPacket: u32,
    pub mFramesPerPacket: u32,
    pub mBytesPerFrame: u32,
    pub mChannelsPerFrame: u32,
    pub mBitsPerChannel: u32,
    pub mReserved: u32,
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    pub fn CMSampleBufferGetPresentationTimeStamp(sbuf: &CMSampleBuffer) -> CMTime;
    pub fn CMSampleBufferGetNumSamples(sbuf: &CMSampleBuffer) -> isize;
    pub fn CMSampleBufferGetImageBuffer(sbuf: &CMSampleBuffer) -> *mut c_void;
    pub fn CMSampleBufferGetDataBuffer(sbuf: &CMSampleBuffer) -> *mut c_void;
    pub fn CMSampleBufferGetSampleAttachmentsArray(sbuf: &CMSampleBuffer, create: u8) -> *const c_void;
    pub fn CMBlockBufferGetDataLength(bb: *mut c_void) -> usize;
    pub fn CMBlockBufferCopyDataBytes(bb: *mut c_void, offset: usize, len: usize, dest: *mut c_void) -> i32;
    pub fn CMBlockBufferCreateWithMemoryBlock(
        alloc: *const c_void,
        memory: *mut c_void,
        block_len: usize,
        block_alloc: *const c_void,
        custom: *const c_void,
        offset: usize,
        data_len: usize,
        flags: u32,
        out: *mut *mut c_void,
    ) -> i32;
    pub fn CMBlockBufferReplaceDataBytes(src: *const c_void, dest: *mut c_void, offset: usize, len: usize) -> i32;
    pub fn CMAudioFormatDescriptionCreate(
        alloc: *const c_void,
        asbd: *const AudioStreamBasicDescription,
        layout_size: usize,
        layout: *const c_void,
        cookie_size: usize,
        cookie: *const c_void,
        extensions: *const c_void,
        out: *mut *mut c_void,
    ) -> i32;
    pub fn CMAudioSampleBufferCreateReadyWithPacketDescriptions(
        alloc: *const c_void,
        data: *mut c_void,
        format: *mut c_void,
        num_samples: isize,
        pts: CMTime,
        packets: *const c_void,
        out: *mut *mut c_void,
    ) -> i32;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    pub fn CVPixelBufferCreate(alloc: *const c_void, w: usize, h: usize, fmt: u32, attrs: *const c_void, out: *mut *mut c_void) -> i32;
    pub fn CVPixelBufferLockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    pub fn CVPixelBufferUnlockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    pub fn CVPixelBufferGetBaseAddress(pb: *mut c_void) -> *mut u8;
    pub fn CVPixelBufferGetBytesPerRow(pb: *mut c_void) -> usize;
    pub fn CVPixelBufferGetWidth(pb: *mut c_void) -> usize;
    pub fn CVPixelBufferGetHeight(pb: *mut c_void) -> usize;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFRelease(p: *const c_void);
}

// ---------- 시각 ----------

/// 100ns → CMTime
pub fn cm(hns: i64) -> CMTime {
    CMTime { value: hns, timescale: 10_000_000, flags: CMTimeFlags(1), epoch: 0 }
}

/// CMTime → 100ns (버림). 잘못된 시각이면 0.
pub fn hns(t: CMTime) -> i64 {
    if t.flags.0 & 1 == 0 || t.timescale <= 0 {
        return 0;
    }
    (t.value as i128 * 10_000_000 / t.timescale as i128) as i64
}

/// 끝없는 길이 (kCMTimePositiveInfinity)
pub fn cm_infinity() -> CMTime {
    CMTime { value: 0, timescale: 0, flags: CMTimeFlags(1 | 4), epoch: 0 }
}

// ---------- 설정 사전 ----------

pub fn num_i(v: i64) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_i64(v))))
}

pub fn num_f(v: f64) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_f64(v))))
}

pub fn s_obj(s: &NSString) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(s.copy()))
}

pub fn dict(pairs: Vec<(&NSString, Retained<AnyObject>)>) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = pairs.iter().map(|p| p.0).collect();
    let vals: Vec<Retained<AnyObject>> = pairs.into_iter().map(|p| p.1).collect();
    NSDictionary::from_retained_objects(&keys, &vals)
}

pub fn dict_obj(d: Retained<NSDictionary<NSString, AnyObject>>) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(d))
}

pub fn err_text(e: Option<&NSError>) -> String {
    e.map_or_else(|| "알 수 없는 오류".into(), |e| e.localizedDescription().to_string())
}

pub fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// H.264 High. 편집기에서 프레임 이동이 빠르도록 키프레임 0.5초 간격, B-프레임 없음 (Windows와 같은 규칙).
pub fn h264_settings(w: u32, h: u32, fps: f64, bitrate: i64) -> Retained<NSDictionary<NSString, AnyObject>> {
    let gop = (fps * 0.5).round().max(1.0) as i64;
    unsafe {
        let props = dict(vec![
            (AVVideoAverageBitRateKey.unwrap(), num_i(bitrate)),
            (AVVideoMaxKeyFrameIntervalKey.unwrap(), num_i(gop)),
            (&NSString::from_str("MaxKeyFrameIntervalDuration"), num_f(0.5)),
            (AVVideoAllowFrameReorderingKey.unwrap(), num_i(0)),
            (AVVideoProfileLevelKey.unwrap(), s_obj(AVVideoProfileLevelH264HighAutoLevel.unwrap())),
            (AVVideoExpectedSourceFrameRateKey.unwrap(), num_f(fps)),
        ]);
        dict(vec![
            (AVVideoCodecKey.unwrap(), s_obj(AVVideoCodecTypeH264.unwrap())),
            (AVVideoWidthKey.unwrap(), num_i(w as i64)),
            (AVVideoHeightKey.unwrap(), num_i(h as i64)),
            (AVVideoCompressionPropertiesKey.unwrap(), dict_obj(props)),
        ])
    }
}

/// AAC 48kHz 스테레오 192kbps
pub fn aac_settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    dict(vec![
        (&NSString::from_str("AVFormatIDKey"), num_i(u32::from_be_bytes(*b"aac ") as i64)),
        (&NSString::from_str("AVSampleRateKey"), num_f(48_000.0)),
        (&NSString::from_str("AVNumberOfChannelsKey"), num_i(2)),
        (&NSString::from_str("AVEncoderBitRateKey"), num_i(192_000)),
    ])
}

/// 48kHz 스테레오 16비트 인터리브 PCM (읽기 출력 설정)
pub fn pcm_settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    dict(vec![
        (&NSString::from_str("AVFormatIDKey"), num_i(u32::from_be_bytes(*b"lpcm") as i64)),
        (&NSString::from_str("AVSampleRateKey"), num_f(48_000.0)),
        (&NSString::from_str("AVNumberOfChannelsKey"), num_i(2)),
        (&NSString::from_str("AVLinearPCMBitDepthKey"), num_i(16)),
        (&NSString::from_str("AVLinearPCMIsFloatKey"), num_i(0)),
        (&NSString::from_str("AVLinearPCMIsBigEndianKey"), num_i(0)),
        (&NSString::from_str("AVLinearPCMIsNonInterleaved"), num_i(0)),
    ])
}

/// BGRA 픽셀 버퍼 설정 (디코더 출력 · 인코더 입력). 크기는 인코더 입력에만 준다.
pub fn bgra_settings(size: Option<(u32, u32)>) -> Retained<NSDictionary<NSString, AnyObject>> {
    let mut v = vec![(NSString::from_str("PixelFormatType"), num_i(BGRA as i64))];
    if let Some((w, h)) = size {
        v.push((NSString::from_str("Width"), num_i(w as i64)));
        v.push((NSString::from_str("Height"), num_i(h as i64)));
    }
    dict(v.iter().map(|(k, o)| (&**k, o.clone())).collect())
}

/// 샘플 첨부 정보에 "키프레임 아님" 표시가 없으면 키프레임
pub fn is_sync(sample: &CMSampleBuffer) -> bool {
    unsafe {
        let arr = CMSampleBufferGetSampleAttachmentsArray(sample, 0);
        if arr.is_null() {
            return true;
        }
        let arr = &*(arr as *const NSArray<NSDictionary<NSString, AnyObject>>);
        let Some(d) = arr.firstObject() else { return true };
        match d.objectForKey(&NSString::from_str("NotSync")) {
            Some(v) => {
                let n: Option<&NSNumber> = v.downcast_ref();
                !n.is_some_and(|n| n.boolValue())
            }
            None => true,
        }
    }
}

//! 시스템 소리 캡처 (WASAPI loopback)
//!
//! 기본 재생 장치에서 나가는 소리를 그대로 받는다 (마이크 아님, 기획 §3).
//! 형식은 항상 48kHz 스테레오 16비트로 받는다: 장치 형식이 달라도 Windows가 변환해 준다
//! (AUTOCONVERTPCM). AAC 인코더가 받는 형식과 같아서 따로 변환하지 않는다.
//!
//! loopback은 소리가 안 날 때 패킷을 주지 않는다. 빈 구간은 녹화 쪽에서 무음으로 채운다.

use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::core::*;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
/// 100ns 단위 → 샘플 수
pub fn hns_to_samples(hns: i64) -> i64 {
    (hns as i128 * RATE as i128 / 10_000_000) as i64
}
pub fn samples_to_hns(samples: i64) -> i64 {
    (samples as i128 * 10_000_000 / RATE as i128) as i64
}

pub struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

// SAFETY: WASAPI 객체는 MTA에서 만들고 녹음 스레드 하나만 쓴다.
unsafe impl Send for Loopback {}

impl Loopback {
    /// 열고 바로 시작한다. 이 시점부터 패킷이 쌓이므로 `read`를 주기적으로 불러야 한다.
    pub fn open() -> Result<Loopback> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let block = (CHANNELS * 2) as u16;
            let wfx = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: CHANNELS as u16,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * block as u32,
                nBlockAlign: block,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                2_000_000, // 200ms 버퍼
                0,
                &wfx,
                None,
            )?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Loopback { client, capture })
        }
    }

    /// 쌓인 패킷을 모두 꺼낸다. `f(패킷 첫 샘플의 시각(100ns, QPC 기준), 샘플(스테레오 인터리브))`
    pub fn read(&self, mut f: impl FnMut(i64, &[i16])) -> Result<()> {
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    return Ok(());
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                let mut qpc = 0u64;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
                let len = (frames * CHANNELS) as usize;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    f(qpc as i64, &vec![0i16; len]);
                } else {
                    f(qpc as i64, std::slice::from_raw_parts(data as *const i16, len));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

//! 사이트 아이콘(파비콘). 탭이 받은 PNG를 사이트(호스트)별로 저장해 두고 탭·즐겨찾기 바에 그린다.
//!
//! - 저장 위치: data_dir/favicons/<호스트>.png. 한 번 가 본 사이트는 다음 실행에도 아이콘이 있다.
//! - HICON은 그릴 크기(px)마다 따로 만들어 둔다(DPI가 다른 모니터).
//! - UI 스레드 전용(앱 상태 안에 있다).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, DestroyIcon, HICON, LR_DEFAULTCOLOR};
use windows::core::Result;

const MAX_PNG: usize = 1 << 20;

/// 그 크기로 만든 아이콘. 버릴 때 해제한다.
struct Icon(HICON);

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

struct Fav {
    png: Vec<u8>,
    icons: Vec<(i32, Option<Icon>)>, // (크기, 만들기 실패면 None)
}

#[derive(Default)]
pub struct Cache {
    map: RefCell<HashMap<String, Option<Fav>>>, // None = 디스크에도 없음
}

fn dir() -> PathBuf {
    crate::data_dir().join("favicons")
}

fn path(key: &str) -> PathBuf {
    let name: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    dir().join(format!("{name}.png"))
}

/// URL → 아이콘을 묶는 키(호스트, 포트 포함, 앞의 www. 제외). http(s)가 아니면 None.
pub fn key(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h).to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    (!host.is_empty()).then_some(host)
}

impl Cache {
    fn load(&self, key: &str) {
        let mut map = self.map.borrow_mut();
        if !map.contains_key(key) {
            let fav = std::fs::read(path(key)).ok().filter(|b| !b.is_empty() && b.len() <= MAX_PNG).map(|png| Fav { png, icons: Vec::new() });
            map.insert(key.to_string(), fav);
        }
    }

    pub fn has(&self, key: &str) -> bool {
        self.load(key);
        self.map.borrow().get(key).is_some_and(|f| f.is_some())
    }

    /// px 크기 아이콘. 없으면 None.
    pub fn get(&self, key: &str, px: i32) -> Option<HICON> {
        self.load(key);
        let mut map = self.map.borrow_mut();
        let fav = map.get_mut(key)?.as_mut()?;
        if let Some((_, icon)) = fav.icons.iter().find(|(s, _)| *s == px) {
            return icon.as_ref().map(|i| i.0);
        }
        // PNG를 그대로 아이콘 리소스로 넘기면 시스템이 원하는 크기로 줄여 준다
        let icon = unsafe { CreateIconFromResourceEx(&fav.png, true, 0x0003_0000, px, px, LR_DEFAULTCOLOR) }.ok().map(Icon);
        let h = icon.as_ref().map(|i| i.0);
        fav.icons.push((px, icon));
        h
    }

    /// 새 아이콘을 기억하고 디스크에 쓴다. 바뀌었으면 true.
    pub fn set(&self, key: &str, png: Vec<u8>) -> bool {
        if png.is_empty() || png.len() > MAX_PNG {
            return false;
        }
        self.load(key);
        let mut map = self.map.borrow_mut();
        if map.get(key).is_some_and(|f| f.as_ref().is_some_and(|f| f.png == png)) {
            return false;
        }
        let _ = std::fs::create_dir_all(dir());
        let p = path(key);
        let tmp = p.with_extension("png.tmp");
        if std::fs::write(&tmp, &png).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
        map.insert(key.to_string(), Some(Fav { png, icons: Vec::new() }));
        true
    }
}

/// IStream을 끝까지 읽는다.
pub fn read_stream(s: &IStream) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut got = 0u32;
        unsafe { s.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut got)) }.ok()?;
        if got == 0 {
            break;
        }
        out.extend_from_slice(&buf[..got as usize]);
        if out.len() > MAX_PNG {
            return Err(E_FAIL.into());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::key;

    #[test]
    fn keys() {
        assert_eq!(key("https://www.naver.com/").as_deref(), Some("naver.com"));
        assert_eq!(key("https://music.youtube.com/watch?v=1").as_deref(), Some("music.youtube.com"));
        assert_eq!(key("http://192.168.0.10:5000/Build/").as_deref(), Some("192.168.0.10:5000"));
        assert_eq!(key("https://user@Example.com#x").as_deref(), Some("example.com"));
        assert_eq!(key("chrome://history/"), None);
        assert_eq!(key("about:blank"), None);
    }
}

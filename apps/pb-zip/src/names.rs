//! 압축 파일 안 이름 → 안전한 Windows 경로
//!
//! - 인코딩: UTF-8 표시(또는 Info-ZIP 유니코드 경로)가 없는 ZIP·TAR 이름은 코드 페이지를 추정한다.
//!   후보(시스템 ANSI, 949 한국어, 932 일본어, 936 중국어 간체, 950 번체, 437 DOS)로 모든 이름을
//!   엄격하게 디코딩해 보고, 실패한 후보는 버린 뒤 "그 언어에서 자주 쓰는 글자 영역"에 점수를 매겨 고른다.
//!   변환은 Windows MultiByteToWideChar를 쓰므로 변환표를 exe에 넣지 않는다.
//! - macOS에서 만든 압축은 한글·일본어 가나가 자모/탁점으로 분해(NFD)돼 있어 NFC로 합친다.
//! - 경로: `..`·절대 경로·드라이브를 버리고, Windows에서 못 쓰는 글자와 예약 이름(CON 등)을 고친다.

use std::path::PathBuf;

use windows::Win32::Globalization::{
    GetACP, MB_ERR_INVALID_CHARS, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar, NormalizationC, NormalizeString,
};

/// 이름 바이트들을 한 가지 코드 페이지로 디코딩한다. `utf8`이 true인 항목은 UTF-8로 본다.
pub fn decode_all(items: &[(&[u8], bool)]) -> Vec<String> {
    // UTF-8 표시가 없고 ASCII도 아닌 이름만 추정 대상
    let unknown: Vec<&[u8]> = items.iter().filter(|(b, u)| !*u && !b.is_ascii()).map(|(b, _)| *b).collect();
    let cp = if unknown.is_empty() || unknown.iter().all(|b| std::str::from_utf8(b).is_ok()) {
        None // 전부 UTF-8로 읽힌다 (표시 없이 UTF-8로 만든 압축이 많다)
    } else {
        Some(guess_codepage(&unknown))
    };
    items
        .iter()
        .map(|(b, u)| {
            let s = if *u || b.is_ascii() || cp.is_none() {
                String::from_utf8_lossy(b).into_owned()
            } else {
                decode(cp.unwrap(), b, false).unwrap_or_else(|| String::from_utf8_lossy(b).into_owned())
            };
            nfc(&s)
        })
        .collect()
}

/// 이름 하나 (TAR처럼 목록을 미리 다 못 보는 경우): UTF-8 → 추정 코드 페이지
pub fn decode_one(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return nfc(s);
    }
    let cp = guess_codepage(&[b]);
    nfc(&decode(cp, b, false).unwrap_or_else(|| String::from_utf8_lossy(b).into_owned()))
}

/// 이름 묶음의 코드 페이지 추정. 전부 ASCII·UTF-8로 읽히면 None(= UTF-8).
pub fn guess(names: &[&[u8]]) -> Option<u32> {
    let unknown: Vec<&[u8]> = names.iter().copied().filter(|b| !b.is_ascii()).collect();
    if unknown.is_empty() || unknown.iter().all(|b| std::str::from_utf8(b).is_ok()) {
        return None;
    }
    Some(guess_codepage(&unknown))
}

/// `guess`로 고른 코드 페이지로 디코딩 (+ NFC)
pub fn decode_with(cp: Option<u32>, b: &[u8]) -> String {
    let s = match cp {
        Some(cp) if !b.is_ascii() => decode(cp, b, false).unwrap_or_else(|| String::from_utf8_lossy(b).into_owned()),
        _ => String::from_utf8_lossy(b).into_owned(),
    };
    nfc(&s)
}

fn acp() -> u32 {
    unsafe { GetACP() }
}

fn guess_codepage(names: &[&[u8]]) -> u32 {
    let sys = acp();
    let mut cands = vec![sys];
    for cp in [949, 932, 936, 950, 437] {
        if !cands.contains(&cp) {
            cands.push(cp);
        }
    }
    let mut best: Option<(i64, bool, u32)> = None;
    for &cp in &cands {
        // 하나라도 엄격 디코딩에 실패하면 그 코드 페이지는 아니다
        if !names.iter().all(|b| decode(cp, b, true).is_some()) {
            continue;
        }
        let score: i64 = names.iter().map(|b| score(cp, b)).sum();
        let key = (score, cp == sys, cp);
        if best.is_none_or(|b| (key.0, key.1) > (b.0, b.1)) {
            best = Some(key);
        }
    }
    best.map(|b| b.2).unwrap_or(sys)
}

/// 그 코드 페이지에서 "흔한 글자"로 읽히면 점수를 더하고, 드문 확장 영역이면 뺀다
fn score(cp: u32, b: &[u8]) -> i64 {
    let mut s = 0i64;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c < 0x80 {
            i += 1;
            continue;
        }
        let t = b.get(i + 1).copied().unwrap_or(0);
        let (pts, len) = match cp {
            949 => match c {
                0xB0..=0xC8 if t >= 0xA1 => (6, 2), // KS X 1001 한글 2350자
                0xA1..=0xAF if t >= 0xA1 => (1, 2), // 기호·자모
                0xCA..=0xFD if t >= 0xA1 => (2, 2), // 한자
                0x81..=0xFE => (-2, 2),             // 확장 완성형(드묾)
                _ => (-4, 1),
            },
            932 => match c {
                0xA1..=0xDF => (-3, 1),       // 반각 가타카나
                0x82 | 0x83 => (6, 2),        // 히라가나·가타카나·전각 영숫자
                0x81 => (1, 2),               // 기호
                0x88..=0x98 => (4, 2),        // 제1수준 한자
                0x99..=0x9F | 0xE0..=0xEA => (1, 2),
                0x84..=0x87 | 0xEB..=0xFC => (-2, 2),
                _ => (-4, 1),
            },
            936 => match c {
                0xB0..=0xD7 if t >= 0xA1 => (4, 2), // GB2312 1급 한자
                0xD8..=0xF7 if t >= 0xA1 => (1, 2),
                0xA1..=0xA9 if t >= 0xA1 => (1, 2),
                0x81..=0xFE => (-2, 2),
                _ => (-4, 1),
            },
            950 => match c {
                0xA4..=0xC6 if t >= 0x40 => (4, 2), // 상용자
                0xC9..=0xF9 if t >= 0x40 => (1, 2),
                0xA1..=0xA3 if t >= 0x40 => (1, 2),
                0x81..=0xFE => (-2, 2),
                _ => (-4, 1),
            },
            _ => (-2, 1), // 단일 바이트 코드 페이지: 마지막 수단
        };
        s += pts;
        i += len;
    }
    s
}

fn decode(cp: u32, b: &[u8], strict: bool) -> Option<String> {
    if b.is_empty() {
        return Some(String::new());
    }
    let flags = if strict && cp != 437 && cp < 50000 { MB_ERR_INVALID_CHARS } else { MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0) };
    unsafe {
        let n = MultiByteToWideChar(cp, flags, b, None);
        if n <= 0 {
            return None;
        }
        let mut buf = vec![0u16; n as usize];
        let n = MultiByteToWideChar(cp, flags, b, Some(&mut buf));
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(String::from_utf16_lossy(&buf))
    }
}

/// 분해된 한글 자모·가나 탁점(macOS NFD)을 합친다
pub fn nfc(s: &str) -> String {
    if s.is_ascii() {
        return s.to_string();
    }
    let src: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let need = NormalizeString(NormalizationC, &src, None);
        if need <= 0 {
            return s.to_string();
        }
        let mut buf = vec![0u16; need as usize];
        let n = NormalizeString(NormalizationC, &src, Some(&mut buf));
        if n <= 0 {
            return s.to_string();
        }
        buf.truncate(n as usize);
        String::from_utf16_lossy(&buf)
    }
}

/// macOS가 덧붙이는 리소스 포크 폴더는 풀지 않는다
pub fn is_junk(name: &str) -> bool {
    let first = name.trim_start_matches(['/', '\\']).split(['/', '\\']).next().unwrap_or("");
    first == "__MACOSX"
}

/// 압축 안 이름 → 풀 폴더 기준 상대 경로. 쓸 수 있는 부분이 없으면 None.
pub fn safe_rel_path(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in name.split(['/', '\\']) {
        if let Some(c) = clean_component(comp) {
            out.push(c);
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn clean_component(c: &str) -> Option<String> {
    if c.is_empty() || c == "." || c == ".." {
        return None;
    }
    let mut s: String = c.chars().map(|ch| if (ch as u32) < 0x20 || "<>:\"|?*".contains(ch) { '_' } else { ch }).collect();
    // Windows는 끝의 점·공백을 지워 버리므로 미리 정리
    let trimmed = s.trim_end_matches(['.', ' ']).len();
    s.truncate(trimmed);
    if s.is_empty() {
        s.push('_');
    }
    let base = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit());
    if reserved {
        s.insert(0, '_');
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(cp: u32, s: &str) -> Vec<u8> {
        use windows::Win32::Globalization::WideCharToMultiByte;
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let n = WideCharToMultiByte(cp, 0, &w, None, None, None);
            let mut buf = vec![0u8; n as usize];
            WideCharToMultiByte(cp, 0, &w, Some(&mut buf), None, None);
            buf
        }
    }

    fn roundtrip(cp: u32, names: &[&str]) {
        let bytes: Vec<Vec<u8>> = names.iter().map(|n| enc(cp, n)).collect();
        let items: Vec<(&[u8], bool)> = bytes.iter().map(|b| (b.as_slice(), false)).collect();
        assert_eq!(decode_all(&items), names, "cp {cp}");
    }

    #[test]
    fn korean() {
        roundtrip(949, &["한글 폴더/", "한글 폴더/보고서 최종.hwp", "사진/여름 휴가.jpg"]);
        roundtrip(949, &["가나다.txt"]);
    }

    #[test]
    fn japanese() {
        roundtrip(932, &["日本語/", "日本語/テスト資料.xlsx", "ひらがな.txt"]);
        roundtrip(932, &["説明書.pdf"]);
    }

    #[test]
    fn chinese() {
        roundtrip(936, &["中文文件夹/", "中文文件夹/测试文档.docx"]);
        roundtrip(950, &["繁體中文/", "繁體中文/說明文件.txt"]);
    }

    #[test]
    fn utf8_and_nfd() {
        // macOS: 한 = ᄒ + ᅡ + ᆫ (NFD)
        let nfd = "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}.txt";
        let items = [(nfd.as_bytes(), true)];
        assert_eq!(decode_all(&items), vec!["한글.txt".to_string()]);
        let items = [("폴더/파일.txt".as_bytes(), false)];
        assert_eq!(decode_all(&items), vec!["폴더/파일.txt".to_string()]);
    }

    #[test]
    fn paths() {
        assert_eq!(safe_rel_path("../../etc/passwd"), Some(PathBuf::from("etc\\passwd")));
        assert_eq!(safe_rel_path("/abs/x"), Some(PathBuf::from("abs\\x")));
        assert_eq!(safe_rel_path("C:\\Windows\\a"), Some(PathBuf::from("C_\\Windows\\a")));
        assert_eq!(safe_rel_path("a/CON.txt"), Some(PathBuf::from("a\\_CON.txt")));
        assert_eq!(safe_rel_path("a/b?.txt "), Some(PathBuf::from("a\\b_.txt")));
        assert_eq!(safe_rel_path("./"), None);
        assert!(is_junk("__MACOSX/._a.txt"));
        assert!(!is_junk("a/__MACOSX"));
    }
}

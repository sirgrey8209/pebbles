//! 주소창 입력을 실제 URL로 바꾼다. 주소처럼 보이지 않으면 검색어로 취급한다.

const SEARCH: &str = "https://www.google.com/search?q=";

pub fn resolve(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    const SCHEMES: [&str; 10] = [
        "http://", "https://", "file:", "about:", "edge:", "data:", "view-source:", "blob:",
        "ftp://", "mailto:",
    ];
    if SCHEMES.iter().any(|p| lower.starts_with(p)) {
        return Some(s.to_string());
    }
    // C:\path 또는 C:/path
    let b = s.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        return Some(format!("file:///{}", s.replace('\\', "/")));
    }
    if s.chars().any(char::is_whitespace) {
        return Some(search(s));
    }
    let host_port = s.split(['/', '?', '#']).next().unwrap_or("");
    let host = match host_port.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) => h,
        _ => host_port,
    }
    .to_lowercase();
    if host == "localhost" || is_ipv4(&host) {
        return Some(format!("http://{s}"));
    }
    if let Some((name, tld)) = host.rsplit_once('.') {
        if !name.is_empty() && tld.chars().count() >= 2 && tld.chars().all(char::is_alphabetic) {
            return Some(format!("https://{s}"));
        }
    }
    Some(search(s))
}

fn is_ipv4(h: &str) -> bool {
    let parts: Vec<&str> = h.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok())
}

fn search(q: &str) -> String {
    let mut out = String::from(SEARCH);
    for &c in q.as_bytes() {
        match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(c as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{c:02X}")),
        }
    }
    out
}

/// 주소창에 보여줄 문자열. 빈 탭은 비워 둔다.
pub fn display(url: &str) -> &str {
    if url == "about:blank" { "" } else { url }
}

#[cfg(test)]
mod tests {
    use super::resolve;

    #[test]
    fn cases() {
        assert_eq!(resolve("naver.com").unwrap(), "https://naver.com");
        assert_eq!(resolve("https://a.b/c").unwrap(), "https://a.b/c");
        assert_eq!(resolve("localhost:3000/x").unwrap(), "http://localhost:3000/x");
        assert_eq!(resolve("192.168.0.1").unwrap(), "http://192.168.0.1");
        assert_eq!(resolve("rust lang").unwrap(), "https://www.google.com/search?q=rust+lang");
        assert_eq!(resolve("hello").unwrap(), "https://www.google.com/search?q=hello");
        assert_eq!(resolve("C:\\a\\b.html").unwrap(), "file:///C:/a/b.html");
        assert!(resolve("   ").is_none());
        assert!(resolve("한글").unwrap().starts_with("https://www.google.com/search?q=%ED"));
    }
}

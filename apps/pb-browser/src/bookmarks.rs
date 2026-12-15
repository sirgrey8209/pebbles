//! 즐겨찾기: 텍스트 파일 하나(bookmarks.tsv). 메모장으로 직접 고쳐도 된다.
//!
//! - `URL<TAB>제목` 한 줄 = 링크 하나
//! - `[이름]` 한 줄 = 폴더. 그 아래 탭을 하나 더 들여 쓴 줄들이 폴더 안의 항목이다.
//! - `#`으로 시작하는 줄은 주석.
//!
//! 맨 바깥(들여쓰기 없는) 항목이 즐겨찾기 바에 순서대로 놓인다.

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Link { title: String, url: String },
    Folder { name: String, children: Vec<Node> },
}

impl Node {
    pub fn label(&self) -> &str {
        match self {
            Node::Link { title, .. } => title,
            Node::Folder { name, .. } => name,
        }
    }
}

pub fn file() -> PathBuf {
    crate::data_dir().join("bookmarks.tsv")
}

pub fn modified() -> Option<SystemTime> {
    std::fs::metadata(file()).and_then(|m| m.modified()).ok()
}

pub fn load() -> Vec<Node> {
    std::fs::read_to_string(file()).map(|t| parse(&t)).unwrap_or_default()
}

pub fn parse(text: &str) -> Vec<Node> {
    // 열린 폴더 스택. 0번은 맨 바깥.
    let mut stack: Vec<(String, Vec<Node>)> = vec![(String::new(), Vec::new())];
    fn close_top(stack: &mut Vec<(String, Vec<Node>)>) {
        let (name, children) = stack.pop().expect("stack");
        stack.last_mut().expect("root").1.push(Node::Folder { name, children });
    }
    for raw in text.lines() {
        let depth = raw.chars().take_while(|&c| c == '\t').count();
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        while stack.len() > depth + 1 {
            close_top(&mut stack);
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            stack.push((name.trim().to_string(), Vec::new()));
            continue;
        }
        let (url, title) = line.split_once('\t').unwrap_or((line, ""));
        let (url, title) = (url.trim(), title.trim());
        stack.last_mut().expect("root").1.push(Node::Link {
            url: url.to_string(),
            title: if title.is_empty() { url.to_string() } else { title.to_string() },
        });
    }
    while stack.len() > 1 {
        close_top(&mut stack);
    }
    stack.pop().map(|r| r.1).unwrap_or_default()
}

pub fn to_text(list: &[Node]) -> String {
    fn write(out: &mut String, nodes: &[Node], depth: usize) {
        let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
        for n in nodes {
            out.extend(std::iter::repeat_n('\t', depth));
            match n {
                Node::Link { title, url } => {
                    out.push_str(&clean(url));
                    out.push('\t');
                    out.push_str(&clean(title));
                    out.push('\n');
                }
                Node::Folder { name, children } => {
                    out.push('[');
                    out.push_str(&clean(name));
                    out.push_str("]\n");
                    write(out, children, depth + 1);
                }
            }
        }
    }
    let mut out = String::from("# pb-browser 즐겨찾기: 한 줄에 `URL<탭>제목`. `[폴더]` 아래 항목은 탭으로 한 칸 더 들여 쓴다.\n");
    write(&mut out, list, 0);
    out
}

pub fn save(list: &[Node]) -> std::io::Result<()> {
    let path = file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tsv.tmp");
    std::fs::write(&tmp, to_text(list))?;
    std::fs::rename(tmp, path)
}

pub fn contains(list: &[Node], url: &str) -> bool {
    !url.is_empty()
        && list.iter().any(|n| match n {
            Node::Link { url: u, .. } => u == url,
            Node::Folder { children, .. } => contains(children, url),
        })
}

/// url과 같은 링크를 폴더 안까지 모두 지운다.
pub fn remove_url(list: &mut Vec<Node>, url: &str) {
    list.retain(|n| !matches!(n, Node::Link { url: u, .. } if u == url));
    for n in list.iter_mut() {
        if let Node::Folder { children, .. } = n {
            remove_url(children, url);
        }
    }
}

/// 폴더 안까지 모든 링크 URL (순서대로).
pub fn links(list: &[Node]) -> Vec<String> {
    let mut out = Vec::new();
    for n in list {
        match n {
            Node::Link { url, .. } => out.push(url.clone()),
            Node::Folder { children, .. } => out.extend(links(children)),
        }
    }
    out
}

// ── 크롬에서 가져오기 ───────────────────────────────────
fn chrome_file() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Google").join("Chrome").join("User Data");
    // 마지막으로 쓴 프로필, 없으면 Default
    let last = std::fs::read_to_string(base.join("Local State"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["profile"]["last_used"].as_str().map(String::from));
    last.into_iter()
        .chain(["Default".to_string()])
        .map(|p| base.join(p).join("Bookmarks"))
        .find(|p| p.is_file())
}

/// 크롬 즐겨찾기를 list에 합친다. 북마크바 내용은 맨 바깥에, 기타·모바일 북마크는 같은 이름의 폴더로.
/// 이미 있는 링크(같은 위치·같은 URL)와 폴더(같은 이름)는 겹치지 않게 합친다. 새로 더한 링크 수를 돌려준다.
pub fn import_chrome(list: &mut Vec<Node>) -> Result<usize, String> {
    let path = chrome_file().ok_or("크롬 즐겨찾기 파일을 찾지 못했어요.")?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let roots = &v["roots"];
    let mut added = merge(list, convert_children(&roots["bookmark_bar"]));
    for key in ["other", "synced"] {
        let children = convert_children(&roots[key]);
        if !children.is_empty() {
            let name = roots[key]["name"].as_str().unwrap_or(key).to_string();
            added += merge(list, vec![Node::Folder { name, children }]);
        }
    }
    Ok(added)
}

fn convert(v: &Value) -> Option<Node> {
    let name = v["name"].as_str().unwrap_or("").trim().to_string();
    match v["type"].as_str()? {
        "url" => {
            let url = v["url"].as_str()?.to_string();
            Some(Node::Link { title: if name.is_empty() { url.clone() } else { name }, url })
        }
        "folder" => Some(Node::Folder { name, children: convert_children(v) }),
        _ => None,
    }
}

fn convert_children(v: &Value) -> Vec<Node> {
    v["children"].as_array().map(|a| a.iter().filter_map(convert).collect()).unwrap_or_default()
}

fn merge(dst: &mut Vec<Node>, src: Vec<Node>) -> usize {
    let mut added = 0;
    for n in src {
        match n {
            Node::Link { ref url, .. } => {
                if !dst.iter().any(|d| matches!(d, Node::Link { url: u, .. } if u == url)) {
                    dst.push(n);
                    added += 1;
                }
            }
            Node::Folder { name, children } => {
                let same = dst.iter_mut().find_map(|d| match d {
                    Node::Folder { name: dn, children: dc } if *dn == name => Some(dc),
                    _ => None,
                });
                match same {
                    Some(dc) => added += merge(dc, children),
                    None => {
                        added += links(&children).len();
                        dst.push(Node::Folder { name, children });
                    }
                }
            }
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(t: &str, u: &str) -> Node {
        Node::Link { title: t.into(), url: u.into() }
    }

    #[test]
    fn round_trip() {
        let list = vec![
            link("A", "https://a.com"),
            Node::Folder { name: "F".into(), children: vec![
                link("B", "https://b.com"),
                Node::Folder { name: "G".into(), children: vec![link("C", "https://c.com")] },
                Node::Folder { name: "빈 폴더".into(), children: vec![] },
            ] },
            link("D", "https://d.com"),
        ];
        assert_eq!(parse(&to_text(&list)), list);
    }

    #[test]
    fn old_flat_format() {
        let list = parse("https://a.com\tA\nhttps://b.com\n# 주석\n\n");
        assert_eq!(list, vec![link("A", "https://a.com"), link("https://b.com", "https://b.com")]);
    }

    #[test]
    fn merge_dedup() {
        let mut dst = vec![link("A", "https://a.com"), Node::Folder { name: "F".into(), children: vec![link("B", "https://b.com")] }];
        let src = vec![
            link("A2", "https://a.com"),
            Node::Folder { name: "F".into(), children: vec![link("B", "https://b.com"), link("C", "https://c.com")] },
            Node::Folder { name: "N".into(), children: vec![link("D", "https://d.com")] },
        ];
        assert_eq!(merge(&mut dst, src), 2);
        assert_eq!(links(&dst), ["https://a.com", "https://b.com", "https://c.com", "https://d.com"]);
        remove_url(&mut dst, "https://c.com");
        assert!(!contains(&dst, "https://c.com"));
        assert!(contains(&dst, "https://d.com"));
    }
}

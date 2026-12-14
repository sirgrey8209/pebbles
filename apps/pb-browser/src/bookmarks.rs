//! 즐겨찾기: 한 줄에 `URL<TAB>제목`인 텍스트 파일 하나. 메모장으로 직접 고쳐도 된다.

use std::path::PathBuf;

#[derive(Clone)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
}

pub fn file() -> PathBuf {
    crate::data_dir().join("bookmarks.tsv")
}

pub fn load() -> Vec<Bookmark> {
    let Ok(text) = std::fs::read_to_string(file()) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let (url, title) = line.split_once('\t').unwrap_or((line, ""));
            let url = url.trim();
            if url.is_empty() || url.starts_with('#') {
                return None;
            }
            let title = title.trim();
            Some(Bookmark {
                url: url.to_string(),
                title: if title.is_empty() { url.to_string() } else { title.to_string() },
            })
        })
        .collect()
}

pub fn save(list: &[Bookmark]) -> std::io::Result<()> {
    let path = file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut out = String::new();
    for b in list {
        let clean = |s: &str| s.replace(['\t', '\r', '\n'], " ");
        out.push_str(&clean(&b.url));
        out.push('\t');
        out.push_str(&clean(&b.title));
        out.push('\n');
    }
    let tmp = path.with_extension("tsv.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(tmp, path)
}

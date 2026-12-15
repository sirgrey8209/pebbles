//! exe와 셸 확장 DLL이 함께 쓰는 "압축 풀기"를 붙일 확장자 목록

/// 탐색기 메뉴를 붙일 확장자 (소문자, 점 없이)
pub const EXTENSIONS: &[&str] = &[
    "zip", "zipx", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz", "tbz2", "xz", "txz", "zst", "tzst", "lzma", "tlz",
    "lz",
];

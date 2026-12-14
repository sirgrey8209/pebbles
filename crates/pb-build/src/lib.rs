//! pebbles 앱 공용 build.rs 도우미
//!
//! 각 앱의 build.rs에서 이렇게 부른다.
//! ```ignore
//! fn main() {
//!     pb_build::embed(pb_build::App { name: "pb-capture", icon: "../../assets/icons/pb-capture.ico", common_controls: false });
//! }
//! ```
//! - 아이콘(리소스 id 1)과 버전 정보: Windows SDK의 rc.exe를 직접 불러 .res를 만들고 링커에 넘긴다.
//!   rc.exe를 못 찾으면 경고만 내고 아이콘 없이 빌드한다(실행 시 기본 아이콘으로 대체).
//! - 공용 컨트롤 v6 매니페스트(선택): 주소창 안내 문구·테마처럼 comctl32 v6가 필요한 앱만 켠다.

use std::path::{Path, PathBuf};
use std::process::Command;

pub struct App<'a> {
    /// exe 이름(확장자 없이). 버전 정보의 FileDescription·OriginalFilename에 쓴다.
    pub name: &'a str,
    /// 앱 Cargo.toml 기준 .ico 경로
    pub icon: &'a str,
    /// 공용 컨트롤 v6 매니페스트를 넣을지
    pub common_controls: bool,
}

pub fn embed(app: App) {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", app.icon);
    println!("cargo:rerun-if-env-changed=RC");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if app.common_controls && msvc {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTDEPENDENCY:type='win32' \
             name='Microsoft.Windows.Common-Controls' version='6.0.0.0' \
             processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
    resources(&app);
}

fn find_rc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RC") {
        return Some(PathBuf::from(p));
    }
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    let pf = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let bin = pf.join(r"Windows Kits\10\bin");
    let mut kits: Vec<PathBuf> = std::fs::read_dir(&bin)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("10.")))
        .collect();
    // 10.0.22621.0 > 10.0.19041.0 — 숫자 단위로 비교
    kits.sort_by_key(|p| {
        p.file_name()
            .unwrap()
            .to_string_lossy()
            .split('.')
            .map(|s| s.parse::<u32>().unwrap_or(0))
            .collect::<Vec<_>>()
    });
    kits.iter().rev().map(|k| k.join(arch).join("rc.exe")).find(|p| p.exists())
}

fn resources(app: &App) {
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe를 못 찾아 아이콘 없이 빌드합니다 (RC 환경변수로 지정 가능)");
        return;
    };
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico = manifest_dir.join(Path::new(app.icon));
    let Ok(ico_abs) = std::fs::canonicalize(&ico) else {
        println!("cargo:warning=아이콘 파일이 없어 아이콘 없이 빌드합니다: {}", ico.display());
        return;
    };
    let ico_str = ico_abs.to_string_lossy().trim_start_matches(r"\\?\").replace('\\', "\\\\");
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut nums: Vec<u32> = ver.split(['.', '-']).filter_map(|s| s.parse().ok()).collect();
    nums.resize(4, 0);
    let vcomma = nums.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    let name = app.name;
    // 1 = 앱 아이콘 (앱 코드에서 MAKEINTRESOURCE(1)로 읽는다)
    let script = format!(
        r#"1 ICON "{ico_str}"
1 VERSIONINFO
FILEVERSION {vcomma}
PRODUCTVERSION {vcomma}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "041204B0"
    BEGIN
      VALUE "FileDescription", "{name}"
      VALUE "ProductName", "pebbles"
      VALUE "FileVersion", "{ver}"
      VALUE "ProductVersion", "{ver}"
      VALUE "OriginalFilename", "{name}.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0412, 1200
  END
END
"#
    );
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_file = out.join("app.rc");
    let res_file = out.join("app.res");
    std::fs::write(&rc_file, script).unwrap();
    let status = Command::new(&rc).args(["/nologo", "/fo"]).arg(&res_file).arg(&rc_file).status();
    match status {
        // MSVC 링커는 .res 파일을 입력으로 바로 받는다
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", res_file.display()),
        other => println!("cargo:warning=rc.exe 실패({other:?}) — 아이콘 없이 빌드합니다"),
    }
}

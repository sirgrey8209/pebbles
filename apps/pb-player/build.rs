//! 앱 아이콘·버전 정보를 exe에 넣고(crates/pb-build), vendor/libmpv-2.dll을 exe 옆으로 복사한다.
//! DLL은 용량이 커서 git에 넣지 않는다 — 받는 방법은 vendor/README.md.

use std::path::PathBuf;

const DLL: &str = "libmpv-2.dll";

fn main() {
    pb_build::embed(pb_build::App {
        name: "pb-player",
        icon: "../../assets/icons/pb-player.ico",
        common_controls: false,
    });
    copy_dll();
}

fn copy_dll() {
    let src = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("vendor").join(DLL);
    println!("cargo:rerun-if-changed={}", src.display());
    if !src.exists() {
        println!("cargo:warning=vendor/{DLL}이 없어요 — 빌드는 되지만 실행하려면 exe 옆에 {DLL}이 있어야 해요 (vendor/README.md)");
        return;
    }
    // OUT_DIR = target/<프로필>/build/pb-player-<해시>/out (옛 구조)
    //        또는 target/<프로필>/build/pb-player/<해시>/out (새 구조)
    // 어느 쪽이든 `build` 폴더의 바로 위가 exe가 생기는 폴더다.
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let Some(profile_dir) = out
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(|p| p.parent())
    else {
        println!("cargo:warning=exe 폴더를 찾지 못해 {DLL}을 복사하지 않았어요 (OUT_DIR={})", out.display());
        return;
    };
    let dst = profile_dir.join(DLL);
    let same = match (std::fs::metadata(&src), std::fs::metadata(&dst)) {
        (Ok(a), Ok(b)) => a.len() == b.len() && a.modified().ok() <= b.modified().ok(),
        _ => false,
    };
    if !same {
        if let Err(e) = std::fs::copy(&src, &dst) {
            println!("cargo:warning={DLL} 복사 실패: {e}");
        }
    }
}

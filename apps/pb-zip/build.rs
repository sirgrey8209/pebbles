//! 앱 아이콘·버전 정보와 공용 컨트롤 v6 매니페스트를 exe에 넣는다 (crates/pb-build).
//! 진행 막대·버튼 테마에 v6가 필요하다.

fn main() {
    // unrar(unrar_sys)의 난수 함수가 CryptGenRandom을 쓰는데 그 크레이트가 advapi32를 링크하지 않는다.
    // rustc-link-lib는 lib 타깃(셸 확장 DLL)에만 붙으므로 exe에 직접 넘긴다.
    println!("cargo:rustc-link-arg-bins=advapi32.lib");
    pb_build::embed(pb_build::App {
        name: "pb-zip",
        icon: "../../assets/icons/pb-zip.ico",
        common_controls: true,
    });
}

//! 앱 아이콘·버전 정보와 공용 컨트롤 v6 매니페스트를 exe에 넣는다 (crates/pb-build).
//! 매니페스트는 주소창 안내 문구·테마 적용에 필요하다. DPI 인식은 코드에서 SetProcessDpiAwarenessContext로 켠다.

fn main() {
    pb_build::embed(pb_build::App {
        name: "pb-browser",
        icon: "../../assets/icons/pb-browser.ico",
        common_controls: true,
    });
}

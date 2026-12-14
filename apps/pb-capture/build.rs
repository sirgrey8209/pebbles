//! 앱 아이콘과 버전 정보를 exe 리소스로 넣는다 (crates/pb-build).

fn main() {
    pb_build::embed(pb_build::App {
        name: "pb-capture",
        icon: "../../assets/icons/pb-capture.ico",
        common_controls: false,
    });
}

//! macOS 전용 모듈 (Windows 쪽 대응 파일은 각 파일 머리말에 적어 둠)
//!
//! `util`·`clipboard`·`audio`·`install`(crate 바로 아래)와 `editor::ipc`·`editor::video`·`editor::export`·`editor::mcp`의 capture도 이 폴더에 있지만,
//! Windows와 같은 이름으로 쓰이도록 각 위치에서 `#[path]`로 연결한다. 여기에는 macOS에만 있는 것만 둔다.

pub mod autostart;
pub mod av;
pub mod cg;
pub mod entry;
pub mod flow;
pub mod hotkey;
pub mod hotkey_ui;
pub mod overlay;
pub mod rec_ui;
pub mod recorder;
pub mod rt;
pub mod screen;
pub mod targets;
pub mod tray;

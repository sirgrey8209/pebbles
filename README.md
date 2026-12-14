# pebbles

개인용 경량 Windows 유틸리티 모음. 앱마다 exe 하나로 동작하고, 이름·아이콘·데이터 위치를 한 규칙으로 맞춘다.

| 앱 | 하는 일 | 위치 |
|---|---|---|
| `pb-capture` | 트레이 상주 화면 캡처·녹화 + 편집기 + MCP 서버 | `apps/pb-capture` |
| `pb-browser` | WebView2 기반 최소 브라우저 (탭 + 즐겨찾기) | `apps/pb-browser` |

## 구조

```
pebbles/
├─ Cargo.toml          # 워크스페이스: 멤버 목록 + 공통 release 설정
├─ Cargo.lock          # 모든 앱이 같이 쓰는 의존성 버전 기록
├─ .cargo/config.toml  # C 런타임 정적 링크 (VC++ 재배포 패키지 없이 실행)
├─ apps/               # 앱 하나 = 폴더 하나 = exe 하나
├─ crates/pb-build/    # 공용 build.rs 도우미: 아이콘·버전 정보·매니페스트를 exe에 넣는다
└─ assets/
   ├─ make_icon.py     # 아이콘 생성기 (돌멩이 + 붓 칠 바탕 + 흰 선 기호 + 메인 컬러)
   └─ icons/           # 생성된 pb-<앱>.ico
```

## 빌드

```
cargo build --release                 # 전체 → target\release\pb-*.exe
cargo build --release -p pb-capture   # 앱 하나만
```

빌드에는 Rust(MSVC)와 Windows SDK(rc.exe, 아이콘을 넣을 때)가 필요하다.

## 규칙

- **이름**: `pb-<기능>`. 패키지 이름 = exe 이름.
- **데이터**: `%LOCALAPPDATA%\pebbles\<기능>\` (설정·기록·로그).
- **설치**(설치 기능이 있는 앱): `%LOCALAPPDATA%\Programs\pebbles\pb-<기능>\`. 제거할 때 앱 폴더째 지우므로 앱끼리 폴더를 나눠 쓴다.
- **아이콘**: 모든 앱이 같은 돌 + 앱마다 바탕색·기호·메인 컬러. 새 앱은 `make_icon.py`의 `GLYPHS`·`APPS`에 더하고 `python assets/make_icon.py --build`.

# vendor — libmpv

pb-player는 실행할 때 exe 옆의 `libmpv-2.dll`을 불러 써요. 용량이 커서 git에는 넣지 않아요.
이 폴더에 `libmpv-2.dll`을 두면 빌드할 때 `target\<debug|release>\`로 자동 복사돼요 (build.rs).

## 받는 법

1. https://github.com/shinchiro/mpv-winbuild-cmake/releases 에서 `mpv-dev-x86_64-<날짜>-git-<해시>.7z`를 받아요.
   - `-v3`이 붙은 건 AVX2가 있는 CPU 전용이라 쓰지 않아요.
2. 압축을 풀어 `libmpv-2.dll`만 이 폴더에 복사해요. (`tar -xf <파일>.7z`로도 풀려요)

## 지금 쓰는 버전

- `mpv-dev-x86_64-20261210-git-afd386480c.7z`

## 설치

`target\release\pb-player.exe --register`를 실행하면 exe와 `libmpv-2.dll`을
`%LOCALAPPDATA%\Programs\pebbles\pb-player\`로 복사하고 영상 확장자에 등록해요 (src/register.rs).
제거는 설정 › 앱 목록에서 하거나 `--uninstall`로 해요.

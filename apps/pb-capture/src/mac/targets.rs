//! 클릭 대상 (Windows는 `src/targets.rs`): 창 · 모니터
//!
//! 오버레이를 띄울 때 한 번 화면의 창 목록을 찍어 둔다 (`CGWindowListCopyWindowInfo`, 앞에 있는 창부터).
//! - macOS에는 "클라이언트 영역"이 따로 없어 창 전체(제목 줄 포함)를 잡는다.
//! - Unity Game 뷰는 macOS에서 별도 창이 아니어서 아직 따로 잡지 않는다 (창 전체로 잡힘).

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

use super::cg::{self, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Window,
    Monitor,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Window => "창",
            Kind::Monitor => "모니터",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Target {
    pub title: String,
    pub owner: String,
    pub bounds: Rect,
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub rect: Rect,
    pub kind: Kind,
}

pub struct Targets {
    /// 앞에 있는 창부터
    pub windows: Vec<Target>,
    pub monitors: Vec<Rect>,
}

impl Targets {
    pub fn hit(&self, x: f64, y: f64) -> Option<Hit> {
        if let Some(w) = self.windows.iter().find(|w| w.bounds.contains(x, y)) {
            return Some(Hit { rect: w.bounds, kind: Kind::Window });
        }
        self.monitors.iter().find(|m| m.contains(x, y)).map(|&rect| Hit { rect, kind: Kind::Monitor })
    }
}

fn num(d: &NSDictionary<NSString, AnyObject>, key: &str) -> Option<f64> {
    let v = d.objectForKey(&NSString::from_str(key))?;
    v.downcast::<NSNumber>().ok().map(|n| n.doubleValue())
}

fn text(d: &NSDictionary<NSString, AnyObject>, key: &str) -> String {
    d.objectForKey(&NSString::from_str(key))
        .and_then(|v| v.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// 화면의 창 목록 (앞에서부터). 이 프로세스의 창은 뺀다.
pub fn windows() -> Vec<Target> {
    const ON_SCREEN_ONLY: u32 = 1;
    const EXCLUDE_DESKTOP: u32 = 16;
    let me = std::process::id() as f64;
    let raw = unsafe { cg::CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP, 0) };
    if raw.is_null() {
        return Vec::new();
    }
    // CFArray<CFDictionary>는 NSArray<NSDictionary>와 같은 객체 (toll-free bridge). 소유권을 넘겨받는다.
    let arr: Retained<NSArray<NSDictionary<NSString, AnyObject>>> =
        unsafe { Retained::from_raw(raw as *mut NSArray<NSDictionary<NSString, AnyObject>>) }.unwrap();
    let mut out = Vec::new();
    for d in arr.iter() {
        // 보통 창(0)과 떠 있는 패널(3)까지. 메뉴 막대·Dock·알림(24 이상)은 뺀다.
        let layer = num(&d, "kCGWindowLayer").unwrap_or(0.0);
        if !(0.0..=8.0).contains(&layer) {
            continue;
        }
        if num(&d, "kCGWindowOwnerPID") == Some(me) || num(&d, "kCGWindowAlpha").unwrap_or(1.0) <= 0.01 {
            continue;
        }
        let Some(b) = d
            .objectForKey(&NSString::from_str("kCGWindowBounds"))
            .and_then(|v| v.downcast::<NSDictionary>().ok())
        else {
            continue;
        };
        let b: Retained<NSDictionary<NSString, AnyObject>> = unsafe { Retained::cast_unchecked(b) };
        let r = Rect::new(
            num(&b, "X").unwrap_or(0.0),
            num(&b, "Y").unwrap_or(0.0),
            num(&b, "Width").unwrap_or(0.0),
            num(&b, "Height").unwrap_or(0.0),
        );
        if r.size.w < 8.0 || r.size.h < 8.0 {
            continue;
        }
        out.push(Target { title: text(&d, "kCGWindowName"), owner: text(&d, "kCGWindowOwnerName"), bounds: r });
    }
    out
}

pub fn snapshot() -> Targets {
    let monitors = cg::displays().into_iter().map(|d| unsafe { cg::CGDisplayBounds(d) }).collect();
    Targets { windows: windows(), monitors }
}

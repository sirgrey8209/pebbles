//! 아이콘. pb-capture 편집기(editor/icons.rs)와 같은 방식·크기·색으로 그린다 —
//! 글꼴·이미지 파일 없이 선과 다각형으로 직접 (어떤 DPI에서도 선명).

use egui::{Color32, Painter, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    /// 파일 목록
    Folder,
    /// 프레임 목록
    Film,
    /// 패널 접기 (왼쪽 화살표 두 개)
    Collapse,
}

/// `r` 안에 아이콘을 그린다 (좌표는 0..1 비율로 설계)
pub fn paint(p: &Painter, r: Rect, icon: Icon, c: Color32) {
    let m = |x: f32, y: f32| pos2(r.left() + x * r.width(), r.top() + y * r.height());
    let sw = (r.width() / 11.0).max(1.4);
    let st = Stroke::new(sw, c);
    let line = |pts: &[(f32, f32)]| {
        p.add(Shape::line(pts.iter().map(|&(x, y)| m(x, y)).collect(), st));
    };
    let closed = |pts: &[(f32, f32)]| {
        p.add(Shape::closed_line(pts.iter().map(|&(x, y)| m(x, y)).collect(), st));
    };
    let fill = |pts: &[(f32, f32)]| {
        p.add(Shape::convex_polygon(pts.iter().map(|&(x, y)| m(x, y)).collect(), c, Stroke::NONE));
    };
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        p.rect_stroke(Rect::from_min_max(m(x0, y0), m(x1, y1)), 1.0, st, StrokeKind::Middle);
    };
    match icon {
        Icon::Folder => {
            closed(&[(0.08, 0.2), (0.4, 0.2), (0.5, 0.32), (0.92, 0.32), (0.92, 0.84), (0.08, 0.84)]);
            line(&[(0.08, 0.44), (0.92, 0.44)]);
        }
        Icon::Film => {
            rect(0.06, 0.16, 0.94, 0.84);
            fill(&[(0.4, 0.32), (0.66, 0.5), (0.4, 0.68)]);
        }
        Icon::Collapse => {
            line(&[(0.5, 0.2), (0.2, 0.5), (0.5, 0.8)]);
            line(&[(0.8, 0.2), (0.5, 0.5), (0.8, 0.8)]);
        }
    }
}

const ICON: f32 = 18.0;
const H: f32 = 28.0;
const PAD: f32 = 5.0;
pub const ACCENT: Color32 = Color32::from_rgb(10, 132, 255);

/// 아이콘 버튼 (pb-capture와 같은 모양). `label`이 있으면 아이콘 오른쪽에 글자도 붙인다.
/// `selected`: 켜진 상태 (고른 탭)
pub fn button(ui: &mut Ui, icon: Icon, label: Option<&str>, selected: bool) -> Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = label.map(|t| ui.painter().layout_no_wrap(t.to_owned(), font, Color32::PLACEHOLDER));
    let w = PAD * 2.0 + ICON + galley.as_ref().map_or(0.0, |g| g.size().x + 5.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, H), Sense::click());
    if ui.is_rect_visible(rect) {
        let vis = ui.visuals();
        let hovered = resp.hovered();
        let bg = if selected {
            ACCENT.gamma_multiply(if hovered { 0.75 } else { 0.55 })
        } else if hovered {
            vis.widgets.hovered.weak_bg_fill
        } else {
            Color32::TRANSPARENT
        };
        let p = ui.painter();
        p.rect_filled(rect, 5.0, bg);
        if selected {
            p.rect_stroke(rect, 5.0, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
        }
        let fg = if selected {
            Color32::WHITE
        } else if hovered {
            vis.strong_text_color()
        } else {
            vis.text_color()
        };
        let ir = Rect::from_min_size(pos2(rect.left() + PAD, rect.center().y - ICON * 0.5), vec2(ICON, ICON));
        paint(p, ir, icon, fg);
        if let Some(g) = galley {
            let pos = pos2(ir.right() + 5.0, rect.center().y - g.size().y * 0.5);
            p.galley(pos, g, fg);
        }
    }
    resp
}

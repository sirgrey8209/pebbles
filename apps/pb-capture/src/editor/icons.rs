//! 툴바 아이콘. 글꼴·이미지 파일 없이 선과 다각형으로 직접 그린다 (용량 0, 어떤 DPI에서도 선명).

use egui::{Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Select,
    Arrow,
    Line,
    Ellipse,
    Rect,
    Text,
    Subtitle,
    Undo,
    Redo,
    Copy,
    Save,
    Folder,
    Play,
    Pause,
    First,
    Prev,
    Next,
    Last,
    Trash,
    Up,
    Down,
    Sound,
    Mute,
    Width,
    TextSize,
    Film,
    Image,
    Gif,
    Cancel,
    History,
    Capture,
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
    let bar = |x0: f32, y0: f32, x1: f32, y1: f32| {
        p.rect_filled(Rect::from_min_max(m(x0, y0), m(x1, y1)), 0.5, c);
    };
    match icon {
        Icon::Select => {
            closed(&[(0.26, 0.08), (0.26, 0.84), (0.44, 0.67), (0.58, 0.94), (0.69, 0.89), (0.55, 0.62), (0.8, 0.62)]);
        }
        Icon::Arrow => {
            line(&[(0.14, 0.86), (0.62, 0.38)]);
            fill(&[(0.88, 0.12), (0.76, 0.6), (0.4, 0.24)]);
        }
        Icon::Line => {
            line(&[(0.14, 0.86), (0.86, 0.14)]);
        }
        Icon::Ellipse => {
            p.add(Shape::ellipse_stroke(r.center(), vec2(r.width() * 0.42, r.height() * 0.34), st));
        }
        Icon::Rect => rect(0.1, 0.2, 0.9, 0.8),
        Icon::Text => {
            line(&[(0.16, 0.26), (0.16, 0.14), (0.84, 0.14), (0.84, 0.26)]);
            line(&[(0.5, 0.14), (0.5, 0.88)]);
            line(&[(0.36, 0.88), (0.64, 0.88)]);
        }
        Icon::Subtitle => {
            rect(0.06, 0.18, 0.94, 0.82);
            line(&[(0.24, 0.52), (0.76, 0.52)]);
            line(&[(0.34, 0.67), (0.66, 0.67)]);
        }
        Icon::Undo | Icon::Redo => {
            let flip = icon == Icon::Redo;
            let fx = |x: f32| if flip { 1.0 - x } else { x };
            // 아래 왼쪽에서 시작해 오른쪽으로 돌아 위로, 위쪽은 왼쪽을 가리키는 화살표
            let (cx, cy, rad) = (0.58, 0.55, 0.28);
            let mut pts = vec![m(fx(0.3), cy + rad)];
            for k in 0..=12 {
                let a = std::f32::consts::FRAC_PI_2 - std::f32::consts::PI * k as f32 / 12.0;
                pts.push(m(fx(cx + rad * a.cos()), cy + rad * a.sin()));
            }
            pts.push(m(fx(0.26), cy - rad));
            p.add(Shape::line(pts, st));
            fill(&[(fx(0.1), cy - rad), (fx(0.32), cy - rad - 0.17), (fx(0.32), cy - rad + 0.17)]);
        }
        Icon::Copy => {
            line(&[(0.32, 0.3), (0.32, 0.1), (0.9, 0.1), (0.9, 0.68), (0.68, 0.68)]);
            rect(0.1, 0.32, 0.68, 0.9);
        }
        Icon::Save => {
            closed(&[(0.12, 0.12), (0.72, 0.12), (0.88, 0.28), (0.88, 0.88), (0.12, 0.88)]);
            rect(0.3, 0.12, 0.64, 0.36);
            rect(0.28, 0.58, 0.72, 0.88);
        }
        Icon::Folder => {
            closed(&[(0.08, 0.2), (0.4, 0.2), (0.5, 0.32), (0.92, 0.32), (0.92, 0.84), (0.08, 0.84)]);
            line(&[(0.08, 0.44), (0.92, 0.44)]);
        }
        Icon::Play => fill(&[(0.26, 0.12), (0.88, 0.5), (0.26, 0.88)]),
        Icon::Pause => {
            bar(0.24, 0.16, 0.42, 0.84);
            bar(0.58, 0.16, 0.76, 0.84);
        }
        Icon::First => {
            bar(0.12, 0.18, 0.22, 0.82);
            fill(&[(0.24, 0.5), (0.56, 0.18), (0.56, 0.82)]);
            fill(&[(0.56, 0.5), (0.88, 0.18), (0.88, 0.82)]);
        }
        Icon::Last => {
            bar(0.78, 0.18, 0.88, 0.82);
            fill(&[(0.12, 0.18), (0.44, 0.5), (0.12, 0.82)]);
            fill(&[(0.44, 0.18), (0.76, 0.5), (0.44, 0.82)]);
        }
        Icon::Prev => {
            fill(&[(0.2, 0.5), (0.66, 0.16), (0.66, 0.84)]);
            bar(0.72, 0.16, 0.82, 0.84);
        }
        Icon::Next => {
            bar(0.18, 0.16, 0.28, 0.84);
            fill(&[(0.34, 0.16), (0.8, 0.5), (0.34, 0.84)]);
        }
        Icon::Trash => {
            line(&[(0.12, 0.24), (0.88, 0.24)]);
            line(&[(0.38, 0.24), (0.38, 0.12), (0.62, 0.12), (0.62, 0.24)]);
            line(&[(0.22, 0.24), (0.28, 0.9), (0.72, 0.9), (0.78, 0.24)]);
            line(&[(0.43, 0.4), (0.43, 0.76)]);
            line(&[(0.57, 0.4), (0.57, 0.76)]);
        }
        Icon::Up | Icon::Down => {
            let fy = |y: f32| if icon == Icon::Down { 1.0 - y } else { y };
            line(&[(0.5, fy(0.88)), (0.5, fy(0.2))]);
            line(&[(0.22, fy(0.46)), (0.5, fy(0.16)), (0.78, fy(0.46))]);
        }
        Icon::Sound | Icon::Mute => {
            fill(&[(0.08, 0.36), (0.28, 0.36), (0.28, 0.64), (0.08, 0.64)]);
            fill(&[(0.28, 0.36), (0.52, 0.14), (0.52, 0.86), (0.28, 0.64)]);
            if icon == Icon::Sound {
                for (rad, a) in [(0.16f32, 0.75f32), (0.3, 0.8)] {
                    let pts: Vec<Pos2> = (0..=8)
                        .map(|k| {
                            let t = -a + 2.0 * a * k as f32 / 8.0;
                            m(0.56 + rad * t.cos(), 0.5 + rad * t.sin())
                        })
                        .collect();
                    p.add(Shape::line(pts, st));
                }
            } else {
                line(&[(0.64, 0.34), (0.92, 0.66)]);
                line(&[(0.64, 0.66), (0.92, 0.34)]);
            }
        }
        Icon::Width => {
            for (k, y) in [0.22f32, 0.5, 0.8].into_iter().enumerate() {
                let h = 0.04 + 0.05 * k as f32;
                bar(0.1, y - h, 0.9, y + h);
            }
        }
        Icon::TextSize => {
            // 큰 T + 작은 T
            line(&[(0.06, 0.16), (0.6, 0.16)]);
            line(&[(0.33, 0.16), (0.33, 0.88)]);
            line(&[(0.58, 0.48), (0.94, 0.48)]);
            line(&[(0.76, 0.48), (0.76, 0.88)]);
        }
        Icon::Film => {
            rect(0.06, 0.16, 0.94, 0.84);
            fill(&[(0.4, 0.32), (0.66, 0.5), (0.4, 0.68)]);
        }
        Icon::Image => {
            rect(0.06, 0.16, 0.94, 0.84);
            line(&[(0.14, 0.76), (0.4, 0.44), (0.58, 0.64), (0.7, 0.52), (0.88, 0.76)]);
            p.circle_filled(m(0.7, 0.32), r.width() * 0.07, c);
        }
        Icon::Gif => {
            // 겹친 프레임 두 장
            line(&[(0.26, 0.28), (0.26, 0.12), (0.92, 0.12), (0.92, 0.62), (0.76, 0.62)]);
            rect(0.08, 0.3, 0.74, 0.86);
            fill(&[(0.32, 0.44), (0.54, 0.58), (0.32, 0.72)]);
        }
        Icon::History => {
            // 시계 + 거꾸로 도는 화살표
            let (cx, cy, rad) = (0.54, 0.54, 0.36);
            let pts: Vec<Pos2> = (0..=16)
                .map(|k| {
                    let a = -2.4 + 4.5 * k as f32 / 16.0;
                    m(cx + rad * a.cos(), cy + rad * a.sin())
                })
                .collect();
            p.add(Shape::line(pts, st));
            fill(&[(0.04, 0.3), (0.3, 0.22), (0.1, 0.5)]);
            line(&[(0.54, 0.32), (0.54, 0.56), (0.7, 0.66)]);
        }
        Icon::Capture => {
            // 네 모서리 괄호 + 가운데 십자 (영역 선택)
            line(&[(0.08, 0.32), (0.08, 0.08), (0.32, 0.08)]);
            line(&[(0.68, 0.08), (0.92, 0.08), (0.92, 0.32)]);
            line(&[(0.92, 0.68), (0.92, 0.92), (0.68, 0.92)]);
            line(&[(0.32, 0.92), (0.08, 0.92), (0.08, 0.68)]);
            line(&[(0.5, 0.34), (0.5, 0.66)]);
            line(&[(0.34, 0.5), (0.66, 0.5)]);
        }
        Icon::Cancel => {
            line(&[(0.2, 0.2), (0.8, 0.8)]);
            line(&[(0.2, 0.8), (0.8, 0.2)]);
        }
    }
}

const ICON: f32 = 18.0;
const H: f32 = 28.0;
const PAD: f32 = 5.0;
pub const ACCENT: Color32 = Color32::from_rgb(10, 132, 255);

/// 아이콘 버튼. `label`이 있으면 아이콘 오른쪽에 글자도 붙인다.
/// `selected`: 켜진 상태 (도구 선택 등), `enabled`: false면 흐리게 + 누를 수 없음
pub fn button(ui: &mut Ui, icon: Icon, label: Option<&str>, selected: bool, enabled: bool) -> Response {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let galley = label.map(|t| ui.painter().layout_no_wrap(t.to_owned(), font, Color32::PLACEHOLDER));
    let w = PAD * 2.0 + ICON + galley.as_ref().map_or(0.0, |g| g.size().x + 5.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, H), sense);
    if ui.is_rect_visible(rect) {
        let vis = ui.visuals();
        let hovered = enabled && resp.hovered();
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
        // 밝은/어두운 테마 모두에서 보이게 글자색을 기준으로 정한다
        let fg = if !enabled {
            vis.text_color().gamma_multiply(0.3)
        } else if selected {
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

/// 작은 아이콘 (슬라이더 앞 표시 등, 누를 수 없음)
pub fn glyph(ui: &mut Ui, icon: Icon, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let c = ui.visuals().weak_text_color();
    paint(ui.painter(), rect, icon, c);
    resp
}

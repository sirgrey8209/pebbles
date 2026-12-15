//! 표시 객체를 작은 스프라이트(객체 영역 크기의 RGBA)로 래스터화한다.
//!
//! 화면 표시와 내보내기가 같은 스프라이트를 쓰므로 보이는 그대로 복사·저장된다.
//! 객체를 옮기기만 하면 스프라이트를 다시 그리지 않고 위치만 바꾼다.

use std::sync::OnceLock;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use egui::{Color32, Pos2, Rect, Vec2, pos2, vec2};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PremultipliedColorU8, Stroke, Transform};

use super::doc::{Annot, Shape};

/// 이미지 픽셀 좌표의 프리멀티플라이드 RGBA 조각
pub struct Sprite {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

impl Sprite {
    pub fn rect(&self) -> Rect {
        Rect::from_min_size(pos2(self.x as f32, self.y as f32), vec2(self.w as f32, self.h as f32))
    }
}

/// 표시 텍스트용 글꼴 (맑은 고딕 Bold, 없으면 Regular)
#[cfg(windows)]
fn text_font() -> Option<&'static FontVec> {
    static FONT: OnceLock<Option<FontVec>> = OnceLock::new();
    FONT.get_or_init(|| {
        let dir = std::path::Path::new(&std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
        ["malgunbd.ttf", "malgun.ttf"]
            .iter()
            .find_map(|f| std::fs::read(dir.join(f)).ok())
            .and_then(|b| FontVec::try_from_vec(b).ok())
    })
    .as_ref()
}

/// 표시 텍스트용 글꼴 (macOS: Apple SD Gothic Neo Bold = 글꼴 모음의 6번, 없으면 0번 Regular)
#[cfg(not(windows))]
fn text_font() -> Option<&'static FontVec> {
    static FONT: OnceLock<Option<FontVec>> = OnceLock::new();
    FONT.get_or_init(|| {
        let bytes = std::fs::read("/System/Library/Fonts/AppleSDGothicNeo.ttc").ok()?;
        FontVec::try_from_vec_and_index(bytes.clone(), 6)
            .or_else(|_| FontVec::try_from_vec_and_index(bytes, 0))
            .ok()
    })
    .as_ref()
}

/// 화살표 머리 (끝점, 양 날개) — 화면 미리보기와 래스터가 같은 계산을 쓴다.
pub fn arrow_head(a: Pos2, b: Pos2, width: f32) -> (Pos2, Pos2, Pos2, Pos2) {
    let len = a.distance(b).max(1e-3);
    let dir = (b - a) / len;
    let perp = vec2(-dir.y, dir.x);
    let head_len = (width * 3.0 + 8.0).min(len * 0.6);
    let half_w = head_len * 0.45;
    let base = b - dir * head_len;
    // 축은 머리 안쪽까지만 그려서 뾰족한 끝이 뭉개지지 않게 한다
    let shaft_end = b - dir * head_len * 0.7;
    (shaft_end, b, base + perp * half_w, base - perp * half_w)
}

fn bounds(annot: &Annot) -> Option<Rect> {
    let pad = annot.width * 0.5 + 2.0;
    let r = match &annot.shape {
        Shape::Arrow { a, b } => {
            let (_, tip, l, r) = arrow_head(*a, *b, annot.width);
            Rect::from_points(&[*a, tip, l, r])
        }
        Shape::Line { a, b } | Shape::Ellipse { a, b } | Shape::Rect { a, b } => Rect::from_two_pos(*a, *b),
        Shape::Text { pos, text, size, bg } => {
            let (w, h) = measure_text(text, *size)?;
            let r = Rect::from_min_size(*pos, vec2(w, h));
            if *bg { r.expand(text_bg_pad(*size)) } else { r }
        }
    };
    Some(r.expand(pad))
}

/// 자막 배경 여백
pub fn text_bg_pad(size: f32) -> f32 {
    (size * 0.3).max(4.0)
}

pub fn measure_text(text: &str, size: f32) -> Option<(f32, f32)> {
    let font = text_font()?;
    let sf = font.as_scaled(PxScale::from(size));
    let line_h = sf.height() + sf.line_gap();
    let mut w: f32 = 0.0;
    let mut n = 0;
    for line in text.split('\n') {
        n += 1;
        let mut x = 0.0;
        let mut prev = None;
        for c in line.chars() {
            let g = sf.glyph_id(c);
            if let Some(p) = prev {
                x += sf.kern(p, g);
            }
            x += sf.h_advance(g);
            prev = Some(g);
        }
        w = w.max(x);
    }
    Some((w.max(1.0), line_h * n as f32))
}

fn paint_for(c: Color32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c.r(), c.g(), c.b(), c.a());
    p.anti_alias = true;
    p
}

/// premultiplied source-over
fn blend(dst: &mut PremultipliedColorU8, r: u8, g: u8, b: u8, a: u8) {
    let inv = 255 - a as u32;
    let mix = |s: u8, d: u8| (s as u32 + (d as u32 * inv + 127) / 255).min(255) as u8;
    let na = mix(a, dst.alpha());
    let (nr, ng, nb) = (mix(r, dst.red()), mix(g, dst.green()), mix(b, dst.blue()));
    if let Some(c) = PremultipliedColorU8::from_rgba(nr.min(na), ng.min(na), nb.min(na), na) {
        *dst = c;
    }
}

pub fn render(annot: &Annot) -> Option<Sprite> {
    if annot.is_degenerate() {
        return None;
    }
    let r = bounds(annot)?;
    let (x0, y0) = (r.min.x.floor() as i32, r.min.y.floor() as i32);
    let (x1, y1) = (r.max.x.ceil() as i32, r.max.y.ceil() as i32);
    let (w, h) = ((x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32);
    let mut pm = Pixmap::new(w, h)?;
    let tf = Transform::from_translate(-x0 as f32, -y0 as f32);
    let paint = paint_for(annot.color);
    let stroke = |join: LineJoin| Stroke {
        width: annot.width,
        line_cap: LineCap::Round,
        line_join: join,
        ..Default::default()
    };

    match &annot.shape {
        Shape::Line { a, b } => {
            let mut pb = PathBuilder::new();
            pb.move_to(a.x, a.y);
            pb.line_to(b.x, b.y);
            pm.stroke_path(&pb.finish()?, &paint, &stroke(LineJoin::Round), tf, None);
        }
        Shape::Arrow { a, b } => {
            let (shaft_end, tip, l, r) = arrow_head(*a, *b, annot.width);
            let mut pb = PathBuilder::new();
            pb.move_to(a.x, a.y);
            pb.line_to(shaft_end.x, shaft_end.y);
            pm.stroke_path(&pb.finish()?, &paint, &stroke(LineJoin::Round), tf, None);
            let mut hb = PathBuilder::new();
            hb.move_to(tip.x, tip.y);
            hb.line_to(l.x, l.y);
            hb.line_to(r.x, r.y);
            hb.close();
            pm.fill_path(&hb.finish()?, &paint, FillRule::Winding, tf, None);
        }
        Shape::Rect { a, b } => {
            let rr = Rect::from_two_pos(*a, *b);
            let path = PathBuilder::from_rect(tiny_skia::Rect::from_ltrb(rr.min.x, rr.min.y, rr.max.x, rr.max.y)?);
            pm.stroke_path(&path, &paint, &stroke(LineJoin::Miter), tf, None);
        }
        Shape::Ellipse { a, b } => {
            let rr = Rect::from_two_pos(*a, *b);
            let path = PathBuilder::from_oval(tiny_skia::Rect::from_ltrb(rr.min.x, rr.min.y, rr.max.x, rr.max.y)?)?;
            pm.stroke_path(&path, &paint, &stroke(LineJoin::Round), tf, None);
        }
        Shape::Text { pos, text, size, bg } => {
            if *bg {
                let (tw, th) = measure_text(text, *size)?;
                let pad = text_bg_pad(*size);
                let r = tiny_skia::Rect::from_xywh(pos.x - pad, pos.y - pad * 0.6, tw + pad * 2.0, th + pad * 1.2)?;
                let mut bgp = Paint::default();
                bgp.set_color_rgba8(0, 0, 0, 170);
                bgp.anti_alias = true;
                pm.fill_rect(r, &bgp, tf, None);
            }
            let font = text_font()?;
            let sf = font.as_scaled(PxScale::from(*size));
            let line_h = sf.height() + sf.line_gap();
            let c = annot.color;
            let pixels = pm.pixels_mut();
            for (li, line) in text.split('\n').enumerate() {
                let baseline = pos.y + sf.ascent() + line_h * li as f32 - y0 as f32;
                let mut x = pos.x - x0 as f32;
                let mut prev = None;
                for ch in line.chars() {
                    let gid = sf.glyph_id(ch);
                    if let Some(p) = prev {
                        x += sf.kern(p, gid);
                    }
                    let glyph = gid.with_scale_and_position(sf.scale(), point(x, baseline));
                    x += sf.h_advance(gid);
                    prev = Some(gid);
                    if let Some(og) = font.outline_glyph(glyph) {
                        let bb = og.px_bounds();
                        og.draw(|gx, gy, cov| {
                            let px = bb.min.x as i32 + gx as i32;
                            let py = bb.min.y as i32 + gy as i32;
                            if px < 0 || py < 0 || px >= w as i32 || py >= h as i32 {
                                return;
                            }
                            let a = (cov.clamp(0.0, 1.0) * c.a() as f32) as u32;
                            let pre = |v: u8| ((v as u32 * a + 127) / 255) as u8;
                            blend(&mut pixels[(py as u32 * w + px as u32) as usize], pre(c.r()), pre(c.g()), pre(c.b()), a as u8);
                        });
                    }
                }
            }
        }
    }

    Some(Sprite {
        x: x0,
        y: y0,
        w,
        h,
        rgba: pm.take(),
    })
}

/// 원본(BGRA)에 스프라이트들을 순서대로 합성해 새 BGRA 버퍼를 만든다.
pub fn composite(base: &[u32], w: u32, h: u32, sprites: &[(&Sprite, Vec2)]) -> Vec<u32> {
    let mut out = base.to_vec();
    for (s, off) in sprites {
        let sx0 = s.x + off.x.round() as i32;
        let sy0 = s.y + off.y.round() as i32;
        for row in 0..s.h as i32 {
            let y = sy0 + row;
            if y < 0 || y >= h as i32 {
                continue;
            }
            for col in 0..s.w as i32 {
                let x = sx0 + col;
                if x < 0 || x >= w as i32 {
                    continue;
                }
                let i = ((row as u32 * s.w + col as u32) * 4) as usize;
                let (r, g, b, a) = (s.rgba[i] as u32, s.rgba[i + 1] as u32, s.rgba[i + 2] as u32, s.rgba[i + 3] as u32);
                if a == 0 {
                    continue;
                }
                let d = &mut out[(y as u32 * w + x as u32) as usize];
                let inv = 255 - a;
                let ch = |src: u32, shift: u32| (src + (((*d >> shift) & 0xFF) * inv + 127) / 255).min(255);
                *d = 0xFF00_0000 | (ch(r, 16) << 16) | (ch(g, 8) << 8) | ch(b, 0);
            }
        }
    }
    out
}

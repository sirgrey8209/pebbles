//! 편집 문서 모델
//!
//! 기획(§5.3): 편집 대상은 항상 "프레임 묶음"이고 이미지는 프레임 1장짜리다.
//! 표시 객체는 보이는 프레임 묶음(frames)을 가진다. 여러 프레임을 골라 그리면 고른 프레임 전부에 붙는다.
//! 이미지는 항상 0번 프레임 하나.
//! 녹화는 프레임 편집(삭제·순서 이동·속도·크기)도 실행 취소 기록에 함께 남긴다.
//! 표시 객체의 표시 구간은 원본 프레임 번호 기준이라, 프레임을 지우거나 옮겨도 붙어 있던 프레임을 따라간다.
//! 좌표는 모두 이미지 픽셀 기준.

use egui::{Color32, Pos2, Rect, Vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Arrow,
    Line,
    Ellipse,
    Rect,
    Text,
    /// 배경 있는 텍스트를 화면 아래 가운데에 놓는다
    Subtitle,
}

impl Tool {
    pub const ALL: [Tool; 7] = [
        Tool::Select,
        Tool::Arrow,
        Tool::Line,
        Tool::Ellipse,
        Tool::Rect,
        Tool::Text,
        Tool::Subtitle,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Select => "선택",
            Tool::Arrow => "화살표",
            Tool::Line => "선",
            Tool::Ellipse => "원",
            Tool::Rect => "박스",
            Tool::Text => "텍스트",
            Tool::Subtitle => "자막",
        }
    }

    pub fn key(self) -> egui::Key {
        match self {
            Tool::Select => egui::Key::V,
            Tool::Arrow => egui::Key::A,
            Tool::Line => egui::Key::L,
            Tool::Ellipse => egui::Key::E,
            Tool::Rect => egui::Key::R,
            Tool::Text => egui::Key::T,
            Tool::Subtitle => egui::Key::S,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Arrow { a: Pos2, b: Pos2 },
    Line { a: Pos2, b: Pos2 },
    /// 외접 사각형의 두 꼭짓점
    Ellipse { a: Pos2, b: Pos2 },
    Rect { a: Pos2, b: Pos2 },
    /// pos = 텍스트 상자 왼쪽 위. bg = 반투명 검은 배경 (자막)
    Text { pos: Pos2, text: String, size: f32, bg: bool },
}

/// 표시 객체가 보이는 원본 프레임들. 정렬되고 겹치지 않는 포함 구간 목록.
/// 여러 프레임을 골라 그리면 떨어진 프레임에도 한 번에 붙는다.
#[derive(Clone, Debug, PartialEq)]
pub struct Frames(Vec<(usize, usize)>);

impl Frames {
    pub fn one(f: usize) -> Self {
        Frames(vec![(f, f)])
    }

    pub fn range(a: usize, b: usize) -> Self {
        Frames(vec![(a.min(b), a.max(b))])
    }

    pub fn from_iter(it: impl IntoIterator<Item = usize>) -> Self {
        let mut v: Vec<usize> = it.into_iter().collect();
        v.sort_unstable();
        v.dedup();
        let mut out: Vec<(usize, usize)> = Vec::new();
        for f in v {
            match out.last_mut() {
                Some(r) if r.1 + 1 == f => r.1 = f,
                _ => out.push((f, f)),
            }
        }
        Frames(out)
    }

    pub fn contains(&self, f: usize) -> bool {
        // 구간 수가 적어서 이분 탐색으로 충분
        match self.0.binary_search_by(|r| {
            if r.1 < f {
                std::cmp::Ordering::Less
            } else if r.0 > f {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        }) {
            Ok(_) => true,
            Err(_) => false,
        }
    }

    pub fn first(&self) -> Option<usize> {
        self.0.first().map(|r| r.0)
    }

    pub fn last(&self) -> Option<usize> {
        self.0.last().map(|r| r.1)
    }

    pub fn ranges(&self) -> &[(usize, usize)] {
        &self.0
    }

    pub fn from_ranges(v: Vec<(usize, usize)>) -> Self {
        let mut f = Frames(v);
        f.normalize();
        f
    }

    /// 프레임 수
    pub fn count(&self) -> usize {
        self.0.iter().map(|r| r.1 - r.0 + 1).sum()
    }

    fn normalize(&mut self) {
        self.0.retain(|r| r.0 <= r.1);
        self.0.sort_unstable();
        let mut out: Vec<(usize, usize)> = Vec::with_capacity(self.0.len());
        for r in self.0.drain(..) {
            match out.last_mut() {
                Some(l) if r.0 <= l.1 + 1 => l.1 = l.1.max(r.1),
                _ => out.push(r),
            }
        }
        self.0 = out;
    }

    /// 시작을 f로: f보다 앞은 빼고, f가 처음보다 앞이면 그 사이를 채운다
    pub fn set_start(&mut self, f: usize) {
        match self.first() {
            Some(first) if f <= self.last().unwrap_or(f) => {
                for r in &mut self.0 {
                    r.0 = r.0.max(f);
                }
                if f < first {
                    self.0.push((f, first));
                }
                self.normalize();
            }
            _ => *self = Frames::one(f),
        }
    }

    /// 끝을 f로: f보다 뒤는 빼고, f가 마지막보다 뒤면 그 사이를 채운다
    pub fn set_end(&mut self, f: usize) {
        match self.last() {
            Some(last) if f >= self.first().unwrap_or(f) => {
                for r in &mut self.0 {
                    r.1 = r.1.min(f);
                }
                if f > last {
                    self.0.push((last, f));
                }
                self.normalize();
            }
            _ => *self = Frames::one(f),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Annot {
    pub id: u64,
    pub shape: Shape,
    pub color: Color32,
    pub width: f32,
    /// 보이는 원본 프레임
    pub frames: Frames,
}

impl Annot {
    pub fn visible_at(&self, f: usize) -> bool {
        self.frames.contains(f)
    }

    pub fn anchor(&self) -> Pos2 {
        match &self.shape {
            Shape::Arrow { a, .. } | Shape::Line { a, .. } | Shape::Ellipse { a, .. } | Shape::Rect { a, .. } => *a,
            Shape::Text { pos, .. } => *pos,
        }
    }

    pub fn translate(&mut self, d: Vec2) {
        match &mut self.shape {
            Shape::Arrow { a, b } | Shape::Line { a, b } | Shape::Ellipse { a, b } | Shape::Rect { a, b } => {
                *a += d;
                *b += d;
            }
            Shape::Text { pos, .. } => *pos += d,
        }
    }

    /// 위치를 뺀 모양·스타일이 같으면 같은 그림 → 래스터 캐시 재사용 판단용
    pub fn same_look(&self, other: &Annot) -> bool {
        if self.color != other.color || self.width != other.width {
            return false;
        }
        let mut a = self.shape.clone();
        let mut b = other.shape.clone();
        let (da, db) = (self.anchor().to_vec2(), other.anchor().to_vec2());
        translate_shape(&mut a, -da);
        translate_shape(&mut b, -db);
        a == b
    }

    pub fn is_degenerate(&self) -> bool {
        match &self.shape {
            Shape::Arrow { a, b } | Shape::Line { a, b } => a.distance(*b) < 2.0,
            Shape::Ellipse { a, b } | Shape::Rect { a, b } => (a.x - b.x).abs() < 2.0 || (a.y - b.y).abs() < 2.0,
            Shape::Text { text, .. } => text.trim().is_empty(),
        }
    }

    /// 점 p가 이 객체를 가리키는지. `text_rect`는 래스터 결과의 텍스트 영역.
    pub fn hit(&self, p: Pos2, tol: f32, text_rect: Option<Rect>) -> bool {
        let t = tol + self.width * 0.5;
        match &self.shape {
            Shape::Arrow { a, b } | Shape::Line { a, b } => dist_to_segment(p, *a, *b) <= t,
            Shape::Rect { a, b } => {
                let r = Rect::from_two_pos(*a, *b);
                let outer = r.expand(t);
                let inner = r.shrink(t);
                outer.contains(p) && !(inner.is_positive() && inner.contains(p))
            }
            Shape::Ellipse { a, b } => {
                let r = Rect::from_two_pos(*a, *b);
                let c = r.center();
                let (rx, ry) = (r.width() * 0.5, r.height() * 0.5);
                if rx < 1.0 || ry < 1.0 {
                    return false;
                }
                // 정규화 거리로 근사: |(dx/rx)^2+(dy/ry)^2 - 1| * 짧은 반지름
                let d = ((p.x - c.x) / rx).powi(2) + ((p.y - c.y) / ry).powi(2);
                (d.sqrt() - 1.0).abs() * rx.min(ry) <= t
            }
            Shape::Text { .. } => text_rect.is_some_and(|r| r.expand(tol).contains(p)),
        }
    }
}

pub fn translate_shape(s: &mut Shape, d: Vec2) {
    match s {
        Shape::Arrow { a, b } | Shape::Line { a, b } | Shape::Ellipse { a, b } | Shape::Rect { a, b } => {
            *a += d;
            *b += d;
        }
        Shape::Text { pos, .. } => *pos += d,
    }
}

fn dist_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    if len2 < 1e-6 {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

/// 녹화 편집 상태
///
/// 결과물은 `seq` 순서대로 프레임을 이어 붙인 것이다. 삭제·앞뒤 자르기는 `seq`에서 빼는 것이고,
/// 프레임 이동은 `seq` 안에서 순서를 바꾸는 것이다. 각 프레임은 원래 표시 시간을 그대로 가진다.
#[derive(Clone, Debug, PartialEq)]
pub struct Edits {
    /// 원본 프레임 번호의 출력 순서
    pub seq: Vec<usize>,
    pub speed: f32,
    /// 출력 크기 배율 (1.0 이하)
    pub scale: f32,
}

impl Edits {
    pub fn new(n: usize) -> Self {
        Edits {
            seq: (0..n).collect(),
            speed: 1.0,
            scale: 1.0,
        }
    }
}

#[derive(Clone)]
struct Snap {
    annots: Vec<Annot>,
    edits: Edits,
}

/// 표시 객체 목록 + 타임라인 편집 + 실행 취소 기록
pub struct Doc {
    pub annots: Vec<Annot>,
    pub edits: Edits,
    next_id: u64,
    history: Vec<Snap>,
    hist_pos: usize,
    /// 바뀔 때마다 증가 (히스토리 파일에 저장할지 판단)
    pub version: u64,
}

impl Doc {
    pub fn new(frames: usize) -> Self {
        let edits = Edits::new(frames);
        Doc {
            annots: Vec::new(),
            edits: edits.clone(),
            next_id: 1,
            history: vec![Snap {
                annots: Vec::new(),
                edits,
            }],
            hist_pos: 0,
            version: 0,
        }
    }

    /// 저장해 둔 상태로 시작 (실행 취소 기록은 여기서부터)
    pub fn with_state(annots: Vec<Annot>, edits: Edits) -> Self {
        let next_id = annots.iter().map(|a| a.id).max().unwrap_or(0) + 1;
        Doc {
            history: vec![Snap {
                annots: annots.clone(),
                edits: edits.clone(),
            }],
            annots,
            edits,
            next_id,
            hist_pos: 0,
            version: 0,
        }
    }

    /// 프레임 목록을 다 읽은 뒤 저장해 둔 프레임 편집을 적용 (범위를 넘는 번호는 버림)
    pub fn set_edits_base(&mut self, mut e: Edits, n: usize) {
        e.seq.retain(|&i| i < n);
        if e.seq.is_empty() {
            e.seq = (0..n).collect();
        }
        self.edits = e.clone();
        for h in &mut self.history {
            h.edits = e.clone();
        }
    }

    /// 녹화 프레임 수를 나중에 알게 됐을 때 (목록 읽기가 끝난 뒤)
    pub fn set_frame_count(&mut self, n: usize) {
        let e = Edits::new(n);
        self.edits = e.clone();
        for h in &mut self.history {
            h.edits = e.clone();
        }
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// 변경을 확정하고 기록에 남긴다.
    pub fn commit(&mut self) {
        self.history.truncate(self.hist_pos + 1);
        self.history.push(Snap {
            annots: self.annots.clone(),
            edits: self.edits.clone(),
        });
        self.hist_pos = self.history.len() - 1;
        self.version += 1;
    }

    fn restore(&mut self) {
        let s = &self.history[self.hist_pos];
        self.annots = s.annots.clone();
        self.edits = s.edits.clone();
        self.version += 1;
    }

    pub fn undo(&mut self) -> bool {
        if self.hist_pos == 0 {
            return false;
        }
        self.hist_pos -= 1;
        self.restore();
        true
    }

    pub fn can_undo(&self) -> bool {
        self.hist_pos > 0
    }

    pub fn can_redo(&self) -> bool {
        self.hist_pos + 1 < self.history.len()
    }

    pub fn redo(&mut self) -> bool {
        if self.hist_pos + 1 >= self.history.len() {
            return false;
        }
        self.hist_pos += 1;
        self.restore();
        true
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Annot> {
        self.annots.iter_mut().find(|a| a.id == id)
    }

    pub fn get(&self, id: u64) -> Option<&Annot> {
        self.annots.iter().find(|a| a.id == id)
    }

    pub fn remove(&mut self, id: u64) -> Option<Annot> {
        let i = self.annots.iter().position(|a| a.id == id)?;
        Some(self.annots.remove(i))
    }
}

#[cfg(test)]
mod tests {
    use super::Frames;

    #[test]
    fn frames_from_iter_merges() {
        let f = Frames::from_iter([7, 3, 4, 5, 10, 4]);
        assert_eq!(f.0, vec![(3, 5), (7, 7), (10, 10)]);
        assert!(f.contains(4) && f.contains(7) && f.contains(10));
        assert!(!f.contains(6) && !f.contains(2) && !f.contains(11));
        assert_eq!(f.count(), 5);
    }

    #[test]
    fn frames_set_start_end() {
        let mut f = Frames::from_iter([3, 4, 5, 10]);
        f.set_start(4);
        assert_eq!(f.0, vec![(4, 5), (10, 10)]);
        f.set_start(1);
        assert_eq!(f.0, vec![(1, 5), (10, 10)]);
        f.set_end(12);
        assert_eq!(f.0, vec![(1, 5), (10, 12)]);
        f.set_end(4);
        assert_eq!(f.0, vec![(1, 4)]);
        f.set_start(20);
        assert_eq!(f.0, vec![(20, 20)]);
        f.set_end(2);
        assert_eq!(f.0, vec![(2, 2)]);
    }
}

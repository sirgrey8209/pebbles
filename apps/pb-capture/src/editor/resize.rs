//! 그림 줄이기 (BGRA). 썸네일·내보내기·MCP가 함께 쓴다. 플랫폼과 무관하다.

/// 면적 평균 축소 (BGRA). 같은 크기면 그대로 복사.
pub fn resize(src: &[u32], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u32> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    // 각 출력 칸이 덮는 원본 칸과 비율
    fn weights(s: u32, d: u32) -> Vec<(usize, Vec<f32>)> {
        let ratio = s as f64 / d as f64;
        (0..d)
            .map(|o| {
                let a = o as f64 * ratio;
                let b = ((o + 1) as f64 * ratio).min(s as f64);
                let first = a.floor() as usize;
                let last = (b.ceil() as usize).min(s as usize).max(first + 1);
                let ws: Vec<f32> = (first..last)
                    .map(|k| ((b.min(k as f64 + 1.0) - a.max(k as f64)).max(0.0) / (b - a)) as f32)
                    .collect();
                (first, ws)
            })
            .collect()
    }
    let (sw_, sh_, dw_, dh_) = (sw as usize, sh as usize, dw as usize, dh as usize);
    let wx = weights(sw, dw);
    let wy = weights(sh, dh);
    // 가로 먼저 → [sh][dw][3]
    let mut tmp = vec![0f32; sh_ * dw_ * 3];
    for y in 0..sh_ {
        let row = &src[y * sw_..(y + 1) * sw_];
        for (x, (first, ws)) in wx.iter().enumerate() {
            let (mut r, mut g, mut b) = (0f32, 0f32, 0f32);
            for (k, w) in ws.iter().enumerate() {
                let p = row[first + k];
                r += ((p >> 16) & 0xFF) as f32 * w;
                g += ((p >> 8) & 0xFF) as f32 * w;
                b += (p & 0xFF) as f32 * w;
            }
            let o = (y * dw_ + x) * 3;
            tmp[o] = r;
            tmp[o + 1] = g;
            tmp[o + 2] = b;
        }
    }
    let mut out = vec![0u32; dw_ * dh_];
    for (y, (first, ws)) in wy.iter().enumerate() {
        for x in 0..dw_ {
            let (mut r, mut g, mut b) = (0f32, 0f32, 0f32);
            for (k, w) in ws.iter().enumerate() {
                let o = ((first + k) * dw_ + x) * 3;
                r += tmp[o] * w;
                g += tmp[o + 1] * w;
                b += tmp[o + 2] * w;
            }
            let c = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
            out[y * dw_ + x] = 0xFF00_0000 | (c(r) << 16) | (c(g) << 8) | c(b);
        }
    }
    out
}

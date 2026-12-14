"""pebbles 앱 아이콘 생성기.

디자인: 모든 앱이 같은 돌멩이(모양·색·질감) → 그 위에 앱마다 다른 색을 붓으로 거칠게 칠한 바탕
→ 흰 선 기호 + 앱의 메인 컬러 하나.
작은 크기(16~24px)는 질감을 빼고 칠을 넓혀서, 기호를 픽셀 격자에 맞춰 따로 그린다.
새 앱을 넣으려면 GLYPHS에 기호 함수, APPS에 (바탕색, 메인 컬러)를 더하고 --build.
필요: Python 3 + numpy, Pillow, scipy

실행:
  python assets/make_icon.py --build     → 확정 아이콘    assets/icons/pb-<앱>.ico, pb-<앱>-256.png
  python assets/make_icon.py --big       → 256px 2배 확대  assets/out/icon-big.png
  python assets/make_icon.py --stone     → 돌 재질 후보   assets/out/icon-stone.png
  python assets/make_icon.py --colors    → 캡처 바탕색 후보 assets/out/icon-colors.png
  python assets/make_icon.py --family    → 앱 가족 미리보기 assets/out/icon-family.png
"""
import math
import os
import sys

import numpy as np
from PIL import Image, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, 'out')
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
SS = 8  # 슈퍼샘플링 배율
NOISE_RES = 512  # 노이즈는 이 해상도에서 만들어 늘린다 → 크기가 달라도 같은 무늬


def hex_rgb(h):
    h = h.lstrip('#')
    return np.array([int(h[i:i + 2], 16) for i in (0, 2, 4)], np.float32)


# ── 노이즈 ──────────────────────────────────────────────
_noise_cache = {}


def noise(n, sigma, seed, aniso=(1.0, 1.0), angle=0.0):
    """n×n, 평균 0·표준편차 1 근처. sigma는 NOISE_RES 기준 픽셀, aniso=(x배, y배)로 결 방향,
    angle: 결을 시계 반대 방향으로 돌리는 각도(도)"""
    key = (n, sigma, seed, aniso, angle)
    if key in _noise_cache:
        return _noise_cache[key]
    from scipy.ndimage import gaussian_filter
    rng = np.random.default_rng(seed)
    big = NOISE_RES * 3 // 2 if angle else NOISE_RES  # 돌리면 모서리가 비므로 크게 만들어 가운데를 자른다
    a = rng.standard_normal((big, big)).astype(np.float32)
    a = gaussian_filter(a, (sigma * aniso[1], sigma * aniso[0]), mode='wrap')
    a /= a.std() + 1e-6
    im = Image.fromarray(a, 'F')
    if angle:
        im = im.rotate(angle, Image.BICUBIC)
        o = (big - NOISE_RES) // 2
        im = im.crop((o, o, o + NOISE_RES, o + NOISE_RES))
    out = np.asarray(im.resize((n, n), Image.BICUBIC))
    _noise_cache[key] = out
    return out


def smoothstep(e0, e1, x):
    t = np.clip((x - e0) / (e1 - e0), 0, 1)
    return t * t * (3 - 2 * t)


# ── 돌 ──────────────────────────────────────────────────
# 'smooth' 모양. 2026-12-14 캔버스를 최대한 채우도록 키움 (a 0.47→0.483, b 0.42→0.476):
# 256px 기준 여백 좌·우 약 1~1.5px, 위 약 3px, 아래 약 6px(그림자 자리)
SHAPE = dict(a=0.483, b=0.476, p=2.6, wobble=[(2, 0.025, 0.6), (3, 0.018, 1.9)], tilt=-6, cx=0.006, cy=-0.009)

STONE = ('#B3AFA6', '#615D56')  # 모든 앱 공통 (밝은 쪽, 어두운 쪽)

# 재질 강도 후보: bump=표면 요철, mottle=얼룩, speck=반점, pit=패인 자국
TEXTURES = {
    'rough': dict(bump=0.006, mottle=0.12, speck=0.8, pit=0.5),
    'rougher': dict(bump=0.011, mottle=0.16, speck=1.1, pit=0.9),
}


def pebble_depth(n, scale=1.0):
    s = SHAPE
    y, x = np.mgrid[0:n, 0:n].astype(np.float32)
    c = (n - 1) / 2
    t = math.radians(s['tilt'])
    # cx, cy: 돌 중심 이동(캔버스 비율). 기울기·울퉁불퉁함 때문에 한쪽으로 쏠린 여백을 맞춘다
    dx, dy = (x - c) / n - s.get('cx', 0.0), (y - c) / n - s.get('cy', 0.0)
    u = dx * math.cos(t) + dy * math.sin(t)
    v = -dx * math.sin(t) + dy * math.cos(t)
    th = np.arctan2(v, u)
    p = s['p']
    rr = (np.abs(np.cos(th) / s['a']) ** p + np.abs(np.sin(th) / s['b']) ** p) ** (-1 / p) * scale
    for k, amp, ph in s['wobble']:
        rr = rr * (1 + amp * np.cos(k * th + ph))
    return np.sqrt(u * u + v * v) / rr


def stone_layer(n, size, depth, tex):
    """음영·질감을 넣은 돌 RGB(n×n×3)와 빛 세기(0~1)"""
    light, dark = hex_rgb(STONE[0]), hex_rgb(STONE[1])
    y, x = np.mgrid[0:n, 0:n].astype(np.float32) / n
    t = np.clip((x + y) / 2 * 1.1 - 0.02, 0, 1)
    detail = size >= 48
    # 높이: 볼록한 돔 + 요철
    dome = np.sqrt(np.clip(1 - np.minimum(depth, 1) ** 2, 0, 1)) * 0.18
    h = dome
    if detail:
        h = h + tex['bump'] * (0.65 * noise(n, 9, 11) + 0.35 * noise(n, 3, 12))
        # 패인 자국: 작은 점들이 살짝 꺼진다
        pits = np.clip(noise(n, 1.2, 13) - 2.0, 0, None)
        h = h - 0.012 * tex['pit'] * pits
    gy, gx = np.gradient(h, 1.0 / n)
    nx, ny, nz = -gx, -gy, np.ones_like(h)
    norm = np.sqrt(nx * nx + ny * ny + nz * nz)
    L = np.array([-0.55, -0.65, 0.53])
    L = L / np.linalg.norm(L)
    lit = np.clip((nx * L[0] + ny * L[1] + nz * L[2]) / norm, 0, 1)
    lit = lit / max(1e-6, float(L[2]))  # 평평한 곳 = 1
    rgb = light * (1 - t[..., None]) + dark * t[..., None]
    if detail:
        mott = noise(n, 18, 21) * 0.6 + noise(n, 5, 22) * 0.4
        rgb = rgb * (1 + tex['mottle'] * 0.5 * mott[..., None])
        f = noise(n, 0.7, 23)
        dark_sp = smoothstep(1.9, 2.6, f) * tex['speck']
        light_sp = smoothstep(2.0, 2.8, -f) * tex['speck']
        rgb = rgb * (1 - 0.30 * dark_sp[..., None]) + (255 - rgb) * 0.25 * light_sp[..., None]
    # 가장자리로 갈수록 살짝 어둡게 (빛과 별개로 둘레를 잡아 준다)
    edge = smoothstep(0.80, 1.0, depth)[..., None]
    rgb = rgb * (0.55 + 0.45 * lit[..., None]) * (1 - 0.15 * edge)
    return np.clip(rgb, 0, 255), lit


# ── 붓 칠 ───────────────────────────────────────────────
# 사선 붓질 세 번을 지그재그로 겹친다 (마커로 쓱쓱 칠한 느낌, 살짝 덜 칠해진 곳이 남는다)
# (중심 v, 반폭, 시작 u, 끝 u, 진하기, 오른쪽에서 시작) — 붓질 좌표계(STROKE_TILT만큼 기울인 축), 캔버스 비율
STROKES = [
    (-0.200, 0.106, -0.30, 0.32, 0.90, False),
    (0.000, 0.116, -0.35, 0.34, 0.96, True),
    (0.200, 0.110, -0.32, 0.31, 0.97, False),
]
STROKE_TILT = -18  # 음수 = 오른쪽 위로 올라감
# 돌은 그대로 두고 붓 칠·기호만 키우는 배율 (1.0 = 처음 확정 크기). 작은 크기 전용 기호 표는 따로 맞춘다.
PAINT_SCALE = 1.42  # 2026-12-14: 돌을 키운 뒤 기호가 칠 밖으로 나가지 않는 최대치
GLYPH_SCALE = 1.55
BRUSH = dict(
    streak=0.30,   # 붓털 결 명암 (불투명도)
    dry=1.0,       # 마른 붓 갈라짐 세기
    soft=0.010,    # 가장자리 부드러움
)


def paint_alpha(n, size, depth):
    """붓 칠 불투명도(0~1)와 색 명암용 붓털 결"""
    y, x = np.mgrid[0:n, 0:n].astype(np.float32)
    c = (n - 1) / 2
    t = math.radians(STROKE_TILT)
    dx, dy = (x - c) / n, (y - c) / n
    u = dx * math.cos(t) + dy * math.sin(t)
    v = -dx * math.sin(t) + dy * math.cos(t)
    small = size <= 24
    remain = np.ones((n, n), np.float32)  # 아직 칠이 안 덮은 비율 (겹치면 더 진해진다)
    shade_sum = np.zeros((n, n), np.float32)
    a_sum = np.zeros((n, n), np.float32)
    for i, (vc, hw, u0, u1, op, rev) in enumerate(STROKES):
        k = PAINT_SCALE
        vc, hw, u0, u1 = vc * k, hw * k, u0 * k, u1 * k
        L = u1 - u0
        pos = (u1 - u) if rev else (u - u0)  # 붓이 지나간 거리
        s = pos / L
        if small:
            hw, op, soft = hw * 1.3, 1.0, 0.002
        else:
            soft = BRUSH['soft']
        # 굵기: 눌러서 시작해 거의 일정하다가 끝에서 가늘어진다
        prof = (0.78 + 0.22 * smoothstep(0, 0.15, s)) * (1 - 0.5 * smoothstep(0.80, 1.0, s))
        dv = v - vc - 0.010 * np.sin(u * 7 + i * 1.3)
        if small:
            w = hw * prof
            end_j = start_j = 0.0
        else:
            edge = noise(n, 3.0, 40 + i, aniso=(6, 1), angle=-STROKE_TILT)
            bristle = noise(n, 1.4, 50 + i, aniso=(30, 1), angle=-STROKE_TILT)  # 붓털 하나하나 = 결 따라 긴 줄
            w = hw * prof * (1 + 0.07 * edge)
            end_j = 0.05 * bristle   # 붓털마다 끝나는 곳이 다르다
            start_j = 0.012 * bristle
        across = smoothstep(-w - soft, -w + soft, dv) * (1 - smoothstep(w - soft, w + soft, dv))
        # 시작은 붓을 눌러 둥글게, 끝은 붓털마다 길이가 달라 갈라진다
        cap = w * (1 - np.sqrt(np.clip(1 - (dv / np.maximum(w, 1e-4)) ** 2, 0, 1))) * 0.9
        along = smoothstep(0, 0.02, pos + start_j - cap) * (1 - smoothstep(L - 0.03, L, pos + end_j))
        a = op * across * along
        if not small:
            # 결 명암 + 마른 붓: 끝과 가장자리로 갈수록 칠이 갈라진다
            a = a * (1 - BRUSH['streak'] * 0.5 * (1 - np.tanh(bristle)))
            dryness = np.maximum(smoothstep(0.60, 1.0, s), 0.35 * smoothstep(0.65, 1.0, np.abs(dv) / np.maximum(w, 1e-4)))
            th = 2.4 - 3.2 * dryness * BRUSH['dry']
            keep = smoothstep(-th - 0.3, -th + 0.3, bristle)
            a = a * (0.2 + 0.8 * keep)
            shade_sum += a * bristle
        a_sum += a
        remain *= 1 - a
    alpha = 1 - remain
    # 돌 밖으로 나가지 않게
    alpha = alpha * (1 - smoothstep(0.93, 0.975, depth))
    streak = shade_sum / np.maximum(a_sum, 1e-4)
    return alpha, streak


# ── 기호 ────────────────────────────────────────────────
def glyph_capture(img, size, accent, k=1.0):
    """흰 뷰파인더 모서리 4개 + 메인 컬러 녹화 점"""
    n = img.width
    d = ImageDraw.Draw(img)
    small = {16: (2, 2, 4, 4), 20: (3, 2, 5, 6), 24: (3, 2, 6, 8)}
    if size in small:
        m, sw, a, dot = small[size]
        cap = 0
    else:
        # k: 기호 배율. 가운데에서 바깥 모서리까지 0.215 → 0.215k
        m, sw, a = round(size * (0.5 - 0.215 * k)), max(2, round(size * 0.065 * k)), round(size * 0.17 * k)
        dot = 2 * round(size * 0.105 * k)
        cap = sw * SS / 2
    m, sw, a = m * SS, sw * SS, a * SS
    white = (255, 255, 255, 255)
    for (cx, cy, dx, dy) in [(m, m, 1, 1), (n - m, m, -1, 1), (m, n - m, 1, -1), (n - m, n - m, -1, -1)]:
        x0, x1 = sorted([cx, cx + dx * a])
        y0, y1 = sorted([cy, cy + dy * sw])
        d.rounded_rectangle((x0, y0, x1 - 1, y1 - 1), radius=cap, fill=white)
        x0, x1 = sorted([cx, cx + dx * sw])
        y0, y1 = sorted([cy, cy + dy * a])
        d.rounded_rectangle((x0, y0, x1 - 1, y1 - 1), radius=cap, fill=white)
    r = dot * SS / 2
    ring = 0 if size in small else max(1, round(size * 0.028 * k)) * SS
    c = n / 2
    if ring:
        d.ellipse((c - r - ring, c - r - ring, c + r + ring, c + r + ring), fill=white)
    d.ellipse((c - r, c - r, c + r, c + r), fill=tuple(int(v) for v in hex_rgb(accent)) + (255,))


# 작은 크기 지구본: (지름, 테두리, 경선 두께, 적도 두께, 경선 타원 반폭) — 최종 px, 픽셀 경계에 맞춘다
SMALL_BROWSER = {16: (12, 1, 1, 2, 3), 20: (16, 1, 1, 2, 4), 24: (18, 2, 1, 2, 4), 32: (24, 2, 2, 2, 5)}


def glyph_browser(img, size, accent, k=1.0):
    """흰 지구본 + 메인 컬러 적도. 32px 이하는 픽셀 격자용(가는 원 + 세로 타원 경선 + 테두리 안쪽에서 끝나는 적도)"""
    if size in SMALL_BROWSER:
        box, rw, mw, eh, mx = SMALL_BROWSER[size]
        d = ImageDraw.Draw(img)
        white = (255, 255, 255, 255)
        acc = tuple(int(v) for v in hex_rgb(accent)) + (255,)
        P = lambda v: v * SS
        x0 = y0 = (size - box) // 2
        d.ellipse((P(x0), P(y0), P(x0 + box) - 1, P(y0 + box) - 1), outline=white, width=P(rw))
        d.ellipse((P(x0 + box / 2 - mx), P(y0), P(x0 + box / 2 + mx) - 1, P(y0 + box) - 1), outline=white, width=P(mw))
        ey = y0 + (box - eh) / 2
        d.rectangle((P(x0 + rw), P(ey), P(x0 + box - rw) - 1, P(ey + eh) - 1), fill=acc)
        return
    n = img.width
    d = ImageDraw.Draw(img)
    sw = (2 if size <= 24 else max(2, round(size * 0.06 * k))) * SS
    R = n * (0.24 * k if size > 24 else 0.31)
    c = n / 2
    white = (255, 255, 255, 255)
    d.ellipse((c - R, c - R, c + R, c + R), outline=white, width=sw)
    if size > 24:
        d.ellipse((c - R * 0.45, c - R, c + R * 0.45, c + R), outline=white, width=sw)
    d.rectangle((c - R + sw * 0.5, c - sw / 2, c + R - sw * 0.5, c + sw / 2),
                fill=tuple(int(v) for v in hex_rgb(accent)) + (255,))


def rgba(hexcol):
    return tuple(int(v) for v in hex_rgb(hexcol)) + (255,)


def rounded_poly(d, pts, r, fill):
    """꼭짓점을 r만큼 둥글린 채운 다각형 (안쪽으로 r 줄인 다각형 + 두께 2r 테두리)"""
    cx = sum(p[0] for p in pts) / len(pts)
    cy = sum(p[1] for p in pts) / len(pts)
    inner = []
    for x, y in pts:
        dx, dy = cx - x, cy - y
        dist = math.hypot(dx, dy) or 1
        k = min(r * 2.0, dist * 0.5) / dist  # 꼭짓점을 중심 쪽으로 당겨 둥글린 만큼 크기를 맞춘다
        inner.append((x + dx * k, y + dy * k))
    d.polygon(inner, fill=fill)
    d.line(inner + [inner[0]], fill=fill, width=max(1, int(2 * r)), joint='curve')
    for x, y in inner:
        d.ellipse((x - r, y - r, x + r, y + r), fill=fill)


# 작은 크기 빨리감기: (기호 정사각형 한 변, 삼각형 높이, 진행 막대 두께) — 최종 px
SMALL_PLAYER = {16: (12, 8, 2), 20: (14, 9, 3), 24: (18, 12, 3)}
PLAYER_PROGRESS = 0.8  # 진행 막대가 찬 비율


def glyph_player(img, size, accent, k=1.0):
    """흰 빨리감기(▶▶) + 아래 진행 막대(흰 바탕에 메인 컬러 하늘색이 80% 참)"""
    n = img.width
    d = ImageDraw.Draw(img)
    white = (255, 255, 255, 255)
    acc = rgba(accent)
    if size in SMALL_PLAYER:
        box, th, bt = SMALL_PLAYER[size]
        P = lambda v: v * SS
        x0 = y0 = (size - box) // 2
        half = box // 2
        for tx in (x0, x0 + half):
            d.polygon([(P(tx), P(y0)), (P(tx), P(y0 + th)), (P(tx + half), P(y0 + th / 2))], fill=white)
        by = y0 + box - bt
        fill_x = x0 + round(box * PLAYER_PROGRESS)
        d.rectangle((P(x0), P(by), P(x0 + box) - 1, P(by + bt) - 1), fill=white)
        d.rectangle((P(x0), P(by), P(fill_x) - 1, P(by + bt) - 1), fill=acc)
        return
    h = 0.215 * k * n  # 가운데에서 기호 바깥까지
    c = n / 2
    sw = max(2, round(size * 0.065 * k)) * SS
    # 빨리감기: 삼각형 두 개. 앞 삼각형 꼭짓점이 뒤 삼각형 밑변에 닿는다
    top, bot = c - h, c + 0.36 * h
    mid = (top + bot) / 2
    r = 0.07 * h
    rounded_poly(d, [(c - h, top), (c - h, bot), (c + 0.02 * h, mid)], r=r, fill=white)
    rounded_poly(d, [(c - 0.02 * h, top), (c - 0.02 * h, bot), (c + h, mid)], r=r, fill=white)
    # 진행 막대: 흰 바탕 위에 메인 컬러가 80% 찬다
    bt = sw * 1.25
    by = c + h - bt / 2
    d.rounded_rectangle((c - h, by - bt / 2, c + h, by + bt / 2), radius=bt / 2, fill=white)
    fx = c - h + 2 * h * PLAYER_PROGRESS
    d.rounded_rectangle((c - h, by - bt / 2, fx, by + bt / 2), radius=bt / 2, fill=acc)


# 작은 크기 압축: (폴더 폭, 몸통 높이, 탭 높이, 선 굵기, 지퍼 폭) — 최종 px
SMALL_ZIP = {16: (14, 10, 2, 2, 2), 20: (16, 12, 2, 2, 2), 24: (20, 14, 3, 3, 4)}


def glyph_zip(img, size, accent, k=1.0):
    """흰 폴더 외곽선(굵게, 탭은 채움) + 안쪽 가운데 세로로 메인 컬러(주황) 지퍼 이빨"""
    n = img.width
    d = ImageDraw.Draw(img)
    acc = rgba(accent)
    mask = Image.new('L', (n, n), 0)  # 흰 외곽선 = 폴더 전체 − 몸통 안쪽
    m = ImageDraw.Draw(mask)
    if size in SMALL_ZIP:
        fw, fh, tab, lw, zw = SMALL_ZIP[size]
        P = lambda v: v * SS
        x0, y0 = (size - fw) // 2, (size - fh - tab) // 2
        by = y0 + tab
        m.rectangle((P(x0), P(y0), P(x0 + round(fw * 0.45)) - 1, P(by) - 1), fill=255)
        m.rectangle((P(x0), P(by), P(x0 + fw) - 1, P(by + fh) - 1), fill=255)
        m.rectangle((P(x0 + lw), P(by + lw), P(x0 + fw - lw) - 1, P(by + fh - lw) - 1), fill=0)
        img.paste((255, 255, 255, 255), (0, 0, n, n), mask)
        # 지퍼: 안쪽 위에서 아래까지, 한 줄씩 좌우로 엇갈린 이빨
        cx = x0 + fw // 2
        for i, y in enumerate(range(by + lw, by + fh - lw)):
            off = -1 if i % 2 == 0 else 1
            if zw <= 2:
                d.rectangle((P(cx - 1 + (off if off < 0 else 0)), P(y), P(cx + 1 + (off if off > 0 else 0)) - 1, P(y + 1) - 1), fill=acc)
            else:
                d.rectangle((P(cx - zw // 2 + off), P(y), P(cx + zw // 2 + off) - 1, P(y + 1) - 1), fill=acc)
        return
    h = 0.215 * k * n
    c = n / 2
    lw = max(2, round(size * 0.062 * k)) * SS  # 외곽선 굵기 (캡처 모서리와 비슷하게)
    rad = 0.28 * h
    tab_top, body_top, bot = c - 0.88 * h, c - 0.62 * h, c + 0.88 * h
    # 폴더 전체(탭 + 몸통)를 칠한 뒤 몸통 안쪽을 비운다
    rounded_poly(m, [(c - h, tab_top), (c - 0.20 * h, tab_top), (c - 0.02 * h, body_top + 0.06 * h),
                     (c - h, body_top + 0.06 * h)], r=0.07 * h, fill=255)
    m.rounded_rectangle((c - h, body_top, c + h, bot), radius=rad, fill=255)
    m.rounded_rectangle((c - h + lw, body_top + lw, c + h - lw, bot - lw), radius=max(1, rad * 0.45), fill=0)
    img.paste((255, 255, 255, 255), (0, 0, n, n), mask)
    # 지퍼: 안쪽 위에서 아래까지 가운데 세로로, 이빨이 좌우로 맞물린다 (굵게)
    zt, zb = body_top + lw * 1.5, bot - lw * 1.5
    steps = 6
    th = (zb - zt) / steps
    tw = 0.24 * h
    for i in range(steps):
        y = zt + i * th
        x0, x1 = (c - tw, c + 0.06 * h) if i % 2 == 0 else (c - 0.06 * h, c + tw)
        d.rounded_rectangle((x0, y + th * 0.08, x1, y + th * 0.92), radius=th * 0.3, fill=acc)


GLYPHS = {'capture': glyph_capture, 'browser': glyph_browser, 'player': glyph_player, 'zip': glyph_zip}

# 앱별 (바탕색, 메인 컬러)
APPS = {
    'capture': ('#3B37B5', '#FF5A5F'),
    'browser': ('#0F7A70', '#FFC23D'),
    'player': ('#9A2C4A', '#5EC8FF'),
    'zip': ('#4A6B2A', '#FF9A3C'),
}
# 기호 모양마다 같은 배율에서 무게가 달라 보여서 눈으로 맞춘 보정 (원형은 꽉 차 보인다)
GLYPH_WEIGHT = {'browser': 0.93}


def draw(size, glyph='capture', bg=None, accent=None, texture='rough', paint=True):
    bg = bg or APPS[glyph][0]
    accent = accent or APPS[glyph][1]
    n = size * SS
    small = size <= 24
    depth = pebble_depth(n)
    inside = (depth <= 1.0).astype(np.float32)
    stone, lit = stone_layer(n, size, depth, TEXTURES[texture])
    rgb = stone
    if paint:
        pa, streak = paint_alpha(n, size, depth)
        col = hex_rgb(bg)
        prgb = np.broadcast_to(col, (n, n, 3)).astype(np.float32)
        if size >= 48:
            prgb = prgb * (1 + 0.10 * streak[..., None])          # 붓털 결 명암
        prgb = prgb * (0.62 + 0.38 * np.clip(lit, 0, 1.3)[..., None])  # 돌 굴곡을 따라 빛을 받는다
        a = pa[..., None]
        rgb = rgb * (1 - a) + prgb * a
    img_np = np.concatenate([np.clip(rgb, 0, 255), inside[..., None] * 255], 2).round().astype(np.uint8)
    img = Image.fromarray(img_np, 'RGBA')
    if size >= 48:
        # 바닥 그림자 (돌이 캔버스를 거의 채우므로 아래 여백 안에 들어가게 짧고 좁게)
        from PIL import ImageFilter
        shadow = Image.new('RGBA', (n, n), (0, 0, 0, 0))
        shadow.putalpha(img.getchannel('A').point(lambda v: v * 0.30))
        shadow = shadow.transform((n, n), Image.AFFINE, (1, 0, 0, 0, 1, -n * 0.012)).filter(ImageFilter.GaussianBlur(n * 0.010))
        base = Image.new('RGBA', (n, n), (0, 0, 0, 0))
        base.alpha_composite(shadow)
        base.alpha_composite(img)
        img = base
    GLYPHS[glyph](img, size, accent, GLYPH_SCALE * GLYPH_WEIGHT.get(glyph, 1.0))
    return img.resize((size, size), Image.LANCZOS)


def sheet(rows, out):
    """한 줄씩: 흰 바탕(256·64·32) | 어두운 바탕(32·24·16 실제 크기 + 16·24 4배 확대)"""
    try:
        font = ImageFont.truetype('C:/Windows/Fonts/malgun.ttf', 20)
    except OSError:
        font = ImageFont.load_default()
    pad, row_h, label_w = 20, 256 + 40, 190
    light_w = 256 + 64 + 32 + pad * 4
    dark_w = 32 + 24 + 16 + 64 + 96 + pad * 6
    w = label_w + light_w + dark_w
    img = Image.new('RGBA', (w, row_h * len(rows)), (255, 255, 255, 255))
    d = ImageDraw.Draw(img)
    for r, (label, kw) in enumerate(rows):
        y0 = r * row_h
        d.text((pad, y0 + row_h // 2 - 12), label, fill=(30, 30, 30), font=font)
        d.rectangle((label_w + light_w, y0, w, y0 + row_h), fill=(32, 32, 36, 255))
        x = label_w + pad
        for s in (256, 64, 32):
            im = draw(s, **kw)
            img.alpha_composite(im, (x, y0 + (row_h - s) // 2))
            x += s + pad
        x = label_w + light_w + pad
        for s, zoom in ((32, 1), (24, 1), (16, 1), (16, 4), (24, 4)):
            im = draw(s, **kw)
            if zoom > 1:
                im = im.resize((s * zoom, s * zoom), Image.NEAREST)
            img.alpha_composite(im, (x, y0 + (row_h - im.height) // 2))
            x += im.width + pad
    img.save(out)
    print('sheet', out)


if __name__ == '__main__':
    os.makedirs(OUT, exist_ok=True)
    args = sys.argv[1:]
    if '--stone' in args:
        sheet([(f'돌만 / {t}', dict(texture=t, paint=False)) for t in TEXTURES]
              + [(f'캡처 / {t}', dict(texture=t)) for t in TEXTURES],
              os.path.join(OUT, 'icon-stone.png'))
    if '--colors' in args:
        cands = [('indigo', '#3B37B5'), ('teal', '#0F7A70'), ('ink', '#232A36'), ('forest', '#2F6B3A')]
        sheet([(f'캡처 / {name}', dict(bg=c)) for name, c in cands], os.path.join(OUT, 'icon-colors.png'))
    if '--build' in args:
        # 확정 아이콘: assets/icons/pb-<앱>.ico (16~256 전부) + pb-<앱>-256.png
        icons = os.path.join(HERE, 'icons')
        os.makedirs(icons, exist_ok=True)
        for g in APPS:
            imgs = [draw(s, glyph=g) for s in SIZES]
            big = imgs[-1]
            big.save(os.path.join(icons, f'pb-{g}-256.png'))
            big.save(os.path.join(icons, f'pb-{g}.ico'), sizes=[(s, s) for s in SIZES], append_images=imgs[:-1])
            print('icon', g, [im.size for im in imgs])
    if '--big' in args:
        # 256px 한 장을 2배로 키워 붓 자국을 자세히 본다
        ims = [draw(256, glyph=g).resize((512, 512), Image.NEAREST) for g in APPS]
        big = Image.new('RGBA', (512 * len(ims) + 20 * (len(ims) + 1), 552), (255, 255, 255, 255))
        for i, im in enumerate(ims):
            big.alpha_composite(im, (20 + i * 532, 20))
        big.save(os.path.join(OUT, 'icon-big.png'))
        print('big', os.path.join(OUT, 'icon-big.png'))
    if '--family' in args:
        sheet([(f'{g}', dict(glyph=g)) for g in APPS], os.path.join(OUT, 'icon-family.png'))

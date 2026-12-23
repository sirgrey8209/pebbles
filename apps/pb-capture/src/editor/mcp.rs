//! MCP 서버 (`pb-capture.exe --mcp`, 표준입출력 JSON-RPC)
//!
//! Claude Code 같은 MCP 클라이언트가 자식 프로세스로 띄운다. 세션이 끝나면 프로세스째 사라진다.
//! 트레이 상주 프로세스와는 따로 돌고, 결과는 편집기와 같은 히스토리에 남는다.
//!
//! 도구는 동사로 묶는다: capture(찍기) · record(녹화) · view(보기) · edit(고치기) · output(내보내기).
//! 그림은 `image: true`일 때만 응답에 담는다 (기본은 id·크기·경로 같은 정보만).
//! 녹화는 파일만 만든다 (`agent_rec`). 히스토리의 녹화 항목 보기·편집은 아직 없음.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use egui::{Color32, Pos2, pos2};
use serde_json::{Value, json};

use super::doc::{Annot, Frames, Shape};
use super::history::{self, Entry, Kind};
use super::{export, ipc, raster};
use crate::{metrics, screen, targets, util};

const DEFAULT_MAX_SIZE: u32 = 1600;

const INSTRUCTIONS: &str = "pb-capture: 화면 캡처·표시 달기 도구. \
결과는 사용자의 캡처 편집기와 같은 히스토리(최근 20개)에 id로 남는다. id를 생략하면 가장 최근 항목(보통 사용자가 방금 찍은 것)이다. \
좌표: capture의 rect는 화면 좌표(물리 픽셀, 가상 데스크톱), edit의 좌표는 그 그림의 픽셀(왼쪽 위 0,0). \
그림은 image: true로 요청할 때만 응답에 담긴다.";

/// 도구 하나의 결과: 정보(JSON 텍스트) + 요청했을 때만 그림(PNG)
struct Reply {
    info: Value,
    png: Option<Vec<u8>>,
}

pub fn run() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    metrics::log("mcp: start");
    // 클라이언트와 잇는 파이프를 자식(편집기)에게 물려주지 않는다.
    // 물려주면 MCP가 끝나도 편집기가 파이프를 쥐고 있어서 클라이언트가 끝을 못 알아챈다.
    unsafe {
        use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(h) = GetStdHandle(which) {
                if !h.is_invalid() {
                    let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                }
            }
        }
    }
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(&mut out, &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}));
                continue;
            }
        };
        let method = msg["method"].as_str().unwrap_or("");
        let result: Option<Result<Value, (i64, String)>> = match method {
            "initialize" => Some(Ok(json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "pb-capture", "version": env!("CARGO_PKG_VERSION")},
                "instructions": INSTRUCTIONS,
            }))),
            "ping" => Some(Ok(json!({}))),
            "tools/list" => Some(Ok(json!({"tools": tools()}))),
            "tools/call" => Some(Ok(call(&msg["params"]))),
            m if m.starts_with("notifications/") => None,
            _ => Some(Err((-32601, format!("모르는 메서드: {method}")))),
        };
        // id가 없는 알림에는 답하지 않는다
        let Some(id) = msg.get("id").cloned() else { continue };
        if let Some(r) = result {
            let resp = match r {
                Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                Err((code, m)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": m}}),
            };
            send(&mut out, &resp);
        }
    }
    metrics::log("mcp: end");
}

fn send(out: &mut impl Write, v: &Value) {
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn tools() -> Value {
    let image = json!({"type": "boolean", "description": "true면 결과 그림을 응답에 담는다 (기본 false: 정보만)"});
    let max_size = json!({"type": "integer", "description": "image: true일 때 긴 변 최대 픽셀 (기본 1600)"});
    let id = json!({"type": "string", "description": "히스토리 id. 생략하면 가장 최근 항목"});
    json!([
        {
            "name": "capture",
            "description": "화면을 찍어 히스토리에 새 항목으로 저장한다. list: true면 찍지 않고 대상(모니터·창·Unity Game 뷰) 목록만 돌려준다. \
                            target 생략 = 전체 화면. 떠 있는 pb-capture 편집기는 찍는 동안 잠깐 숨긴다. \
                            창은 화면에 보이는 그대로 찍으므로 가려진 부분은 가린 창이 찍힌다.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "list": {"type": "boolean", "description": "대상 목록만 보기"},
                    "target": {"type": "string", "description": "screen | monitor:<번호> | window:<제목 일부> | unity[:<창 제목 일부>] (Unity Game 뷰의 게임 화면)"},
                    "rect": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4, "description": "[x, y, 너비, 높이] 화면 좌표. 주면 target 대신 이 영역"},
                    "image": image,
                    "max_size": max_size,
                }
            }
        },
        {
            "name": "record",
            "description": "화면을 녹화해 GIF/MP4 파일로 만든다 (히스토리에는 남기지 않음). \
                            seconds만 주면 그만큼 녹화하고 결과를 기다린다. 두 단계: action: start로 시작(녹화가 실제로 시작된 뒤 응답) → 그 사이 다른 조작 → action: stop(rec_id). \
                            대상 고르기는 capture와 같다 (capture list: true로 목록). 화면에 보이는 그대로 녹화하므로 가려진 부분은 가린 창이 찍히고, 마우스 커서도 찍힌다. \
                            size는 상한: 원본이 더 크면 비율을 지켜 줄이고, 작으면 키우지 않고 원본 크기 그대로 (응답의 width·height·scaled로 확인). \
                            녹화는 모니터 하나 안에서만 된다 (걸치면 대상이 많이 걸친 모니터 안으로 잘림). seconds 없이 start하면 stop이 오지 않을 때 120초에 스스로 멈춘다. \
                            변환(특히 GIF)에 녹화 길이의 2~3배 시간이 걸릴 수 있다.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["start", "stop"], "description": "생략하면 seconds만큼 녹화하고 결과까지 기다림"},
                    "rec_id": {"type": "string", "description": "stop할 녹화 (생략하면 가장 최근에 시작한 것)"},
                    "target": {"type": "string", "description": "screen | monitor:<번호> | window:<제목 일부> | unity[:<창 제목 일부>] (Unity Game 뷰의 게임 화면)"},
                    "rect": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4, "description": "[x, y, 너비, 높이] 화면 좌표. 주면 target 대신"},
                    "seconds": {"type": "number", "description": "녹화 길이(초, 최대 600). start와 함께 주면 그 시간에 스스로 멈춤 (stop으로 먼저 멈출 수도 있음)"},
                    "format": {"type": "string", "enum": ["gif", "mp4"], "description": "기본 gif"},
                    "size": {"type": "string", "description": "출력 크기 상한, 예: \"1920x1080\" (생략하면 원본 크기)"},
                    "fps": {"type": "integer", "description": "초당 프레임. GIF 기본 25 (GIF는 50·33·25·20·10이 정확함). MP4는 생략하면 원본 그대로(가변, 모니터 주사율까지)"},
                    "out": {"type": "string", "description": "저장 경로 (생략하면 동영상\\pb-capture\\rec-<시각>.<형식>)"},
                    "audio": {"type": "boolean", "description": "MP4에 시스템 소리 넣기 (기본 true, fps를 지정하면 넣지 않음)"},
                }
            }
        },
        {
            "name": "view",
            "description": "히스토리 항목의 정보(크기·종류·원본 경로·달린 표시 목록)를 본다. list: true면 최근 항목 목록. image: true면 표시를 합친 그림도 돌려준다.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": id,
                    "list": {"type": "boolean", "description": "최근 히스토리 목록 보기"},
                    "limit": {"type": "integer", "description": "list 개수 (기본 10)"},
                    "annotated": {"type": "boolean", "description": "image에 표시를 합칠지 (기본 true)"},
                    "image": image,
                    "max_size": max_size,
                }
            }
        },
        {
            "name": "edit",
            "description": "스크린샷에 표시를 단다 (화살표·선·박스·원·텍스트·자막). 사용자 편집기에서도 그대로 보이고 고칠 수 있다. \
                            좌표는 그림 픽셀. 색: red orange yellow green blue purple white black 또는 #rrggbb.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": id,
                    "clear": {"type": "boolean", "description": "기존 표시를 모두 지우고 시작"},
                    "remove": {"type": "array", "items": {"type": "integer"}, "description": "지울 표시 id"},
                    "add": {
                        "type": "array",
                        "description": "추가할 표시",
                        "items": {
                            "type": "object",
                            "properties": {
                                "type": {"type": "string", "enum": ["arrow", "line", "rect", "ellipse", "text", "subtitle"]},
                                "from": {"type": "array", "items": {"type": "number"}, "description": "[x, y] 시작점 (arrow·line) / 한 꼭짓점 (rect·ellipse)"},
                                "to": {"type": "array", "items": {"type": "number"}, "description": "[x, y] 끝점(화살촉) / 맞은편 꼭짓점"},
                                "at": {"type": "array", "items": {"type": "number"}, "description": "[x, y] text의 왼쪽 위. subtitle은 생략하면 아래 가운데"},
                                "text": {"type": "string"},
                                "color": {"type": "string", "description": "기본 red (subtitle은 white)"},
                                "width": {"type": "number", "description": "선 굵기 (기본 4)"},
                                "size": {"type": "number", "description": "글자 크기 (기본 28)"},
                            },
                            "required": ["type"]
                        }
                    },
                    "image": image,
                    "max_size": max_size,
                }
            }
        },
        {
            "name": "output",
            "description": "표시를 합친 결과를 내보낸다. to: clipboard(클립보드) | png(파일, 기본 사진\\pb-capture) | editor(사용자 화면에 편집기로 띄우기)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": id,
                    "to": {"type": "string", "enum": ["clipboard", "png", "editor"]},
                    "path": {"type": "string", "description": "png 저장 경로 (생략하면 기본 폴더)"},
                },
                "required": ["to"]
            }
        }
    ])
}

fn call(params: &Value) -> Value {
    let name = params["name"].as_str().unwrap_or("");
    let args = &params["arguments"];
    let t = Instant::now();
    let r = match name {
        "capture" => capture(args),
        "record" => super::agent_rec::mcp(args).map(|info| Reply { info, png: None }),
        "view" => view(args),
        "edit" => edit(args),
        "output" => output(args),
        _ => Err(format!("모르는 도구: {name}")),
    };
    metrics::log(&format!(
        "mcp: {name} {} {:.0}ms",
        if r.is_ok() { "ok" } else { "실패" },
        metrics::ms(t)
    ));
    match r {
        Ok(reply) => {
            let mut content = vec![json!({"type": "text", "text": reply.info.to_string()})];
            if let Some(png) = reply.png {
                content.push(json!({"type": "image", "data": base64(&png), "mimeType": "image/png"}));
            }
            json!({"content": content})
        }
        Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
    }
}

// ---------- capture ----------

fn capture(args: &Value) -> Result<Reply, String> {
    // 떠 있는 편집기가 찍히지 않게 잠깐 숨긴다
    let hidden = ipc::send_raw("hide") == Some(1);
    if hidden {
        unsafe {
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        }
    }
    let grabbed = screen::grab();
    if hidden {
        let _ = ipc::send_raw("unhide");
    }
    let (frame, _) = grabbed.ok_or("화면을 찍지 못했어요")?;
    let (ox, oy) = (frame.origin_x, frame.origin_y);
    let snap = targets::snapshot(windows::Win32::Foundation::HWND::default(), &frame);
    let to_screen = |r: &windows::Win32::Foundation::RECT| json!([r.left + ox, r.top + oy, util::rect_w(r), util::rect_h(r)]);

    if args["list"].as_bool() == Some(true) {
        let monitors: Vec<Value> = snap.monitors.iter().enumerate().map(|(i, m)| json!({"target": format!("monitor:{i}"), "rect": to_screen(m)})).collect();
        let mut windows = Vec::new();
        let mut unity = Vec::new();
        for w in snap.windows.iter().filter(|w| !w.title.trim().is_empty() && !util::rect_empty(&w.capture)) {
            windows.push(json!({"title": w.title, "class": w.class, "rect": to_screen(&w.capture)}));
            for s in w.subs.iter().filter(|s| !util::rect_empty(&s.capture)) {
                unity.push(json!({"window": w.title, "rect": to_screen(&s.capture)}));
            }
        }
        return Ok(Reply {
            info: json!({"screen": to_screen(&frame.bounds()), "monitors": monitors, "unity_game_views": unity, "windows": windows}),
            png: None,
        });
    }

    let rect_arg: Option<Vec<i32>> = args["rect"].as_array().map(|r| r.iter().filter_map(|x| x.as_i64()).map(|x| x as i32).collect());
    let (rect, source) = pick_target(&frame, &snap, args["target"].as_str().unwrap_or("screen"), rect_arg.as_deref())?;
    let (w, h) = (util::rect_w(&rect) as u32, util::rect_h(&rect) as u32);
    let src = frame.bright.pixels();
    let fw = frame.bright.w as usize;
    let mut px = Vec::with_capacity((w * h) as usize);
    for y in rect.top..rect.bottom {
        let row = y as usize * fw;
        px.extend(src[row + rect.left as usize..row + rect.right as usize].iter().map(|p| p | 0xFF00_0000));
    }
    drop(frame);

    let e = history::create(Kind::Image, None, w, h).map_err(|e| format!("히스토리 저장 실패: {e}"))?;
    history::write_png(&e.src, w, h, &px)?;
    let _ = history::write_thumb(&e, w, h, &px);
    Ok(Reply {
        info: json!({
            "id": e.id, "kind": "image", "width": w, "height": h, "source": source,
            "rect": [rect.left + ox, rect.top + oy, w, h], "path": e.src.display().to_string(),
        }),
        png: want_image(args).then(|| scaled_png(&px, w, h, args)).transpose()?,
    })
}

/// 찍을(녹화할) 영역을 고른다. 돌려주는 영역은 `frame` 기준 좌표(가상 데스크톱 왼쪽 위 0,0)이고 화면 안으로 잘린 것.
/// `rect`: [x, y, 너비, 높이] 화면 좌표. 주면 `target` 대신 쓴다.
pub(crate) fn pick_target(
    frame: &screen::Frame,
    snap: &targets::Targets,
    target: &str,
    rect: Option<&[i32]>,
) -> Result<(windows::Win32::Foundation::RECT, String), String> {
    let (ox, oy) = (frame.origin_x, frame.origin_y);
    let bounds = frame.bounds();
    let (rect, source) = if let Some(v) = rect {
        if v.len() != 4 || v[2] <= 0 || v[3] <= 0 {
            return Err("rect는 [x, y, 너비, 높이]로 주세요".into());
        }
        let r = windows::Win32::Foundation::RECT { left: v[0] - ox, top: v[1] - oy, right: v[0] - ox + v[2], bottom: v[1] - oy + v[3] };
        (r, "rect".to_string())
    } else {
        let target = target.trim();
        let (kind, arg) = target.split_once(':').map(|(k, a)| (k.trim(), a.trim())).unwrap_or((target, ""));
        let lower = arg.to_lowercase();
        let title_ok = |t: &str| lower.is_empty() || t.to_lowercase().contains(&lower);
        match kind {
            "screen" | "" => (bounds, "screen".to_string()),
            "monitor" => {
                let i: usize = if arg.is_empty() { 0 } else { arg.parse().map_err(|_| "monitor:<번호>로 주세요")? };
                let m = snap.monitors.get(i).ok_or(format!("모니터 {i}이 없어요 (모니터 {}개)", snap.monitors.len()))?;
                (*m, format!("monitor:{i}"))
            }
            "window" => {
                if arg.is_empty() {
                    return Err("window:<제목 일부>로 주세요".into());
                }
                let w = snap
                    .windows
                    .iter()
                    .find(|w| title_ok(&w.title) && !util::rect_empty(&w.capture))
                    .ok_or(format!("제목에 \"{arg}\"가 들어간 창이 없어요 (capture list: true로 목록 확인)"))?;
                (w.capture, format!("window:{}", w.title))
            }
            "unity" => {
                let (w, s) = snap
                    .windows
                    .iter()
                    .filter(|w| title_ok(&w.title))
                    .find_map(|w| w.subs.iter().find(|s| !util::rect_empty(&s.capture)).map(|s| (w, s)))
                    .ok_or("화면에 보이는 Unity Game 뷰가 없어요")?;
                (s.capture, format!("unity:{}", w.title))
            }
            _ => return Err(format!("모르는 target: {target}")),
        }
    };
    let rect = util::rect_intersect(&rect, &bounds);
    if util::rect_empty(&rect) {
        return Err("화면 밖 영역이에요".into());
    }
    Ok((rect, source))
}

// ---------- view ----------

fn view(args: &Value) -> Result<Reply, String> {
    if args["list"].as_bool() == Some(true) {
        let limit = args["limit"].as_u64().unwrap_or(10) as usize;
        let items: Vec<Value> = history::list()
            .iter()
            .take(limit)
            .map(|e| {
                let (annots, _) = history::load_state(e);
                json!({
                    "id": e.id, "kind": kind_name(e), "time": e.time_label(), "width": e.w, "height": e.h,
                    "name": (e.kind == Kind::Video).then(|| super::display_name(&e.src)), "annotations": annots.len(),
                })
            })
            .collect();
        return Ok(Reply { info: json!({"items": items}), png: None });
    }
    let e = find(args)?;
    let (annots, edits) = history::load_state(&e);
    let mut info = json!({
        "id": e.id, "kind": kind_name(&e), "time": e.time_label(), "width": e.w, "height": e.h,
        "path": e.src.display().to_string(),
        "annotations": annots.iter().map(annot_json).collect::<Vec<_>>(),
    });
    if e.kind == Kind::Video {
        if let Some(ed) = edits {
            info["frames_kept"] = json!(ed.seq.len());
        }
        info["note"] = json!("녹화 프레임 보기·편집은 아직 지원하지 않아요 (2단계)");
        if want_image(args) {
            return Err("녹화의 그림 보기는 아직 지원하지 않아요 (2단계). image 없이 정보만 볼 수 있어요".into());
        }
        return Ok(Reply { info, png: None });
    }
    let png = if want_image(args) {
        let (w, h, px) = if args["annotated"].as_bool() != Some(false) {
            render_entry(&e, &annots)?
        } else {
            history::read_png(&e.src)?
        };
        Some(scaled_png(&px, w, h, args)?)
    } else {
        None
    };
    Ok(Reply { info, png })
}

// ---------- edit ----------

fn edit(args: &Value) -> Result<Reply, String> {
    let e = find(args)?;
    if e.kind != Kind::Image {
        return Err("녹화에 표시 달기는 아직 지원하지 않아요 (2단계)".into());
    }
    let (mut annots, edits) = history::load_state(&e);
    if args["clear"].as_bool() == Some(true) {
        annots.clear();
    }
    if let Some(ids) = args["remove"].as_array() {
        let ids: Vec<u64> = ids.iter().filter_map(Value::as_u64).collect();
        annots.retain(|a| !ids.contains(&a.id));
    }
    let mut next = annots.iter().map(|a| a.id).max().unwrap_or(0) + 1;
    let mut added = Vec::new();
    if let Some(list) = args["add"].as_array() {
        for (k, v) in list.iter().enumerate() {
            let mut a = parse_annot(v, &e).map_err(|m| format!("add[{k}]: {m}"))?;
            a.id = next;
            next += 1;
            added.push(a.id);
            annots.push(a);
        }
    }
    let edits = edits.unwrap_or_else(|| super::doc::Edits::new(1));
    history::save_state(&e, &annots, &edits).map_err(|err| format!("저장 실패: {err}"))?;
    // 편집기에 열려 있으면 다시 읽게 (앞으로 가져오지는 않는다)
    let _ = ipc::send_raw(&format!("reload\t{}", e.id));
    let png = if want_image(args) {
        let (w, h, px) = render_entry(&e, &annots)?;
        Some(scaled_png(&px, w, h, args)?)
    } else {
        None
    };
    Ok(Reply {
        info: json!({
            "id": e.id, "added": added,
            "annotations": annots.iter().map(annot_json).collect::<Vec<_>>(),
        }),
        png,
    })
}

fn parse_annot(v: &Value, e: &Entry) -> Result<Annot, String> {
    let kind = v["type"].as_str().ok_or("type이 없어요")?;
    let point = |key: &str| -> Option<Pos2> {
        let a = v[key].as_array()?;
        Some(pos2(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32))
    };
    let need = |key: &str| point(key).ok_or(format!("{kind}에는 {key}: [x, y]가 필요해요"));
    let subtitle = kind == "subtitle";
    let color = match v["color"].as_str() {
        Some(c) => parse_color(c).ok_or(format!("모르는 색: {c}"))?,
        None if subtitle => Color32::WHITE,
        None => super::app::PALETTE[0],
    };
    let width = v["width"].as_f64().unwrap_or(4.0).clamp(1.0, 64.0) as f32;
    let size = v["size"].as_f64().unwrap_or(28.0).clamp(8.0, 200.0) as f32;
    let shape = match kind {
        "arrow" => Shape::Arrow { a: need("from")?, b: need("to")? },
        "line" => Shape::Line { a: need("from")?, b: need("to")? },
        "rect" => Shape::Rect { a: need("from")?, b: need("to")? },
        "ellipse" => Shape::Ellipse { a: need("from")?, b: need("to")? },
        "text" | "subtitle" => {
            let text = v["text"].as_str().filter(|t| !t.trim().is_empty()).ok_or(format!("{kind}에는 text가 필요해요"))?;
            let pos = match point("at") {
                Some(p) => p,
                None if subtitle => {
                    // 편집기의 자막 위치와 같게: 아래 가운데
                    let (tw, th) = raster::measure_text(text, size).unwrap_or((0.0, size));
                    let pad = raster::text_bg_pad(size);
                    pos2(((e.w as f32 - tw) * 0.5).max(pad), (e.h as f32 - th - pad - e.h as f32 * 0.05).max(pad))
                }
                None => return Err("text에는 at: [x, y]가 필요해요".into()),
            };
            Shape::Text { pos, text: text.to_string(), size, bg: subtitle }
        }
        _ => return Err(format!("모르는 type: {kind}")),
    };
    Ok(Annot { id: 0, shape, color, width, frames: Frames::one(0) })
}

fn parse_color(s: &str) -> Option<Color32> {
    let p = super::app::PALETTE;
    Some(match s.trim().to_lowercase().as_str() {
        "red" => p[0],
        "orange" => p[1],
        "yellow" => p[2],
        "green" => p[3],
        "blue" => p[4],
        "purple" => p[5],
        "white" => p[6],
        "black" => p[7],
        h => {
            let h = h.strip_prefix('#')?;
            if h.len() != 6 {
                return None;
            }
            let v = u32::from_str_radix(h, 16).ok()?;
            Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
        }
    })
}

fn annot_json(a: &Annot) -> Value {
    let [r, g, b, _] = a.color.to_array();
    let color = format!("#{r:02x}{g:02x}{b:02x}");
    let pt = |p: Pos2| json!([p.x.round(), p.y.round()]);
    match &a.shape {
        Shape::Arrow { a: p, b: q } => json!({"id": a.id, "type": "arrow", "from": pt(*p), "to": pt(*q), "color": color, "width": a.width}),
        Shape::Line { a: p, b: q } => json!({"id": a.id, "type": "line", "from": pt(*p), "to": pt(*q), "color": color, "width": a.width}),
        Shape::Rect { a: p, b: q } => json!({"id": a.id, "type": "rect", "from": pt(*p), "to": pt(*q), "color": color, "width": a.width}),
        Shape::Ellipse { a: p, b: q } => json!({"id": a.id, "type": "ellipse", "from": pt(*p), "to": pt(*q), "color": color, "width": a.width}),
        Shape::Text { pos, text, size, bg } => json!({
            "id": a.id, "type": if *bg { "subtitle" } else { "text" }, "at": pt(*pos), "text": text, "color": color, "size": size,
        }),
    }
}

// ---------- output ----------

fn output(args: &Value) -> Result<Reply, String> {
    let e = find(args)?;
    let to = args["to"].as_str().ok_or("to가 필요해요 (clipboard | png | editor)")?;
    if to == "editor" {
        return open_in_editor(&e);
    }
    if e.kind != Kind::Image {
        return Err("녹화 내보내기는 아직 지원하지 않아요 (2단계). to: editor로 편집기에서 열 수 있어요".into());
    }
    let (annots, _) = history::load_state(&e);
    let (w, h, px) = render_entry(&e, &annots)?;
    match to {
        "clipboard" => {
            crate::clipboard::copy_bgra(windows::Win32::Foundation::HWND::default(), w as i32, h as i32, &px)?;
            Ok(Reply { info: json!({"id": e.id, "to": "clipboard", "width": w, "height": h}), png: None })
        }
        "png" => {
            let path = match args["path"].as_str() {
                Some(p) => {
                    let p = PathBuf::from(p);
                    if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                        std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
                    }
                    history::write_png(&p, w, h, &px)?;
                    p
                }
                None => {
                    let rgba: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect();
                    super::save::save_png(w, h, &rgba)?
                }
            };
            Ok(Reply { info: json!({"id": e.id, "to": "png", "path": path.display().to_string()}), png: None })
        }
        _ => Err(format!("모르는 to: {to} (clipboard | png | editor)")),
    }
}

/// 떠 있는 편집기로 그 항목을 열고, 없으면 새로 띄운다
fn open_in_editor(e: &Entry) -> Result<Reply, String> {
    let cmd = format!("hist\t{}", e.id);
    let how = if ipc::send_to_existing(&cmd) {
        "existing"
    } else {
        let exe = std::env::current_exe().map_err(|err| err.to_string())?;
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY);
        }
        // MCP의 입출력 파이프를 물려주지 않는다 (물려받으면 MCP가 끝나도 클라이언트 쪽 파이프가 닫히지 않음)
        std::process::Command::new(exe)
            .args(["--edit-entry", &e.id])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|err| format!("편집기를 띄우지 못했어요: {err}"))?;
        "new"
    };
    Ok(Reply { info: json!({"id": e.id, "to": "editor", "editor": how}), png: None })
}

// ---------- 공통 ----------

fn find(args: &Value) -> Result<Entry, String> {
    let list = history::list();
    match args["id"].as_str().filter(|s| !s.is_empty()) {
        Some(id) => list.into_iter().find(|e| e.id == id).ok_or(format!("히스토리에 {id}가 없어요 (view list: true로 목록 확인)")),
        None => list.into_iter().next().ok_or("히스토리가 비어 있어요".into()),
    }
}

fn kind_name(e: &Entry) -> &'static str {
    match e.kind {
        Kind::Image => "image",
        Kind::Video => "video",
    }
}

fn want_image(args: &Value) -> bool {
    args["image"].as_bool() == Some(true)
}

/// 원본 + 표시
fn render_entry(e: &Entry, annots: &[Annot]) -> Result<(u32, u32, Vec<u32>), String> {
    let (w, h, px) = history::read_png(&e.src).map_err(|err| format!("원본 그림을 읽지 못했어요: {err}"))?;
    if annots.is_empty() {
        return Ok((w, h, px));
    }
    let sprites: Vec<_> = annots.iter().filter_map(raster::render).collect();
    let parts: Vec<_> = sprites.iter().map(|s| (s, egui::Vec2::ZERO)).collect();
    Ok((w, h, raster::composite(&px, w, h, &parts)))
}

/// 긴 변을 max_size 이하로 줄인 PNG
fn scaled_png(px: &[u32], w: u32, h: u32, args: &Value) -> Result<Vec<u8>, String> {
    let max = args["max_size"].as_u64().map(|v| v as u32).unwrap_or(DEFAULT_MAX_SIZE).max(64);
    let k = (max as f32 / w.max(h) as f32).min(1.0);
    let (dw, dh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    let small = export::resize(px, w, h, dw, dh);
    let mut rgb = Vec::with_capacity(small.len() * 3);
    for p in &small {
        rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, dw, dh);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut wr = enc.write_header().map_err(|e| e.to_string())?;
        wr.write_image_data(&rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"f"), "Zg==");
        assert_eq!(super::base64(b"fo"), "Zm8=");
        assert_eq!(super::base64(b"foo"), "Zm9v");
        assert_eq!(super::base64(b"foobar"), "Zm9vYmFy");
    }
}

/// `--mcp-setup`: MCP 등록 방법을 출력한다. 설치돼 있으면 설치 위치(업데이트해도 그대로), 아니면 이 exe 경로.
pub fn print_setup() {
    let installed = crate::install::exe();
    let exe = if installed.exists() {
        installed.display().to_string()
    } else {
        std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "pb-capture.exe".into())
    };
    let config = json!({"mcpServers": {"pb-capture": {"command": exe, "args": ["--mcp"]}}});
    let config = serde_json::to_string_pretty(&config).unwrap_or_default();
    let text = format!(
        "pb-capture MCP 설정\n\
         \n\
         [Claude Code] 아래 명령을 한 번 실행하세요 (모든 프로젝트에서 사용):\n\
         \x20 claude mcp add --scope user pb-capture -- \"{exe}\" --mcp\n\
         \n\
         \x20 이 프로젝트에서만: --scope local / 저장소에 공유(.mcp.json): --scope project\n\
         \x20 확인: claude mcp get pb-capture   (Status: Connected)\n\
         \x20 지우기: claude mcp remove pb-capture -s user\n\
         \n\
         [다른 MCP 클라이언트] 설정 JSON:\n\
         {config}\n\
         \n\
         도구: capture(찍기) · record(녹화 GIF/MP4) · view(보기) · edit(표시) · output(클립보드·PNG·편집기)\n\
         \x20 명령줄 녹화: \"{exe}\" --record --target unity --seconds 6 --size 1920x1080 --out x.gif\n\
         그림은 image: true로 요청할 때만 넘어갑니다.\n\
         설치한 경우 업데이트해도 경로가 같아서 다시 등록할 필요 없어요.\n\
         설치하지 않고 쓰는 exe라면, 다른 폴더로 옮겼을 때 다시 등록하세요.\n"
    );
    crate::util::print_out(&text);
}

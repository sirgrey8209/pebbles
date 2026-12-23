//! 에이전트용 녹화: MCP `record` 도구와 `--record` 명령이 함께 쓴다.
//!
//! 녹화는 따로 띄운 녹화 프로세스(`--rec-worker <id>`)가 한다. 녹화가 끝나면 프로세스째 사라져서
//! GPU·Media Foundation 메모리가 MCP 서버에 남지 않고, 시작한 프로세스가 끝나도 녹화가 이어진다.
//!
//! 흐름: 대상 영역 고르기 → 녹화 프로세스 시작 → 원본 MP4(모니터 주사율, 가변 fps) 녹화
//! → 멈춤(정한 시간이 지나거나 stop 신호) → 형식·크기·fps에 맞게 변환 → 결과 JSON.
//!
//! 프로세스 사이 연락 (`%TEMP%\pb-capture\agent-rec\`):
//! - `<id>.spec.json`: 녹화 설정 (시작하는 쪽이 씀)
//! - `<id>.status.json`: 녹화가 실제로 시작됐거나 시작하지 못했음 (녹화 프로세스가 씀)
//! - `<id>.result.json`: 최종 결과 (녹화 프로세스가 씀)
//! - 이름 있는 이벤트 `Local\pb-capture-rec-<id>`: stop 신호
//!
//! 크기: `size`는 상한 상자. 원본이 더 크면 비율을 지켜 줄이고, 작으면 그대로 둔다 (키우지 않음).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::{CloseHandle, HANDLE, RECT, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject};
use windows::core::HSTRING;

use super::export::{self, Kind};
use super::{ipc, video};
use crate::{handoff, metrics, recorder, screen, targets, util};

/// 녹화 길이 상한
const MAX_SECONDS: f64 = 600.0;
/// 길이를 정하지 않고 start했을 때 stop이 오지 않으면 스스로 멈추는 시간 (잊었을 때 변환이 너무 커지지 않게)
const OPEN_ENDED_SECONDS: f64 = 120.0;
/// GIF 기본 fps (GIF는 1/100초 단위라 50·33·25·20·10이 정확히 맞는다)
const GIF_DEFAULT_FPS: u32 = 25;

struct Spec {
    /// 화면 좌표
    region: RECT,
    source: String,
    seconds: Option<f64>,
    kind: Kind,
    /// 상한 상자 (너비, 높이)
    max_size: Option<(u32, u32)>,
    fps: Option<u32>,
    out: Option<PathBuf>,
    audio: bool,
}

impl Spec {
    fn to_json(&self) -> Value {
        let r = &self.region;
        json!({
            "region": [r.left, r.top, r.right - r.left, r.bottom - r.top],
            "source": self.source,
            "seconds": self.seconds,
            "format": ext(self.kind),
            "size": self.max_size.map(|(w, h)| json!([w, h])),
            "fps": self.fps,
            "out": self.out.as_ref().map(|p| p.display().to_string()),
            "audio": self.audio,
        })
    }

    fn from_json(v: &Value) -> Option<Spec> {
        let r: Vec<i32> = v["region"].as_array()?.iter().filter_map(|x| x.as_i64()).map(|x| x as i32).collect();
        if r.len() != 4 {
            return None;
        }
        Some(Spec {
            region: RECT { left: r[0], top: r[1], right: r[0] + r[2], bottom: r[1] + r[3] },
            source: v["source"].as_str().unwrap_or("").to_string(),
            seconds: v["seconds"].as_f64(),
            kind: if v["format"].as_str() == Some("gif") { Kind::Gif } else { Kind::Mp4 },
            max_size: v["size"].as_array().and_then(|a| Some((a.first()?.as_u64()? as u32, a.get(1)?.as_u64()? as u32))),
            fps: v["fps"].as_u64().map(|f| f as u32),
            out: v["out"].as_str().map(PathBuf::from),
            audio: v["audio"].as_bool().unwrap_or(true),
        })
    }
}

fn ext(k: Kind) -> &'static str {
    match k {
        Kind::Gif => "gif",
        Kind::Mp4 => "mp4",
    }
}

fn dir() -> PathBuf {
    handoff::temp_dir().join("agent-rec")
}

fn file(id: &str, what: &str) -> PathBuf {
    dir().join(format!("{id}.{what}.json"))
}

fn event_name(id: &str) -> HSTRING {
    HSTRING::from(format!("Local\\pb-capture-rec-{id}"))
}

fn write_json(path: &Path, v: &Value) {
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::rename(&tmp, path);
    }
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// 하루 지난 연락 파일 정리
fn cleanup_old() {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|d| d > Duration::from_secs(86_400));
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ---------- 설정 읽기 ----------

/// "1920x1080" 또는 [1920, 1080]
fn parse_size(v: &Value) -> Result<Option<(u32, u32)>, String> {
    let bad = || "size는 \"1920x1080\" 또는 [1920, 1080]으로 주세요".to_string();
    match v {
        Value::Null => Ok(None),
        Value::String(s) => {
            let (w, h) = s.to_lowercase().split_once('x').map(|(a, b)| (a.trim().parse::<u32>(), b.trim().parse::<u32>())).ok_or_else(bad)?;
            Ok(Some((w.map_err(|_| bad())?, h.map_err(|_| bad())?)))
        }
        Value::Array(a) if a.len() == 2 => Ok(Some((a[0].as_u64().ok_or_else(bad)? as u32, a[1].as_u64().ok_or_else(bad)? as u32))),
        _ => Err(bad()),
    }
    .and_then(|s| match s {
        Some((w, h)) if w < 16 || h < 16 => Err("size가 너무 작아요 (16 이상)".into()),
        s => Ok(s),
    })
}

/// MCP 인자 / 명령줄을 JSON으로 모은 것 → 설정. 대상 영역은 지금 화면에서 찾는다.
fn spec_from(args: &Value) -> Result<Spec, String> {
    let kind = match args["format"].as_str().unwrap_or("gif").to_lowercase().as_str() {
        "gif" => Kind::Gif,
        "mp4" => Kind::Mp4,
        f => return Err(format!("모르는 format: {f} (gif | mp4)")),
    };
    let seconds = match args["seconds"].as_f64() {
        Some(s) if s <= 0.0 || s > MAX_SECONDS => return Err(format!("seconds는 0보다 크고 {MAX_SECONDS} 이하로 주세요")),
        s => s,
    };
    let fps = match args["fps"].as_u64() {
        Some(f) if f == 0 || f > 240 => return Err("fps는 1~240으로 주세요".into()),
        Some(f) => Some(f as u32),
        None if kind == Kind::Gif => Some(GIF_DEFAULT_FPS),
        None => None,
    };
    let rect: Option<Vec<i32>> = args["rect"].as_array().map(|r| r.iter().filter_map(|x| x.as_i64()).map(|x| x as i32).collect());
    let (region, source) = resolve(args["target"].as_str().unwrap_or("screen"), rect.as_deref())?;
    Ok(Spec {
        region,
        source,
        seconds,
        kind,
        max_size: parse_size(&args["size"])?,
        fps,
        out: args["out"].as_str().filter(|s| !s.trim().is_empty()).map(PathBuf::from),
        audio: args["audio"].as_bool().unwrap_or(true),
    })
}

/// 대상 → 화면 좌표 영역 (capture와 같은 규칙)
fn resolve(target: &str, rect: Option<&[i32]>) -> Result<(RECT, String), String> {
    let (frame, _) = screen::grab().ok_or("화면 정보를 읽지 못했어요")?;
    let snap = targets::snapshot(windows::Win32::Foundation::HWND::default(), &frame);
    let (r, source) = super::mcp::pick_target(&frame, &snap, target, rect)?;
    let (ox, oy) = (frame.origin_x, frame.origin_y);
    Ok((RECT { left: r.left + ox, top: r.top + oy, right: r.right + ox, bottom: r.bottom + oy }, source))
}

// ---------- 시작·멈춤 (부르는 쪽) ----------

/// 녹화 프로세스를 띄우고 녹화가 실제로 시작될 때까지 기다린다. 돌려주는 값: 시작 정보 (`rec_id` 포함)
fn spawn(spec: &Spec) -> Result<Value, String> {
    std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
    cleanup_old();
    let id = handoff::unix_ms().to_string();
    write_json(&file(&id, "spec"), &spec.to_json());
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // 이 프로세스의 표준 입출력(부른 쪽의 파이프)을 녹화 프로세스에 물려주지 않는다.
    // 물려주면 부른 쪽이 파이프가 닫히기를 녹화가 끝날 때까지 기다린다 (PowerShell `| Out-String`, MCP 클라이언트 등).
    unsafe {
        use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(h) = GetStdHandle(which) {
                if !h.is_invalid() && !h.0.is_null() {
                    let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                }
            }
        }
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["--rec-worker", &id])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // 부른 쪽(작업 객체 안의 셸 등)이 끝나도 녹화가 이어지게 작업 객체에서 빼 본다. 안 되면 그냥 띄운다.
    use std::os::windows::process::CommandExt;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let child = cmd.creation_flags(CREATE_BREAKAWAY_FROM_JOB).spawn().or_else(|_| cmd.creation_flags(0).spawn());
    let mut child = child.map_err(|e| format!("녹화 프로세스를 띄우지 못했어요: {e}"))?;
    // 준비(장치·캡처·인코더)에 보통 1초 안쪽
    let t = Instant::now();
    loop {
        if let Some(v) = read_json(&file(&id, "status")) {
            if let Some(e) = v["error"].as_str() {
                return Err(e.to_string());
            }
            return Ok(v);
        }
        if let Ok(Some(code)) = child.try_wait() {
            return Err(format!("녹화 프로세스가 시작 전에 끝났어요 (코드 {code})"));
        }
        if t.elapsed() > Duration::from_secs(20) {
            return Err("녹화가 20초 안에 시작되지 않았어요".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 결과를 기다린다 (변환까지 끝날 때까지)
fn wait_result(id: &str, timeout: Duration) -> Result<Value, String> {
    let t = Instant::now();
    loop {
        if let Some(v) = read_json(&file(id, "result")) {
            if let Some(e) = v["error"].as_str() {
                return Err(e.to_string());
            }
            return Ok(v);
        }
        if t.elapsed() > timeout {
            return Err(format!("녹화 {id}의 결과가 {}초 안에 나오지 않았어요", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 변환 시간 여유 (원본 1초당 몇 초 걸릴 수 있다고 넉넉히)
fn convert_budget(seconds: f64) -> Duration {
    Duration::from_secs_f64(120.0 + seconds * 10.0)
}

/// 아직 결과가 없는 가장 최근 녹화
fn latest_active() -> Option<String> {
    let rd = std::fs::read_dir(dir()).ok()?;
    rd.flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".status.json").map(str::to_string))
        .filter(|id| !file(id, "result").exists())
        .max_by_key(|id| id.parse::<u128>().unwrap_or(0))
}

/// 녹화를 멈추고 결과를 기다린다. `id`가 없으면 가장 최근에 시작한 녹화.
fn stop(id: Option<&str>) -> Result<Value, String> {
    let id = match id.filter(|s| !s.trim().is_empty()) {
        Some(i) => i.trim().to_string(),
        None => latest_active().ok_or("진행 중인 녹화가 없어요")?,
    };
    if !file(&id, "status").exists() {
        return Err(format!("녹화 {id}를 찾지 못했어요"));
    }
    let started = read_json(&file(&id, "status"));
    unsafe {
        // 이미 정한 시간이 지나 스스로 멈췄으면 이벤트가 없다 → 결과만 기다림
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, &event_name(&id)) {
            let _ = SetEvent(h);
            let _ = CloseHandle(h);
        }
    }
    let secs = started.as_ref().and_then(|v| v["started_unix_ms"].as_u64()).map(|t0| (handoff::unix_ms() as u64).saturating_sub(t0) as f64 / 1000.0).unwrap_or(MAX_SECONDS);
    wait_result(&id, convert_budget(secs))
}

/// 정한 시간만큼 녹화하고 결과까지 기다린다
fn run_blocking(spec: &Spec) -> Result<Value, String> {
    let secs = spec.seconds.ok_or("seconds가 필요해요 (또는 action: start로 시작하고 stop으로 멈추기)")?;
    let started = spawn(spec)?;
    let id = started["rec_id"].as_str().ok_or("녹화 id를 받지 못했어요")?.to_string();
    wait_result(&id, Duration::from_secs_f64(secs) + convert_budget(secs))
}

/// MCP `record` 도구
pub fn mcp(args: &Value) -> Result<Value, String> {
    match args["action"].as_str().unwrap_or("") {
        "stop" => stop(args["rec_id"].as_str()),
        "start" => {
            let mut v = spawn(&spec_from(args)?)?;
            v["note"] = json!("녹화 중이에요. 끝나면 record {action: \"stop\", rec_id}로 멈추고 결과 파일을 받으세요.");
            Ok(v)
        }
        "" | "run" => run_blocking(&spec_from(args)?),
        a => Err(format!("모르는 action: {a} (start | stop, 생략하면 seconds만큼 녹화)")),
    }
}

// ---------- 명령줄 ----------

/// `--record ...` / `--record-stop [id]`. 결과 JSON을 표준 출력에 쓴다. 실패하면 종료 코드 1.
pub fn cli(args: &[String]) -> i32 {
    let r = if let Some(i) = args.iter().position(|a| a == "--record-stop") {
        stop(args.get(i + 1).map(String::as_str).filter(|s| !s.starts_with("--")))
    } else {
        cli_record(args)
    };
    match r {
        Ok(v) => {
            util::print_out(&format!("{v}\n"));
            0
        }
        Err(e) => {
            util::print_out(&format!("{}\n", json!({"error": e})));
            1
        }
    }
}

fn cli_record(args: &[String]) -> Result<Value, String> {
    let get = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let mut v = json!({});
    if let Some(t) = get("--target") {
        v["target"] = json!(t);
    }
    if let Some(r) = get("--rect") {
        let n: Vec<i64> = r.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if n.len() != 4 {
            return Err("--rect는 x,y,너비,높이로 주세요".into());
        }
        v["rect"] = json!(n);
    }
    if let Some(s) = get("--seconds") {
        v["seconds"] = json!(s.parse::<f64>().map_err(|_| "--seconds는 숫자로 주세요")?);
    }
    if let Some(s) = get("--size") {
        v["size"] = json!(s);
    }
    if let Some(f) = get("--fps") {
        v["fps"] = json!(f.parse::<u64>().map_err(|_| "--fps는 정수로 주세요")?);
    }
    if let Some(o) = get("--out") {
        v["out"] = json!(o);
    }
    // 형식: --format 또는 --out의 확장자
    let format = get("--format").or_else(|| {
        let o = get("--out")?;
        Path::new(&o).extension().map(|e| e.to_string_lossy().to_lowercase())
    });
    if let Some(f) = format {
        v["format"] = json!(f);
    }
    if args.iter().any(|a| a == "--no-audio") {
        v["audio"] = json!(false);
    }
    let spec = spec_from(&v)?;
    if args.iter().any(|a| a == "--detach") {
        spawn(&spec)
    } else {
        run_blocking(&spec)
    }
}

// ---------- 녹화 프로세스 ----------

/// `--rec-worker <id>`
pub fn worker(args: &[String]) {
    let Some(id) = args.first().cloned() else { return };
    let r = worker_run(&id);
    if let Err(e) = r {
        metrics::log(&format!("agent rec {id} 실패: {e}"));
        let v = json!({"rec_id": id, "error": e});
        // 시작 전에 실패했으면 시작 쪽이, 시작 뒤면 결과 쪽이 읽는다
        if !file(&id, "status").exists() {
            write_json(&file(&id, "status"), &v);
        }
        write_json(&file(&id, "result"), &v);
    }
    std::process::exit(0);
}

fn worker_run(id: &str) -> Result<(), String> {
    let spec = read_json(&file(id, "spec")).and_then(|v| Spec::from_json(&v)).ok_or("녹화 설정을 읽지 못했어요")?;
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let stop_ev: HANDLE = unsafe { CreateEventW(None, true, false, &event_name(id)) }.map_err(|e| format!("멈춤 신호를 만들지 못했어요: {e}"))?;

    // 떠 있는 편집기가 녹화에 찍히지 않게
    let hidden = ipc::send_raw("hide") == Some(1);
    if hidden {
        unsafe {
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        }
    }
    let raw = dir().join(format!("{id}.raw.mp4"));
    let region = spec.region;
    let pending = recorder::prepare(recorder::monitor_of_rect(&region));
    let rec = match pending.start_to(region, Some(raw.clone())) {
        Ok(r) => r,
        Err(e) => {
            if hidden {
                let _ = ipc::send_raw("unhide");
            }
            return Err(format!("녹화를 시작하지 못했어요: {e}"));
        }
    };
    let eff = recorder::effective_region(&region);
    let t0 = handoff::unix_ms() as u64;
    write_json(
        &file(id, "status"),
        &json!({
            "rec_id": id, "state": "recording", "source": spec.source,
            "region": [eff.left, eff.top, util::rect_w(&eff), util::rect_h(&eff)],
            "seconds": spec.seconds, "started_unix_ms": t0,
        }),
    );
    metrics::log(&format!("agent rec {id}: start {} {:?} → {:?}", spec.source, eff, spec.to_json()));

    let limit = spec.seconds.unwrap_or(OPEN_ENDED_SECONDS).min(MAX_SECONDS);
    let by_signal = unsafe { WaitForSingleObject(stop_ev, (limit * 1000.0) as u32) } == WAIT_OBJECT_0;
    let st = rec.stop();
    unsafe {
        let _ = CloseHandle(stop_ev);
    }
    if hidden {
        let _ = ipc::send_raw("unhide");
    }
    metrics::log(&format!(
        "agent rec {id}: stop ({}) {:.2}s, {} frames, dropped {}, errors {}",
        if by_signal { "signal" } else { "time" },
        st.seconds,
        st.frames,
        st.dropped,
        st.errors
    ));

    let t = Instant::now();
    let mut result = convert(&spec, &raw)?;
    result["rec_id"] = json!(id);
    result["source"] = json!(spec.source);
    result["region"] = json!([eff.left, eff.top, util::rect_w(&eff), util::rect_h(&eff)]);
    result["recorded_sec"] = json!((st.seconds * 100.0).round() / 100.0);
    result["captured_frames"] = json!(st.frames);
    result["dropped_frames"] = json!(st.dropped);
    result["stopped_by"] = json!(if by_signal { "stop" } else { "seconds" });
    result["convert_ms"] = json!(metrics::ms(t).round());
    metrics::log(&format!("agent rec {id}: done {result}"));
    write_json(&file(id, "result"), &result);
    Ok(())
}

/// 상한 상자 안으로 비율을 지켜 줄인 크기 (키우지 않음, 짝수)
fn fit(w: u32, h: u32, max: Option<(u32, u32)>) -> (u32, u32) {
    let Some((mw, mh)) = max else { return (w, h) };
    let k = (mw as f64 / w as f64).min(mh as f64 / h as f64).min(1.0);
    if k >= 1.0 {
        return (w, h);
    }
    let even = |v: f64| ((v.round() as u32) & !1).max(16);
    (even(w as f64 * k), even(h as f64 * k))
}

/// 원본 MP4 → 요청한 형식·크기·fps
fn convert(spec: &Spec, raw: &Path) -> Result<Value, String> {
    let idx = Arc::new(video::build_index(raw).map_err(|e| format!("녹화 파일을 읽지 못했어요: {e}"))?);
    let (sw, sh) = (idx.w, idx.h);
    let (ow, oh) = fit(sw, sh, spec.max_size);
    let keep: Vec<usize> = (0..idx.frames.len()).collect();
    let list = export::schedule(&idx, &keep, 1.0, spec.fps, spec.kind);
    let duration = list.last().map(|l| (l.1 + l.2) as f64 / 1e7).unwrap_or(0.0);

    let out = match &spec.out {
        Some(p) => {
            if let Some(d) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(d).map_err(|e| format!("출력 폴더를 만들지 못했어요: {e}"))?;
            }
            p.clone()
        }
        None => {
            let d = recorder::videos_dir();
            let _ = std::fs::create_dir_all(&d);
            util::unique_path(&d, "rec", ext(spec.kind))
        }
    };
    let passthrough = spec.kind == Kind::Mp4 && spec.fps.is_none() && (ow, oh) == (sw, sh) && (spec.audio || !idx.has_audio);
    let made = if passthrough {
        raw.to_path_buf()
    } else {
        let plan = export::Plan {
            src: raw.to_path_buf(),
            kind: spec.kind,
            index: idx.clone(),
            keep,
            speed: 1.0,
            with_audio: spec.audio,
            out_w: ow,
            out_h: oh,
            annots: Vec::new(),
            fps: spec.fps,
        };
        let r = export::run_blocking(&plan, &AtomicU32::new(0), &AtomicBool::new(false));
        let made = r?;
        let _ = std::fs::remove_file(raw);
        made
    };
    let _ = std::fs::remove_file(&out);
    if std::fs::rename(&made, &out).is_err() {
        std::fs::copy(&made, &out).map_err(|e| format!("결과 파일을 {}로 옮기지 못했어요: {e}", out.display()))?;
        let _ = std::fs::remove_file(&made);
    }
    let fps_out = spec.fps.map(|f| match spec.kind {
        // GIF는 1/100초 단위로 반올림한 실제 값
        Kind::Gif => 100.0 / ((100.0 / f as f64).round().max(2.0)),
        Kind::Mp4 => f as f64,
    });
    Ok(json!({
        "path": out.display().to_string(),
        "format": ext(spec.kind),
        "width": ow, "height": oh,
        "source_size": [sw, sh],
        "scaled": (ow, oh) != (sw, sh),
        "frames": list.len(),
        "fps": fps_out.map(|f| (f * 100.0).round() / 100.0),
        "duration_sec": (duration * 100.0).round() / 100.0,
        "bytes": std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0),
        "audio": spec.kind == Kind::Mp4 && spec.audio && idx.has_audio && spec.fps.is_none(),
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn fit_never_upscales_and_keeps_even() {
        assert_eq!(super::fit(1280, 720, Some((1920, 1080))), (1280, 720));
        assert_eq!(super::fit(3840, 2160, Some((1920, 1080))), (1920, 1080));
        assert_eq!(super::fit(2560, 1080, Some((1920, 1080))), (1920, 810));
        assert_eq!(super::fit(1001, 999, None), (1001, 999));
    }
}

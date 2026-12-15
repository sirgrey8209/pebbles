//! MCP 서버 (`pb-zip.exe --mcp`, 표준입출력 JSON-RPC)
//!
//! 도구: extract(풀기) · compress(ZIP 만들기) · list(목록 보기). 창은 띄우지 않는다.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::extract::{self, Mode};
use crate::job::{Ctx, Progress, Prompt, msg};
use crate::util::{self, settings};

const INSTRUCTIONS: &str = "pb-zip: 압축 풀기·ZIP 만들기·목록 보기. 경로는 Windows 절대 경로. \
풀기 형식: zip(zipx) 7z rar tar gz bz2 xz zst lzma lz (tar.* 포함). 압축 안 파일 이름의 한국어·일본어·중국어 인코딩은 자동으로 맞춘다. \
extract 기본 동작(mode=smart): 압축 안 최상단 항목이 하나면 그 자리에, 여럿이면 압축 파일 이름의 폴더를 만들어 푼다. 같은 이름이 있으면 덮어쓰지 않고 '이름 (2)'로 만든다.";

/// MCP에서는 인자로 받은 암호 하나만 써 본다
struct ArgPrompt(Option<String>);

impl Prompt for ArgPrompt {
    fn ask(&self, _archive: &str, wrong: bool) -> crate::job::Result<String> {
        match (&self.0, wrong) {
            (Some(p), false) => Ok(p.clone()),
            (Some(_), true) => Err(msg("암호가 틀렸어요")),
            (None, _) => Err(msg("암호가 필요해요 (password 인자)")),
        }
    }
}

pub fn setup_command() -> String {
    let installed = crate::shell::installed_exe();
    let exe = if installed.exists() {
        installed.display().to_string()
    } else {
        std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "pb-zip.exe".into())
    };
    format!("claude mcp add --scope user pb-zip -- \"{exe}\" --mcp")
}

pub fn run() {
    // 클라이언트와 잇는 파이프를 자식 프로세스에 물려주지 않는다
    unsafe {
        use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if let Ok(h) = GetStdHandle(which)
                && !h.is_invalid()
            {
                let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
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
        let m: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                send(&mut out, &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}}));
                continue;
            }
        };
        let method = m["method"].as_str().unwrap_or("");
        let result: Option<Result<Value, (i64, String)>> = match method {
            "initialize" => Some(Ok(json!({
                "protocolVersion": m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "pb-zip", "version": util::VERSION},
                "instructions": INSTRUCTIONS,
            }))),
            "ping" => Some(Ok(json!({}))),
            "tools/list" => Some(Ok(json!({"tools": tools()}))),
            "tools/call" => Some(Ok(call(&m["params"]))),
            x if x.starts_with("notifications/") => None,
            _ => Some(Err((-32601, format!("모르는 메서드: {method}")))),
        };
        let Some(id) = m.get("id").cloned() else { continue };
        if let Some(r) = result {
            let resp = match r {
                Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                Err((code, e)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": e}}),
            };
            send(&mut out, &resp);
        }
    }
}

fn send(out: &mut impl Write, v: &Value) {
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn tools() -> Value {
    let pw = json!({"type": "string", "description": "암호 (암호 걸린 압축일 때)"});
    json!([
        {
            "name": "extract",
            "description": "압축 파일을 푼다. 결과 경로·파일 수·경고를 돌려준다.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "archive": {"type": "string", "description": "압축 파일 경로"},
                    "dest": {"type": "string", "description": "풀 폴더 (기본: 압축 파일이 있는 폴더)"},
                    "mode": {"type": "string", "enum": ["smart", "here", "folder"], "description": "smart(기본) | here: 항상 dest에 바로 | folder: 항상 압축 이름 폴더를 만들어서"},
                    "password": pw,
                },
                "required": ["archive"]
            }
        },
        {
            "name": "compress",
            "description": "파일·폴더를 ZIP 하나로 압축한다 (UTF-8 이름, 멀티코어). 이미 압축된 형식(jpg·mp4·zip 등)은 저장만 한다.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "paths": {"type": "array", "items": {"type": "string"}, "description": "압축할 파일·폴더 경로들 (같은 폴더 안에 있는 것을 권장)"},
                    "output": {"type": "string", "description": "만들 .zip 경로 (기본: 하나면 그 이름, 여럿이면 상위 폴더 이름). 이미 있으면 '이름 (2).zip'"},
                    "level": {"type": "integer", "minimum": 1, "maximum": 9, "description": "압축 수준 (기본: 옵션 창 설정, 처음엔 6)"},
                },
                "required": ["paths"]
            }
        },
        {
            "name": "list",
            "description": "압축 파일 안 목록을 본다 (풀지 않음). tar.gz 같은 스트림 형식은 끝까지 읽어야 해서 느릴 수 있다.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "archive": {"type": "string"},
                    "password": pw,
                    "limit": {"type": "integer", "description": "최대 항목 수 (기본 200)"},
                },
                "required": ["archive"]
            }
        }
    ])
}

fn call(p: &Value) -> Value {
    let name = p["name"].as_str().unwrap_or("");
    let a = &p["arguments"];
    let r = match name {
        "extract" => do_extract(a),
        "compress" => do_compress(a),
        "list" => do_list(a),
        _ => Err(msg(format!("모르는 도구: {name}"))),
    };
    match r {
        Ok(v) => json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}]}),
        Err(e) => json!({"content": [{"type": "text", "text": e.to_string()}], "isError": true}),
    }
}

fn path_arg(a: &Value, key: &str) -> crate::job::Result<PathBuf> {
    let s = a[key].as_str().ok_or_else(|| msg(format!("{key} 인자가 필요해요")))?;
    let p = PathBuf::from(s);
    if !p.is_absolute() {
        return Err(msg(format!("{key}는 절대 경로여야 해요")));
    }
    Ok(p)
}

fn do_extract(a: &Value) -> crate::job::Result<Value> {
    let archive = path_arg(a, "archive")?;
    let dest = a["dest"].as_str().map(PathBuf::from);
    let mode = match a["mode"].as_str().unwrap_or("smart") {
        "here" => Mode::Here,
        "folder" => Mode::Folder,
        _ => Mode::Smart,
    };
    let prog = Progress::default();
    let prompt = ArgPrompt(a["password"].as_str().map(str::to_string));
    let ctx = Ctx::new(&prog, &prompt);
    let o = extract::extract(&archive, dest.as_deref(), mode, &ctx)?;
    Ok(json!({"output": o.path.display().to_string(), "files": o.files, "warnings": o.warnings}))
}

fn do_compress(a: &Value) -> crate::job::Result<Value> {
    let paths: Vec<PathBuf> = a["paths"]
        .as_array()
        .ok_or_else(|| msg("paths 인자가 필요해요"))?
        .iter()
        .filter_map(|v| v.as_str().map(PathBuf::from))
        .collect();
    if paths.is_empty() || paths.iter().any(|p| !p.is_absolute()) {
        return Err(msg("paths는 절대 경로 목록이어야 해요"));
    }
    let output = a["output"].as_str().map(PathBuf::from);
    let level = a["level"].as_u64().map(|l| l.clamp(1, 9) as u32).unwrap_or_else(settings::level);
    let prog = Progress::default();
    let prompt = ArgPrompt(None);
    let ctx = Ctx::new(&prog, &prompt);
    let t = std::time::Instant::now();
    let o = crate::compress::compress(&paths, output, level, &ctx)?;
    let size = std::fs::metadata(&o.path).map(|m| m.len()).unwrap_or(0);
    Ok(json!({
        "output": o.path.display().to_string(),
        "files": o.files,
        "input_bytes": prog.total.load(std::sync::atomic::Ordering::Relaxed),
        "zip_bytes": size,
        "seconds": (t.elapsed().as_secs_f64() * 100.0).round() / 100.0,
        "warnings": o.warnings,
    }))
}

fn do_list(a: &Value) -> crate::job::Result<Value> {
    let archive = path_arg(a, "archive")?;
    let limit = a["limit"].as_u64().unwrap_or(200) as usize;
    let prog = Progress::default();
    let prompt = ArgPrompt(a["password"].as_str().map(str::to_string));
    let ctx = Ctx::new(&prog, &prompt);
    let (fmt, entries) = extract::list(&archive, &ctx)?;
    let total = entries.len();
    let size: u64 = entries.iter().map(|e| e.size).sum();
    let items: Vec<Value> = entries
        .iter()
        .take(limit)
        .map(|e| {
            let mut v = json!({"name": e.name, "size": e.size});
            if e.dir {
                v["dir"] = json!(true);
            }
            if e.encrypted {
                v["encrypted"] = json!(true);
            }
            v
        })
        .collect();
    Ok(json!({"format": fmt.name(), "entries": total, "total_size": size, "items": items, "truncated": total > limit}))
}

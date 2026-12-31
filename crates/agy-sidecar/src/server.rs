use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use agy_analytics::dismiss_tip;
use agy_core::redact_sensitive;
use agy_store::ObserverStore;
use anyhow::{Context, Result};
use chrono::Utc;
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use crate::delta::StepItem;
use crate::lease::{remove_lease, write_lease};
use crate::snapshot::{SnapshotParams, build_dashboard_snapshot, refresh_store_and_quota};

pub const MAX_ACTIVE_CONNECTIONS: usize = 32;
pub const MAX_REQUEST_BYTES: usize = 512 * 1024;
const EMBEDDED_UI_HTML: &str = include_str!("assets/observer.html");

#[derive(Debug, Clone)]
pub struct SidecarConfig {
    pub db_path: PathBuf,
    pub port: u16,
    pub token: Option<String>,
    pub conversation_id: Option<String>,
    pub sidecar_mode: bool,
}

impl SidecarConfig {
    pub fn from_env(
        db_path: PathBuf,
        port_override: Option<u16>,
        token_override: Option<String>,
        sidecar_mode: bool,
    ) -> Self {
        let port = port_override
            .or_else(|| {
                std::env::var("ANTIGRAVITY_SIDECAR_WEB_PORT")
                    .ok()
                    .and_then(|s| s.trim().parse::<u16>().ok())
            })
            .unwrap_or(0);
        let token = token_override
            .or_else(|| std::env::var("ANTIGRAVITY_SIDECAR_UI_TOKEN").ok())
            .filter(|s| !s.is_empty());
        let conversation_id = std::env::var("ANTIGRAVITY_CONVERSATION_ID")
            .ok()
            .filter(|s| !s.is_empty());
        Self {
            db_path,
            port,
            token,
            conversation_id,
            sidecar_mode,
        }
    }
}

/// Loads `crates/agy-sidecar/src/assets/observer.html`, allowing live iteration via `AGY_OBSERVER_APP_HTML`.
pub fn load_ui_html() -> String {
    if let Some(path) = std::env::var_os("AGY_OBSERVER_APP_HTML")
        && let Ok(text) = std::fs::read_to_string(path)
        && !text.is_empty()
    {
        return text;
    }
    EMBEDDED_UI_HTML.to_string()
}

/// Constant-time byte slice equality check for token verification.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff: u8 = if a.len() == b.len() { 0 } else { 1 };
    for i in 0..max_len {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= ab ^ bb;
    }
    diff == 0
}

/// Accepts only loopback Host headers (`127.0.0.1`, `localhost`, `[::1]`, `::1`, optional `:port`).
pub fn is_loopback_host(raw_host: &str) -> bool {
    let h = raw_host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return false;
    }
    let host_only = if let Some(rest) = h.strip_prefix('[') {
        let Some((inner, after)) = rest.split_once(']') else {
            return false;
        };
        if !after.is_empty() && !after.starts_with(':') {
            return false;
        }
        inner
    } else if h == "::1" {
        "::1"
    } else {
        h.split(':').next().unwrap_or("")
    };
    matches!(host_only, "127.0.0.1" | "localhost" | "::1")
}

struct SharedState {
    db_path: PathBuf,
    token: Option<String>,
    default_conv_id: Option<String>,
    sidecar_mode: bool,
    step_cache: Mutex<Option<(String, Vec<StepItem>)>>,
}

/// Runs the loopback HTTP sidecar server until the process terminates.
pub fn run_server(cfg: SidecarConfig) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", cfg.port))
        .with_context(|| format!("failed to bind 127.0.0.1:{}", cfg.port))?;
    let bound_port = listener.local_addr()?.port();

    let lease_dir = cfg
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let _ = write_lease(&lease_dir, bound_port, Utc::now().timestamp_millis());

    println!("[sidecar] listening on 127.0.0.1:{bound_port}");
    let _ = io::stdout().flush();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_hb = Arc::clone(&stop);
    let hb_dir = lease_dir.clone();
    let hb_handle = thread::spawn(move || {
        while !stop_hb.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(5));
            if stop_hb.load(Ordering::Relaxed) {
                break;
            }
            let _ = write_lease(&hb_dir, bound_port, Utc::now().timestamp_millis());
        }
    });

    let state = Arc::new(SharedState {
        db_path: cfg.db_path,
        token: cfg.token,
        default_conv_id: cfg.conversation_id,
        sidecar_mode: cfg.sidecar_mode,
        step_cache: Mutex::new(None),
    });

    let res = accept_loop(&listener, &state, &stop);
    stop.store(true, Ordering::Relaxed);
    remove_lease(&lease_dir);
    let _ = hb_handle.join();
    res
}

fn accept_loop(
    listener: &TcpListener,
    state: &Arc<SharedState>,
    stop: &Arc<AtomicBool>,
) -> Result<()> {
    let active_conns = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(mut stream) = incoming else {
            continue;
        };
        let prev = active_conns.fetch_add(1, Ordering::SeqCst);
        if prev >= MAX_ACTIVE_CONNECTIONS {
            active_conns.fetch_sub(1, Ordering::SeqCst);
            let _ = write_response(
                &mut stream,
                503,
                "Service Unavailable",
                "application/json",
                br#"{"error":"too many active connections"}"#,
            );
            continue;
        }
        let st = Arc::clone(state);
        let counter = Arc::clone(&active_conns);
        thread::spawn(move || {
            let _ = handle_connection(&mut stream, &st);
            counter.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

struct HttpRequest {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn parse_query_string(qs: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode_str(k).decode_utf8_lossy().to_string();
        let val = percent_decode_str(&v.replace('+', " "))
            .decode_utf8_lossy()
            .to_string();
        map.insert(key, val);
    }
    map
}

fn read_http_request(stream: &mut TcpStream) -> std::result::Result<Option<HttpRequest>, u16> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().map_err(|_| 500u16)?);
    let mut req_line = String::new();
    let n = reader.read_line(&mut req_line).map_err(|_| 400u16)?;
    if n == 0 {
        return Ok(None);
    }
    if req_line.len() > 8192 {
        return Err(413);
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().ok_or(400u16)?.to_string();
    let target = parts.next().ok_or(400u16)?;
    let (raw_path, qs) = target.split_once('?').unwrap_or((target, ""));
    let path = percent_decode_str(raw_path).decode_utf8_lossy().to_string();
    let query = parse_query_string(qs);

    let mut headers = HashMap::new();
    let mut header_bytes = req_line.len();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).map_err(|_| 400u16)?;
        if read == 0 {
            break;
        }
        header_bytes += read;
        if header_bytes > 65_536 {
            return Err(413);
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > MAX_REQUEST_BYTES {
        return Err(413);
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).map_err(|_| 400u16)?;
    }

    Ok(Some(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    }))
}

fn verify_token(state: &SharedState, req: &HttpRequest) -> bool {
    let Some(expected) = state.token.as_deref() else {
        return true;
    };
    if let Some(hdr) = req.headers.get("x-sidecar-token")
        && ct_eq(hdr.as_bytes(), expected.as_bytes())
    {
        return true;
    }
    if let Some(qtok) = req.query.get("token")
        && ct_eq(qtok.as_bytes(), expected.as_bytes())
    {
        return true;
    }
    false
}

fn inject_sidecar_shim(html: &str, state: &SharedState) -> String {
    let shim_obj = json!({
        "mode": "sidecar",
        "sidecarHost": state.sidecar_mode,
        "token": state.token.as_deref().unwrap_or(""),
        "conversationId": state.default_conv_id.as_deref().unwrap_or(""),
    });
    let safe_json = serde_json::to_string(&shim_obj)
        .unwrap_or_else(|_| "{}".to_string())
        .replace('<', "\\u003c");
    let tag =
        format!("<script>window.sidecar=Object.assign(window.sidecar||{{}},{safe_json});</script>");
    if let Some(pos) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + tag.len());
        out.push_str(&html[..pos]);
        out.push_str(&tag);
        out.push_str(&html[pos..]);
        out
    } else {
        format!("{tag}{html}")
    }
}

fn handle_connection(stream: &mut TcpStream, state: &SharedState) -> io::Result<()> {
    let req = match read_http_request(stream) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(()),
        Err(413) => {
            return write_response(
                stream,
                413,
                "Payload Too Large",
                "application/json",
                br#"{"error":"request body exceeds 512KB limit"}"#,
            );
        }
        Err(_) => {
            return write_response(
                stream,
                400,
                "Bad Request",
                "application/json",
                br#"{"error":"malformed request"}"#,
            );
        }
    };

    let host = req.headers.get("host").map(String::as_str).unwrap_or("");
    if !is_loopback_host(host) {
        return write_response(
            stream,
            403,
            "Forbidden",
            "application/json",
            br#"{"error":"non-loopback Host header rejected"}"#,
        );
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/healthz") => {
            write_response(stream, 200, "OK", "application/json", br#"{"ok":true}"#)
        }
        ("GET", "/") => {
            let html = inject_sidecar_shim(&load_ui_html(), state);
            write_response(
                stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
            )
        }
        ("GET", "/api/snapshot") => {
            if !verify_token(state, &req) {
                return write_response(
                    stream,
                    401,
                    "Unauthorized",
                    "application/json",
                    br#"{"error":"missing or invalid X-Sidecar-Token"}"#,
                );
            }
            let params = SnapshotParams {
                period: req.query.get("period").cloned().unwrap_or_default(),
                metric: req.query.get("metric").cloned().unwrap_or_default(),
                query: req.query.get("q").cloned(),
                conversation_id: req
                    .query
                    .get("conversation_id")
                    .cloned()
                    .or_else(|| state.default_conv_id.clone()),
                scope: req
                    .query
                    .get("scope")
                    .cloned()
                    .unwrap_or_else(|| "full".to_string()),
                step_revision: req.query.get("stepRevision").cloned(),
            };
            let result = (|| -> anyhow::Result<Vec<u8>> {
                let store = ObserverStore::open(&state.db_path)?;
                let cached = state.step_cache.lock().ok().and_then(|g| g.clone());
                let prev_ref = cached
                    .as_ref()
                    .map(|(rev, items)| (rev.as_str(), items.as_slice()));
                let (payload, new_rev, curr_steps) =
                    build_dashboard_snapshot(&store, &params, prev_ref)?;
                if let Ok(mut g) = state.step_cache.lock() {
                    *g = Some((new_rev, curr_steps));
                }
                Ok(serde_json::to_vec(&payload)?)
            })();
            match result {
                Ok(bytes) => write_response(stream, 200, "OK", "application/json", &bytes),
                Err(e) => {
                    let msg = redact_sensitive(&e.to_string());
                    let body = serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default();
                    write_response(
                        stream,
                        500,
                        "Internal Server Error",
                        "application/json",
                        &body,
                    )
                }
            }
        }
        ("POST", "/api/refresh") => {
            if !verify_token(state, &req) {
                return write_response(
                    stream,
                    401,
                    "Unauthorized",
                    "application/json",
                    br#"{"error":"missing or invalid X-Sidecar-Token"}"#,
                );
            }
            match ObserverStore::open(&state.db_path) {
                Ok(mut store) => {
                    refresh_store_and_quota(&mut store, true);
                    write_response(stream, 200, "OK", "application/json", br#"{"ok":true}"#)
                }
                Err(e) => {
                    let msg = redact_sensitive(&e.to_string());
                    let body = serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default();
                    write_response(
                        stream,
                        500,
                        "Internal Server Error",
                        "application/json",
                        &body,
                    )
                }
            }
        }
        ("POST", "/api/tips/dismiss") => {
            if !verify_token(state, &req) {
                return write_response(
                    stream,
                    401,
                    "Unauthorized",
                    "application/json",
                    br#"{"error":"missing or invalid X-Sidecar-Token"}"#,
                );
            }
            let Ok(val) = serde_json::from_slice::<Value>(&req.body) else {
                return write_response(
                    stream,
                    400,
                    "Bad Request",
                    "application/json",
                    br#"{"error":"invalid JSON body"}"#,
                );
            };
            let Some(key) = val
                .get("key")
                .and_then(Value::as_str)
                .filter(|k| !k.is_empty())
            else {
                return write_response(
                    stream,
                    400,
                    "Bad Request",
                    "application/json",
                    br#"{"error":"missing tip key"}"#,
                );
            };
            match ObserverStore::open(&state.db_path).and_then(|s| dismiss_tip(&s, key)) {
                Ok(()) => write_response(stream, 200, "OK", "application/json", br#"{"ok":true}"#),
                Err(e) => {
                    let msg = redact_sensitive(&e.to_string());
                    let body = serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default();
                    write_response(
                        stream,
                        500,
                        "Internal Server Error",
                        "application/json",
                        &body,
                    )
                }
            }
        }
        _ => write_response(
            stream,
            404,
            "Not Found",
            "application/json",
            br#"{"error":"not found"}"#,
        ),
    }
}

fn write_response(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::{
        ClientType, MeasurementKind, PARSER_VERSION, SessionRecord, SourceKind, SourceRecord,
        TurnRecord,
    };
    use tempfile::TempDir;

    fn http_call(port: u16, raw_req: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.write_all(raw_req.as_bytes()).expect("write");
        s.flush().expect("flush");
        let mut buf = String::new();
        s.read_to_string(&mut buf).expect("read");
        let code = buf
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        let body = buf
            .split_once("\r\n\r\n")
            .map(|(_, b)| b)
            .unwrap_or("")
            .to_string();
        (code, body)
    }

    fn seed_db(path: &Path) {
        let mut store = ObserverStore::open(path).expect("open db");
        let now_ms = Utc::now().timestamp_millis();
        let src_id = store
            .upsert_source(&SourceRecord {
                id: None,
                client_type: ClientType::Desktop,
                root_path: "/tmp/test-src".into(),
                account_label: "host".into(),
                last_seen_at: now_ms,
                status: "ok".into(),
            })
            .expect("source");
        store
            .upsert_session(&SessionRecord {
                conversation_id: "conv-1".into(),
                primary_source_id: src_id,
                client_surfaces: vec!["desktop".into()],
                account_label: "host".into(),
                title: Some("Sidecar test session".into()),
                workspace_uri: None,
                project_name: Some("agy-observer".into()),
                agent_name: None,
                parent_conversation_id: None,
                spawner_conversation_id: None,
                nesting_depth: 0,
                is_coordinator: false,
                started_at: Some(now_ms - 60_000),
                last_activity_at: Some(now_ms - 10_000),
                dominant_model: Some("model-x".into()),
                status: Some("done".into()),
            })
            .expect("session");
        let turns: Vec<TurnRecord> = (0..10)
            .map(|i| TurnRecord {
                conversation_id: "conv-1".into(),
                step_index: i,
                source_kind: SourceKind::ConvDb,
                timestamp_ms: Some(now_ms - 30_000 + i * 1000),
                hour_bucket: Some(chrono::Local::now().format("%Y-%m-%dT%H").to_string()),
                model_raw: Some("model-x".into()),
                model_canonical: Some("model-x".into()),
                model_enum: Some(100),
                new_input_tokens: Some(100),
                cache_read_tokens: Some(500),
                cache_creation_tokens: None,
                thinking_tokens: Some(10),
                candidate_tokens: Some(20),
                total_output_tokens: Some(30),
                context_max_tokens: None,
                ttft_ns: None,
                stream_ns: None,
                total_ns: None,
                decode_tps: None,
                tps_reject_reason: None,
                is_checkpoint: false,
                is_sidechain: false,
                is_image_gen: false,
                prompt_chars: Some(20),
                prompt_text: None,
                error_code: None,
                measurement_kind: MeasurementKind::Observed,
                parser_version: PARSER_VERSION,
            })
            .collect();
        store.upsert_turns_batch(&turns).expect("turns");
    }

    #[test]
    fn ct_eq_and_loopback_host_validation() {
        assert!(ct_eq(b"secret-123", b"secret-123"));
        assert!(!ct_eq(b"secret-123", b"secret-124"));
        assert!(!ct_eq(b"secret", b"secret-123"));

        assert!(is_loopback_host("127.0.0.1:8080"));
        assert!(is_loopback_host("localhost:3000"));
        assert!(is_loopback_host("[::1]:9090"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(!is_loopback_host("evil.example:8080"));
        assert!(!is_loopback_host("127.0.0.1.evil.com"));
        assert!(!is_loopback_host(""));
    }

    #[test]
    fn loopback_server_enforces_auth_host_and_step_delta() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("observer.db");
        seed_db(&db_path);

        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let state = Arc::new(SharedState {
            db_path: db_path.clone(),
            token: Some("tok-abc".into()),
            default_conv_id: Some("conv-1".into()),
            sidecar_mode: true,
            step_cache: Mutex::new(None),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let st_bg = Arc::clone(&state);
        let handle = thread::spawn(move || {
            let _ = accept_loop(&listener, &st_bg, &stop_bg);
        });

        // Healthcheck works without token
        let (code, body) = http_call(
            port,
            &format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert_eq!(code, 200);
        assert!(body.contains("true"));

        // Non-loopback Host rejected
        let (code, _) = http_call(port, "GET /healthz HTTP/1.1\r\nHost: evil.example\r\n\r\n");
        assert_eq!(code, 403);

        // Missing token rejected
        let (code, _) = http_call(
            port,
            &format!("GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert_eq!(code, 401);

        // First snapshot returns full steps
        let (code, body) = http_call(
            port,
            &format!(
                "GET /api/snapshot?conversation_id=conv-1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sidecar-Token: tok-abc\r\n\r\n"
            ),
        );
        assert_eq!(code, 200);
        let v1: Value = serde_json::from_str(&body).expect("json v1");
        let rev1 = v1["stepRevision"].as_str().expect("rev1").to_string();
        assert_eq!(v1["steps"].as_array().expect("steps").len(), 10);

        // Same revision returns stepsUnchanged
        let (code, body) = http_call(
            port,
            &format!(
                "GET /api/snapshot?conversation_id=conv-1&stepRevision={rev1} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sidecar-Token: tok-abc\r\n\r\n"
            ),
        );
        assert_eq!(code, 200);
        let v2: Value = serde_json::from_str(&body).expect("json v2");
        assert_eq!(v2["stepsUnchanged"], true);

        // Append 1 turn -> returns stepDelta
        {
            let mut store = ObserverStore::open(&db_path).expect("reopen");
            store
                .upsert_turns_batch(&[TurnRecord {
                    conversation_id: "conv-1".into(),
                    step_index: 10,
                    source_kind: SourceKind::ConvDb,
                    timestamp_ms: Some(Utc::now().timestamp_millis()),
                    hour_bucket: Some(chrono::Local::now().format("%Y-%m-%dT%H").to_string()),
                    model_raw: Some("model-x".into()),
                    model_canonical: Some("model-x".into()),
                    model_enum: Some(100),
                    new_input_tokens: Some(42),
                    cache_read_tokens: Some(0),
                    cache_creation_tokens: None,
                    thinking_tokens: Some(0),
                    candidate_tokens: Some(5),
                    total_output_tokens: Some(5),
                    context_max_tokens: None,
                    ttft_ns: None,
                    stream_ns: None,
                    total_ns: None,
                    decode_tps: None,
                    tps_reject_reason: None,
                    is_checkpoint: false,
                    is_sidechain: false,
                    is_image_gen: false,
                    prompt_chars: None,
                    prompt_text: None,
                    error_code: None,
                    measurement_kind: MeasurementKind::Observed,
                    parser_version: PARSER_VERSION,
                }])
                .expect("append turn");
        }
        let (code, body) = http_call(
            port,
            &format!(
                "GET /api/snapshot?conversation_id=conv-1&stepRevision={rev1} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sidecar-Token: tok-abc\r\n\r\n"
            ),
        );
        assert_eq!(code, 200);
        let v3: Value = serde_json::from_str(&body).expect("json v3");
        assert_eq!(v3["stepDelta"]["start"], 10);
        assert_eq!(v3["stepDelta"]["delete_count"], 0);
        assert_eq!(v3["stepDelta"]["insert"].as_array().expect("ins").len(), 1);

        // Dismiss tip works
        let payload = r#"{"key":"cache:test"}"#;
        let (code, _) = http_call(
            port,
            &format!(
                "POST /api/tips/dismiss HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Sidecar-Token: tok-abc\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            ),
        );
        assert_eq!(code, 200);

        stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", port));
        let _ = handle.join();
    }
}

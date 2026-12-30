use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use agy_analytics::export::{ExportFormat, export_models, export_overview, fmt_num};
use agy_analytics::{
    compute_all_forecasts, compute_kpi_summary, compute_model_breakdown, compute_session_detail,
    dismiss_tip,
};
use agy_core::{QuotaSnapshotRecord, redact_sensitive};
use agy_sidecar::lease::is_sidecar_lease_active;
use agy_sidecar::server::load_ui_html;
use agy_sidecar::snapshot::{
    SnapshotParams, build_dashboard_snapshot, parse_period_filter, refresh_store_and_quota,
};
use agy_store::ObserverStore;
use anyhow::Result;
use chrono::Utc;
use serde_json::{Value, json};

pub const APP_URI: &str = "ui://observer/app.html";
pub const APP_MIME: &str = "text/html;profile=mcp-app";
const QUOTA_LOOKBACK_DAYS: i64 = 8;

/// Detects whether our parent process is a one-shot headless `agy -p` / `--print` invocation.
/// Implemented without `unsafe` by reading `/proc/self/status` and `/proc/{ppid}/cmdline` on Linux.
#[cfg(target_os = "linux")]
pub fn is_oneshot_cli_parent() -> bool {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return false;
    };
    let ppid = status
        .lines()
        .find_map(|l| l.strip_prefix("PPid:").map(|v| v.trim().to_string()))
        .and_then(|s| s.parse::<u32>().ok());
    let Some(ppid) = ppid else {
        return false;
    };
    let Ok(bytes) = std::fs::read(format!("/proc/{ppid}/cmdline")) else {
        return false;
    };
    let args: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect();
    let is_agy = args.first().is_some_and(|bin| {
        let name = Path::new(bin)
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        name == "agy" || name == "antigravity" || name == "agy-cli"
    });
    is_agy && args.iter().any(|a| a == "-p" || a == "--print")
}

#[cfg(not(target_os = "linux"))]
pub fn is_oneshot_cli_parent() -> bool {
    false
}

pub struct McpServer {
    pub db_path: PathBuf,
    pub no_sync: bool,
    pub oneshot_guard: bool,
}

impl McpServer {
    pub fn new(db_path: PathBuf, no_sync: bool) -> Self {
        Self {
            db_path,
            no_sync,
            oneshot_guard: is_oneshot_cli_parent(),
        }
    }

    fn should_sync(&self, force_refresh: bool) -> bool {
        if self.no_sync || self.oneshot_guard {
            return false;
        }
        if force_refresh {
            return true;
        }
        let lease_dir = self.db_path.parent().unwrap_or_else(|| Path::new("."));
        !is_sidecar_lease_active(lease_dir, Utc::now().timestamp_millis())
    }

    /// Processes a single JSON-RPC 2.0 line. Returns `None` for notifications (no `id`).
    pub fn handle_jsonrpc_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                return Some(
                    json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("parse error: {e}") }
                    })
                    .to_string(),
                );
            }
        };

        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        // Notifications have no `id` and expect no response.
        let req_id = id?;

        let resp = match method {
            "initialize" => {
                let proto = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2025-11-21");
                Ok(json!({
                    "protocolVersion": proto,
                    "capabilities": {
                        "tools": {},
                        "resources": {}
                    },
                    "serverInfo": {
                        "name": "agy-observer",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }))
            }
            "ping" => Ok(json!({})),
            "resources/list" => Ok(json!({
                "resources": [
                    {
                        "uri": APP_URI,
                        "name": "AGY Observer Dashboard",
                        "description": "Theme-synced local usage analytics, heatmap, and quota forecast UI.",
                        "mimeType": APP_MIME,
                        "_meta": {
                            "ui": {
                                "prefersBorder": false
                            }
                        }
                    }
                ]
            })),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                if uri == APP_URI {
                    Ok(json!({
                        "contents": [
                            {
                                "uri": APP_URI,
                                "mimeType": APP_MIME,
                                "text": load_ui_html()
                            }
                        ]
                    }))
                } else {
                    Err((-32002, format!("resource not found: {uri}")))
                }
            }
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => self.handle_tool_call(&params),
            _ => Err((-32601, format!("method not found: {method}"))),
        };

        let out = match resp {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": req_id, "result": result }),
            Err((code, message)) => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": code, "message": message }
            }),
        };
        Some(out.to_string())
    }

    fn handle_tool_call(&self, params: &Value) -> std::result::Result<Value, (i32, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        let mut store = ObserverStore::open(&self.db_path)
            .map_err(|e| (-32000, redact_sensitive(&e.to_string())))?;

        match name {
            "open_observer" | "observer_get_snapshot" => {
                let force_refresh = args
                    .get("refresh")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if self.should_sync(force_refresh) {
                    refresh_store_and_quota(&mut store, force_refresh);
                }
                let snap_params = SnapshotParams {
                    period: args
                        .get("period")
                        .and_then(Value::as_str)
                        .unwrap_or("all")
                        .to_string(),
                    metric: args
                        .get("metric")
                        .and_then(Value::as_str)
                        .unwrap_or("total")
                        .to_string(),
                    query: args.get("query").and_then(Value::as_str).map(String::from),
                    conversation_id: args
                        .get("conversation_id")
                        .and_then(Value::as_str)
                        .map(String::from),
                    scope: "full".to_string(),
                    step_revision: None,
                };
                let (payload, _rev, _steps) = build_dashboard_snapshot(&store, &snap_params, None)
                    .map_err(|e| (-32000, redact_sensitive(&e.to_string())))?;

                let summary = if let Some(kpi) = payload.get("kpi") {
                    let s = kpi.get("sessions").and_then(Value::as_u64).unwrap_or(0);
                    let t = kpi.get("turns").and_then(Value::as_u64).unwrap_or(0);
                    format!("AGY Observer snapshot ready: {s} sessions, {t} turns.")
                } else {
                    "AGY Observer snapshot ready.".to_string()
                };
                Ok(json!({
                    "content": [{ "type": "text", "text": summary }],
                    "structuredContent": payload
                }))
            }
            "observer_dismiss_tip" => {
                let key = args
                    .get("key")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| (-32602, "missing required argument: key".to_string()))?;
                dismiss_tip(&store, key).map_err(|e| (-32000, redact_sensitive(&e.to_string())))?;
                Ok(json!({
                    "content": [{ "type": "text", "text": format!("Dismissed tip '{key}' for 14 days.") }],
                    "structuredContent": { "ok": true, "dismissed": key }
                }))
            }
            "get_quota_status" => {
                let force_refresh = args
                    .get("refresh")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if self.should_sync(force_refresh) {
                    refresh_store_and_quota(&mut store, force_refresh);
                }
                let now_ms = Utc::now().timestamp_millis();
                let since_8d = now_ms - QUOTA_LOOKBACK_DAYS * 24 * 3_600_000;
                let snaps = store
                    .load_quota_snapshots(None, Some(since_8d))
                    .map_err(|e| (-32000, redact_sensitive(&e.to_string())))?;
                let mut by_acct: HashMap<String, Vec<QuotaSnapshotRecord>> = HashMap::new();
                for s in snaps {
                    by_acct.entry(s.account_label.clone()).or_default().push(s);
                }
                let mut out_map = serde_json::Map::new();
                let mut text_lines = Vec::new();
                let mut accts: Vec<_> = by_acct.into_iter().collect();
                accts.sort_by(|a, b| a.0.cmp(&b.0));
                for (acct, list) in accts {
                    let forecasts = compute_all_forecasts(&list, now_ms, 0.10);
                    for f in &forecasts {
                        if f.disabled {
                            text_lines.push(format!("[{acct}] {}: DISABLED", f.display_label));
                        } else {
                            let pct = f.remaining_fraction.unwrap_or(0.0) * 100.0;
                            text_lines.push(format!(
                                "[{acct}] {}: {pct:.1}% ({})",
                                f.display_label,
                                f.status.as_str()
                            ));
                        }
                    }
                    out_map.insert(
                        acct,
                        serde_json::to_value(forecasts).unwrap_or_else(|_| json!([])),
                    );
                }
                let text = if text_lines.is_empty() {
                    "No quota snapshots recorded yet.".to_string()
                } else {
                    text_lines.join("\n")
                };
                Ok(json!({
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": { "accounts": out_map }
                }))
            }
            "get_session_telemetry" => {
                if self.should_sync(false) {
                    refresh_store_and_quota(&mut store, false);
                }
                let conv_id = args
                    .get("conversation_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty());
                let target_id = if let Some(cid) = conv_id {
                    cid.to_string()
                } else {
                    store
                        .connection()
                        .query_row(
                            "SELECT conversation_id FROM sessions ORDER BY COALESCE(last_activity_at, 0) DESC LIMIT 1",
                            [],
                            |r| r.get::<_, String>(0),
                        )
                        .map_err(|_| (-32000, "no sessions indexed yet".to_string()))?
                };
                let detail = compute_session_detail(&store, &target_id)
                    .map_err(|e| (-32000, redact_sensitive(&e.to_string())))?
                    .ok_or_else(|| (-32000, format!("no session matching '{target_id}'")))?;
                let txt = format!(
                    "Session {} ({})\nModel: {} | Turns: {} | Total tokens: {}",
                    detail.summary.conversation_id,
                    detail.summary.title.as_deref().unwrap_or("(untitled)"),
                    detail.summary.dominant_model.as_deref().unwrap_or("?"),
                    detail.summary.turns,
                    fmt_num(detail.summary.totals.total_tokens()),
                );
                Ok(json!({
                    "content": [{ "type": "text", "text": txt }],
                    "structuredContent": detail
                }))
            }
            "get_usage_report" => {
                if self.should_sync(false) {
                    refresh_store_and_quota(&mut store, false);
                }
                let period = args.get("period").and_then(Value::as_str).unwrap_or("all");
                let mut filter = parse_period_filter(period);
                if let Some(m) = args.get("model").and_then(Value::as_str) {
                    filter.model = Some(m.to_string());
                }
                if let Some(p) = args.get("project").and_then(Value::as_str) {
                    filter.project = Some(p.to_string());
                }
                let kpi = compute_kpi_summary(&store, &filter, None)
                    .map_err(|e| (-32000, redact_sensitive(&e.to_string())))?;
                let models = compute_model_breakdown(&store, &filter, None)
                    .map_err(|e| (-32000, redact_sensitive(&e.to_string())))?;
                let ov_md = export_overview(&kpi, ExportFormat::Markdown).unwrap_or_default();
                let mod_md = export_models(&models, ExportFormat::Markdown).unwrap_or_default();
                Ok(json!({
                    "content": [{ "type": "text", "text": format!("{ov_md}\n\n{mod_md}") }],
                    "structuredContent": { "kpi": kpi, "models": models }
                }))
            }
            other => Err((-32601, format!("unknown tool: {other}"))),
        }
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "open_observer",
            "title": "AGY Observer",
            "description": "Open the interactive AGY Observer usage, heatmap, and quota forecast dashboard.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "period": { "type": "string", "description": "Optional period: all, today, 7d, 14d, 30d" },
                    "conversation_id": { "type": "string", "description": "Optional conversation ID to focus" }
                }
            },
            "_meta": {
                "ui": { "resourceUri": APP_URI },
                "com.google.antigravity/ui": {
                    "entrypoints": [
                        { "type": "aux_pane", "title": "AGY Observer" },
                        { "type": "global", "title": "AGY Observer" }
                    ]
                }
            }
        },
        {
            "name": "get_quota_status",
            "title": "Get Quota Status",
            "description": "Return current Antigravity quota pools, remaining percentages, reset times, and burn-rate forecasts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "refresh": { "type": "boolean", "description": "Force live Language Server refresh" }
                }
            }
        },
        {
            "name": "get_session_telemetry",
            "title": "Get Session Telemetry",
            "description": "Return normalized token breakdown and step telemetry for a specific or most recent conversation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "conversation_id": { "type": "string", "description": "Explicit conversation ID or prefix (optional)" }
                }
            }
        },
        {
            "name": "get_usage_report",
            "title": "Get Usage Report",
            "description": "Return normalized KPI summary and per-model token breakdown.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "period": { "type": "string", "description": "all, today, 7d, 14d, or 30d" },
                    "model": { "type": "string", "description": "Optional canonical model filter" },
                    "project": { "type": "string", "description": "Optional project filter" }
                }
            }
        },
        {
            "name": "observer_get_snapshot",
            "title": "Observer Snapshot (App)",
            "description": "App-only snapshot endpoint for the embedded AGY Observer UI.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "period": { "type": "string" },
                    "metric": { "type": "string" },
                    "query": { "type": "string" },
                    "conversation_id": { "type": "string" },
                    "refresh": { "type": "boolean" }
                }
            },
            "_meta": {
                "ui": { "visibility": ["app"] }
            }
        },
        {
            "name": "observer_dismiss_tip",
            "title": "Dismiss Tip (App)",
            "description": "App-only tool to dismiss an optimization tip for 14 days.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "key": { "type": "string" }
                },
                "required": ["key"]
            },
            "_meta": {
                "ui": { "visibility": ["app"] }
            }
        }
    ])
}

/// Runs the stdio JSON-RPC 2.0 MCP server loop until EOF.
/// Never writes non-protocol text to stdout.
pub fn run_stdio(db_path: PathBuf, no_sync: bool) -> Result<()> {
    let mut server = McpServer::new(db_path, no_sync);
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if let Some(resp) = server.handle_jsonrpc_line(&line) {
            writeln!(stdout, "{resp}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::{
        ClientType, MeasurementKind, PARSER_VERSION, SessionRecord, SourceKind, SourceRecord,
        TurnRecord,
    };
    use tempfile::TempDir;

    fn seed_db(path: &Path) {
        let mut store = ObserverStore::open(path).expect("open");
        let now_ms = Utc::now().timestamp_millis();
        let src_id = store
            .upsert_source(&SourceRecord {
                id: None,
                client_type: ClientType::Desktop,
                root_path: "/tmp/mcp-test".into(),
                account_label: "host".into(),
                last_seen_at: now_ms,
                status: "ok".into(),
            })
            .expect("source");
        store
            .upsert_session(&SessionRecord {
                conversation_id: "sess-mcp-1".into(),
                primary_source_id: src_id,
                client_surfaces: vec!["desktop".into()],
                account_label: "host".into(),
                title: Some("MCP integration session".into()),
                workspace_uri: None,
                project_name: Some("agy-observer".into()),
                agent_name: None,
                parent_conversation_id: None,
                spawner_conversation_id: None,
                nesting_depth: 0,
                is_coordinator: false,
                started_at: Some(now_ms - 60_000),
                last_activity_at: Some(now_ms - 5_000),
                dominant_model: Some("model-alpha".into()),
                status: Some("done".into()),
            })
            .expect("session");
        store
            .upsert_turns_batch(&[TurnRecord {
                conversation_id: "sess-mcp-1".into(),
                step_index: 1,
                source_kind: SourceKind::ConvDb,
                timestamp_ms: Some(now_ms - 10_000),
                hour_bucket: Some(chrono::Local::now().format("%Y-%m-%dT%H").to_string()),
                model_raw: Some("model-alpha".into()),
                model_canonical: Some("model-alpha".into()),
                model_enum: Some(100),
                new_input_tokens: Some(500),
                cache_read_tokens: Some(1_500),
                cache_creation_tokens: None,
                thinking_tokens: Some(50),
                candidate_tokens: Some(100),
                total_output_tokens: Some(150),
                context_max_tokens: None,
                ttft_ns: None,
                stream_ns: None,
                total_ns: None,
                decode_tps: None,
                tps_reject_reason: None,
                is_checkpoint: false,
                is_sidechain: false,
                is_image_gen: false,
                prompt_chars: Some(25),
                prompt_text: None,
                error_code: None,
                measurement_kind: MeasurementKind::Observed,
                parser_version: PARSER_VERSION,
            }])
            .expect("turn");
        store
            .insert_quota_snapshots(&[QuotaSnapshotRecord {
                account_label: "host".into(),
                timestamp_ms: now_ms - 5_000,
                group_name: "Pool A".into(),
                bucket_id: "pool-a-5h".into(),
                window_label: "5h".into(),
                remaining_fraction: Some(0.75),
                reset_time_ms: Some(now_ms + 3_600_000),
                disabled: false,
                tier_name: Some("Plan X".into()),
                tier_multiplier: None,
                source_kind: SourceKind::Rpc,
            }])
            .expect("quota");
    }

    fn call(srv: &mut McpServer, req: Value) -> Value {
        let out = srv
            .handle_jsonrpc_line(&req.to_string())
            .expect("expected response");
        serde_json::from_str(&out).expect("valid json")
    }

    #[test]
    fn full_mcp_handshake_resources_and_tools() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("observer.db");
        seed_db(&db_path);
        let mut srv = McpServer {
            db_path,
            no_sync: true,
            oneshot_guard: true,
        };

        // Initialize
        let init = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-21" } }),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "agy-observer");

        // Notification produces no output
        assert!(
            srv.handle_jsonrpc_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );

        // Resources list & read
        let rlist = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }),
        );
        assert_eq!(rlist["result"]["resources"][0]["uri"], APP_URI);
        assert_eq!(rlist["result"]["resources"][0]["mimeType"], APP_MIME);

        let rread = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/read", "params": { "uri": APP_URI } }),
        );
        assert!(
            rread["result"]["contents"][0]["text"]
                .as_str()
                .expect("html")
                .contains("AGY Observer")
        );

        // Tools list (all 6 present + entrypoints on open_observer + app visibility on app-only)
        let tlist = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list" }),
        );
        let tools = tlist["result"]["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 6);
        let eps = tools[0]["_meta"]["com.google.antigravity/ui"]["entrypoints"]
            .as_array()
            .expect("entrypoints");
        assert_eq!(eps.len(), 2);

        // Tool calls
        let open = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "open_observer", "arguments": {} } }),
        );
        assert_eq!(open["result"]["structuredContent"]["kpi"]["turns"], 1);

        let q = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "get_quota_status", "arguments": {} } }),
        );
        assert!(
            q["result"]["content"][0]["text"]
                .as_str()
                .expect("txt")
                .contains("Pool A")
        );

        let st = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "get_session_telemetry", "arguments": {} } }),
        );
        assert_eq!(
            st["result"]["structuredContent"]["summary"]["conversation_id"],
            "sess-mcp-1"
        );

        let rep = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": { "name": "get_usage_report", "arguments": { "period": "7d" } } }),
        );
        assert_eq!(rep["result"]["structuredContent"]["kpi"]["sessions"], 1);

        let snap = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": { "name": "observer_get_snapshot", "arguments": {} } }),
        );
        assert!(snap["result"]["structuredContent"]["stepRevision"].is_string());

        let dis = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": { "name": "observer_dismiss_tip", "arguments": { "key": "cache:x" } } }),
        );
        assert_eq!(dis["result"]["structuredContent"]["ok"], true);

        // Errors
        let unk = call(
            &mut srv,
            json!({ "jsonrpc": "2.0", "id": 11, "method": "nope/method" }),
        );
        assert_eq!(unk["error"]["code"], -32601);

        let bad = srv
            .handle_jsonrpc_line("{not-json")
            .expect("parse err response");
        let bad_v: Value = serde_json::from_str(&bad).expect("json");
        assert_eq!(bad_v["error"]["code"], -32700);
    }
}

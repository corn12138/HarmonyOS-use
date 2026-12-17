//! ArkWeb / H5 调试诊断（Batch C & D）：受控 `hdc fport` 本机回环、RFC 6455 WebSocket CDP 采集与允许列表脱敏。

use crate::diagnose::{EvidenceItem, Gap, Verdict, WebDiagnoseSpec};
use crate::error::HmError;
use crate::hdc::Hdc;
use crate::redact::redact_text;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

const MAX_HTTP_BYTES: usize = 256 * 1024;
const MAX_WS_FRAME_BYTES: usize = 512 * 1024;
const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebState {
    Ok,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebRuntimeException {
    pub nav_seq: u32,
    pub exception_kind: String,
    pub script_path: String,
    pub line: u32,
    pub column: u32,
    pub frames: Vec<WebStackFrame>,
    pub source_mapped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebStackFrame {
    pub function_name: String,
    pub script_path: String,
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebNetworkRecord {
    pub nav_seq: u32,
    pub request_id: String,
    pub method: String,
    pub route: String,
    pub redirect_hops: u32,
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    pub business_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebViewportSnapshot {
    pub label: String,
    pub test_id: String,
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub css_rect: Option<CssRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visual_viewport: Option<VisualViewportInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_bottom_css_px: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overflow_bottom_css_px: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_target: Option<HitTargetInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_mismatch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computed_style: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_web_bounds_device_px: Option<(i32, i32, i32, i32)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CssRect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VisualViewportInfo {
    pub offset_left: f64,
    pub offset_top: f64,
    pub page_left: f64,
    pub page_top: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    pub dpr: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HitTargetInfo {
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub is_target: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebBridgeEvent {
    pub action_id: String,
    pub bridge_id: String,
    pub ok: bool,
    pub result_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebDiagnosticsSummary {
    pub state: WebState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub origin: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_matched: Option<bool>,
    pub navigation_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<String>,
    pub domains: BTreeMap<String, Value>,
    pub exceptions: Vec<WebRuntimeException>,
    pub console_errors: Vec<String>,
    pub requests: Vec<WebNetworkRecord>,
    pub layouts: Vec<WebViewportSnapshot>,
    pub bridge_events: Vec<WebBridgeEvent>,
}

/// 仅在本次新建 fport 映射且退出时远端身份仍一致时自动移除。
pub struct FportGuard {
    hdc: Hdc,
    target: Option<String>,
    local_spec: String,
    remote_spec: String,
    created_by_us: bool,
}

impl Drop for FportGuard {
    fn drop(&mut self) {
        if !self.created_by_us {
            return;
        }
        let mut ls_args: Vec<&str> = Vec::new();
        if let Some(t) = self.target.as_deref() {
            ls_args.extend(["-t", t]);
        }
        ls_args.extend(["fport", "ls"]);
        if let Ok(listing) = self.hdc.run(&ls_args) {
            let still_same = parse_fport_pairs(&listing)
                .iter()
                .any(|(l, r)| l == &self.local_spec && r == &self.remote_spec);
            if !still_same {
                return;
            }
        }
        let mut rm_args: Vec<&str> = Vec::new();
        if let Some(t) = self.target.as_deref() {
            rm_args.extend(["-t", t]);
        }
        rm_args.extend(["fport", "rm", &self.local_spec, &self.remote_spec]);
        let _ = self.hdc.run(&rm_args);
    }
}

pub fn parse_fport_pairs(raw: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for line in raw.lines() {
        let toks: Vec<&str> = line
            .split_whitespace()
            .filter(|t| t.starts_with("tcp:") || t.starts_with("localabstract:"))
            .collect();
        if toks.len() >= 2 {
            pairs.push((toks[0].to_string(), toks[1].to_string()));
        }
    }
    pairs
}

#[derive(Debug, Clone, Deserialize)]
struct CdpTarget {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: Option<String>,
}

pub fn normalize_path(path: &str) -> String {
    let no_qf = path.split(['?', '#']).next().unwrap_or("/");
    let trimmed = no_qf.trim();
    if trimmed.is_empty() || trimmed == "/" {
        "/".into()
    } else {
        trimmed.trim_end_matches('/').to_string()
    }
}

pub fn parse_origin_and_path(url: &str) -> Option<(String, String)> {
    let trimmed = url.trim();
    let scheme_len = if trimmed.starts_with("https://") {
        8
    } else if trimmed.starts_with("http://") {
        7
    } else {
        return None;
    };
    let rest = &trimmed[scheme_len..];
    let slash = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..slash];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let origin = format!("{}{authority}", &trimmed[..scheme_len]);
    let tail = &rest[slash..];
    let raw_path = if tail.starts_with('/') { tail } else { "/" };
    Some((origin, normalize_path(raw_path)))
}

pub fn sanitize_route_template(url: &str, allowed_origin: &str, allowed_routes: &[String]) -> String {
    let Some((origin, path)) = parse_origin_and_path(url) else {
        return "<invalid-url>".into();
    };
    if origin != allowed_origin {
        return "<cross-origin>".into();
    }
    if !allowed_routes.is_empty() {
        for tpl in allowed_routes {
            if route_matches_template(&path, tpl) {
                return tpl.clone();
            }
        }
        return "<unlisted-route>".into();
    }
    let segs: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|seg| {
            let lower = seg.to_ascii_lowercase();
            if lower.contains("secret") || lower.contains("token") || lower.contains("nevershare") {
                ":redacted".into()
            } else if seg.bytes().all(|b| b.is_ascii_digit())
                || (seg.len() >= 16
                    && seg
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() || b == b'-'))
            {
                ":id".into()
            } else {
                seg.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                    .take(48)
                    .collect()
            }
        })
        .collect();
    if segs.is_empty() {
        "/".into()
    } else {
        format!("/{}", segs.join("/"))
    }
}

fn route_matches_template(path: &str, tpl: &str) -> bool {
    let p_norm = normalize_path(path);
    let t_norm = normalize_path(tpl);
    let p_segs: Vec<&str> = p_norm.split('/').filter(|s| !s.is_empty()).collect();
    let t_segs: Vec<&str> = t_norm.split('/').filter(|s| !s.is_empty()).collect();
    if p_segs.len() != t_segs.len() {
        return false;
    }
    p_segs
        .iter()
        .zip(&t_segs)
        .all(|(p, t)| t.starts_with(':') || *t == "*" || p == t)
}

fn select_unique_page_target<'a>(
    targets: &'a [CdpTarget],
    spec: &WebDiagnoseSpec,
) -> Result<&'a CdpTarget, &'static str> {
    let want_path = normalize_path(&spec.path);
    let pages: Vec<&CdpTarget> = targets.iter().filter(|t| t.kind == "page").collect();
    if pages.is_empty() {
        return Err("target_not_found");
    }
    let mut exact = Vec::new();
    let mut saw_other_origin = false;
    for t in &pages {
        if let Some((origin, path)) = parse_origin_and_path(&t.url) {
            if origin == spec.origin && path == want_path {
                exact.push(*t);
            } else if origin != spec.origin {
                saw_other_origin = true;
            }
        }
    }
    match exact.as_slice() {
        [one] => Ok(*one),
        [] if saw_other_origin => Err("outside_allowed_origin"),
        [] => Err("target_not_found"),
        _ => Err("ambiguous_target"),
    }
}

fn validate_loopback_ws_url(ws_url: &str, expected_port: u16) -> Result<String, &'static str> {
    let rest = ws_url
        .trim()
        .strip_prefix("ws://")
        .ok_or("invalid_debugger_url")?;
    let slash = rest.find('/').ok_or("invalid_debugger_url")?;
    let host_port = &rest[..slash];
    let path = &rest[slash..];
    if path.contains(['\r', '\n', ' ', '@']) {
        return Err("invalid_debugger_url");
    }
    let expected_a = format!("127.0.0.1:{expected_port}");
    let expected_b = format!("localhost:{expected_port}");
    if host_port != expected_a && host_port != expected_b {
        return Err("non_loopback_or_port_mismatch");
    }
    Ok(path.to_string())
}

// ---- 纯协议状态机（支持进程内回放测试与真实 WebSocket 共用）----

#[derive(Default)]
struct InFlightReq {
    nav_seq: u32,
    method: String,
    route: String,
    redirect_hops: u32,
    start_ts_s: Option<f64>,
    http_status: Option<u16>,
    failed_reason: Option<String>,
    end_ts_s: Option<f64>,
}

pub struct CdpReplayState {
    pub spec: WebDiagnoseSpec,
    pub main_frame_id: String,
    pub current_loader_id: String,
    pub nav_seq: u32,
    pub paused_reason: Option<String>,
    pub navigation_aborted: bool,
    pub expected_build: Option<String>,
    pub observed_build: Option<String>,
    pub build_matched: Option<bool>,
    pub valid_contexts: BTreeSet<i64>,
    pub stale_contexts: BTreeSet<i64>,
    context_history_evicted: bool,
    pub exceptions: Vec<WebRuntimeException>,
    pub console_errors: Vec<String>,
    in_flight: BTreeMap<(u32, String), InFlightReq>,
    pub completed_order: Vec<(u32, String)>,
    pub bridge_events: Vec<WebBridgeEvent>,
    pub layouts: Vec<WebViewportSnapshot>,
}

impl CdpReplayState {
    pub fn new(spec: WebDiagnoseSpec, main_frame_id: String, loader_id: String) -> Self {
        let expected_build = spec.expected_build.clone();
        Self {
            spec,
            main_frame_id,
            current_loader_id: loader_id,
            nav_seq: 1,
            paused_reason: None,
            navigation_aborted: false,
            expected_build,
            observed_build: None,
            build_matched: None,
            valid_contexts: BTreeSet::new(),
            stale_contexts: BTreeSet::new(),
            context_history_evicted: false,
            exceptions: Vec::new(),
            console_errors: Vec::new(),
            in_flight: BTreeMap::new(),
            completed_order: Vec::new(),
            bridge_events: Vec::new(),
            layouts: Vec::new(),
        }
    }

    pub fn set_observed_build(&mut self, build: Option<String>) {
        self.observed_build = build
            .filter(|s| !s.trim().is_empty())
            .map(|s| redact_text(s.trim(), &[]));
        self.build_matched = match (&self.expected_build, &self.observed_build) {
            (Some(exp), Some(obs)) => Some(exp == obs),
            _ => None,
        };
    }

    pub fn ingest_bridge_events(&mut self, arr: &[Value]) {
        if self.paused_reason.is_some() {
            return;
        }
        for item in arr {
            let Some(action_id) = item["action_id"].as_str().filter(|s| is_safe_code(s)) else {
                continue;
            };
            let Some(bridge_id) = item["bridge_id"].as_str().filter(|s| is_safe_code(s)) else {
                continue;
            };
            let Some(ok) = item["ok"].as_bool() else { continue };
            let code = item["result_code"]
                .as_str()
                .filter(|s| is_safe_code(s))
                .unwrap_or(if ok { "OK" } else { "REJECTED" });
            let ev = WebBridgeEvent {
                action_id: action_id.to_string(),
                bridge_id: bridge_id.to_string(),
                ok,
                result_code: code.to_string(),
            };
            if !self
                .bridge_events
                .iter()
                .any(|x| x.action_id == ev.action_id && x.bridge_id == ev.bridge_id)
            {
                self.bridge_events.push(ev);
            }
        }
    }

    pub fn ingest_geometry(
        &mut self,
        label: &str,
        val: &Value,
        host_bounds: Option<(i32, i32, i32, i32)>,
    ) {
        if self.paused_reason.is_some() {
            return;
        }
        let Some(test_id) = self.spec.test_id.clone() else { return };
        if !val.is_object() {
            return;
        }
        let found = val["found"].as_bool().unwrap_or(false);
        let css_rect = val.get("rect").and_then(|r| {
            Some(CssRect {
                left: r["left"].as_f64()?,
                top: r["top"].as_f64()?,
                right: r["right"].as_f64()?,
                bottom: r["bottom"].as_f64()?,
                width: r["width"].as_f64()?,
                height: r["height"].as_f64()?,
            })
        });
        let visual_viewport = val.get("viewport").and_then(|v| {
            Some(VisualViewportInfo {
                offset_left: v["offsetLeft"].as_f64().unwrap_or(0.0),
                offset_top: v["offsetTop"].as_f64().unwrap_or(0.0),
                page_left: v["pageLeft"].as_f64().unwrap_or(0.0),
                page_top: v["pageTop"].as_f64().unwrap_or(0.0),
                width: v["width"].as_f64()?,
                height: v["height"].as_f64()?,
                scale: v["scale"].as_f64().unwrap_or(1.0),
                dpr: v["dpr"].as_f64().unwrap_or(1.0),
                scroll_x: v["scrollX"].as_f64().unwrap_or(0.0),
                scroll_y: v["scrollY"].as_f64().unwrap_or(0.0),
            })
        });
        let visible_bottom = visual_viewport
            .as_ref()
            .map(|vv| round2(vv.offset_top + vv.height));
        let overflow_bottom = match (&css_rect, visible_bottom) {
            (Some(r), Some(vb)) => Some(round2((r.bottom - vb).max(0.0))),
            _ => None,
        };
        let hit_target = val.get("hit").filter(|h| h.is_object()).map(|h| HitTargetInfo {
            tag: h["tag"]
                .as_str()
                .unwrap_or("unknown")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(24)
                .collect(),
            test_id: h["testId"].as_str().filter(|s| is_safe_code(s)).map(str::to_string),
            id: h["id"].as_str().filter(|s| is_safe_code(s)).map(str::to_string),
            is_target: h["isTarget"].as_bool().unwrap_or(false),
        });
        // 没有实测 hit_target 时不得声称遮挡（hit_mismatch 置为 None）。
        let hit_mismatch = hit_target.as_ref().map(|h| !h.is_target);
        let computed_style = val.get("style").filter(|s| s.is_object()).map(|s| {
            json!({
                "display": safe_css_token(s["display"].as_str()),
                "visibility": safe_css_token(s["visibility"].as_str()),
                "pointer_events": safe_css_token(s["pointerEvents"].as_str()),
                "position": safe_css_token(s["position"].as_str()),
                "z_index": safe_css_token(s["zIndex"].as_str()),
            })
        });
        self.layouts.push(WebViewportSnapshot {
            label: label.to_string(),
            test_id,
            found,
            css_rect,
            visual_viewport,
            visible_bottom_css_px: visible_bottom,
            overflow_bottom_css_px: overflow_bottom,
            hit_target,
            hit_mismatch,
            computed_style,
            host_web_bounds_device_px: host_bounds,
        });
    }

    pub fn ingest_cdp_event(&mut self, method: &str, params: &Value) {
        if method == "Page.frameNavigated" {
            let frame = &params["frame"];
            let is_subframe = frame.get("parentId").is_some_and(|v| !v.is_null())
                || frame["id"].as_str().is_some_and(|id| id != self.main_frame_id);
            if is_subframe {
                return;
            }
            self.nav_seq += 1;
            if let Some(lid) = frame["loaderId"].as_str() {
                self.current_loader_id = lid.to_string();
            }
            self.stale_contexts.extend(self.valid_contexts.iter().copied());
            self.valid_contexts.clear();
            let url = frame["url"].as_str().unwrap_or("");
            match parse_origin_and_path(url) {
                Some((origin, _)) if origin == self.spec.origin => {
                    self.paused_reason = None;
                }
                _ => {
                    self.paused_reason = Some("navigated_outside_allowed_origin".into());
                }
            }
            return;
        }

        if self.paused_reason.is_some() {
            return;
        }

        match method {
            "Page.loadingFailed" => {
                let is_main = params["type"]
                    .as_str()
                    .is_none_or(|t| t.eq_ignore_ascii_case("Document"));
                if is_main
                    && (params["canceled"].as_bool() == Some(true)
                        || params["errorText"].as_str().is_some_and(|s| !s.is_empty()))
                {
                    self.navigation_aborted = true;
                }
            }
            "Runtime.executionContextCreated" => {
                let ctx = &params["context"];
                let cid = ctx["id"].as_i64().unwrap_or(0);
                let frame_id = ctx["auxData"]["frameId"].as_str();
                if cid > 0 {
                    if frame_id == Some(self.main_frame_id.as_str()) {
                        self.valid_contexts.insert(cid);
                    } else if frame_id.is_some() {
                        self.stale_contexts.insert(cid);
                    }
                }
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let cid = details["executionContextId"].as_i64().unwrap_or(0);
                if self.context_rejected(cid) {
                    return;
                }
                if cid > 0 && !self.valid_contexts.is_empty() && !self.valid_contexts.contains(&cid)
                {
                    return;
                }
                let kind = details["exception"]["className"]
                    .as_str()
                    .or_else(|| details["text"].as_str())
                    .map(sanitize_exception_kind)
                    .unwrap_or_else(|| "Error".into());
                let raw_url = details["url"].as_str().unwrap_or("");
                let script_path = sanitize_script_path(raw_url, &self.spec.origin);
                let line = details["lineNumber"].as_u64().unwrap_or(0) as u32;
                let column = details["columnNumber"].as_u64().unwrap_or(0) as u32;
                let mut frames = Vec::new();
                if let Some(arr) = details["stackTrace"]["callFrames"].as_array() {
                    for f in arr.iter().take(8) {
                        let furl = f["url"].as_str().unwrap_or("");
                        if parse_origin_and_path(furl)
                            .is_some_and(|(o, _)| o == self.spec.origin)
                        {
                            frames.push(WebStackFrame {
                                function_name: sanitize_fn_name(
                                    f["functionName"].as_str().unwrap_or(""),
                                ),
                                script_path: sanitize_script_path(furl, &self.spec.origin),
                                line: f["lineNumber"].as_u64().unwrap_or(0) as u32,
                                column: f["columnNumber"].as_u64().unwrap_or(0) as u32,
                            });
                        }
                    }
                }
                self.exceptions.push(WebRuntimeException {
                    nav_seq: self.nav_seq,
                    exception_kind: kind,
                    script_path,
                    line,
                    column,
                    frames,
                    source_mapped: false,
                    error_code: None,
                });
            }
            "Runtime.consoleAPICalled" => {
                if params["type"].as_str() != Some("error") {
                    return;
                }
                let cid = params["executionContextId"].as_i64().unwrap_or(0);
                if self.context_rejected(cid) {
                    return;
                }
                if let Some(code) = params["args"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|v| v["value"].as_str())
                    .filter(|s| is_safe_code(s))
                {
                    self.console_errors.push(code.to_string());
                }
            }
            "Network.requestWillBeSent" => {
                if !self.accepts_network_event(params) {
                    return;
                }
                let Some(req_id) = params["requestId"].as_str() else { return };
                let url = params["request"]["url"].as_str().unwrap_or("");
                let method_s = params["request"]["method"]
                    .as_str()
                    .unwrap_or("GET")
                    .chars()
                    .filter(char::is_ascii_alphabetic)
                    .take(10)
                    .collect();
                let route =
                    sanitize_route_template(url, &self.spec.origin, &self.spec.allowed_routes);
                let key = (self.nav_seq, req_id.to_string());
                let is_redirect = params.get("redirectResponse").is_some_and(|v| v.is_object());
                let entry = self.in_flight.entry(key.clone()).or_insert_with(|| {
                    self.completed_order.push(key);
                    InFlightReq {
                        nav_seq: self.nav_seq,
                        method: method_s,
                        route: route.clone(),
                        redirect_hops: 0,
                        start_ts_s: params["timestamp"].as_f64(),
                        http_status: None,
                        failed_reason: None,
                        end_ts_s: None,
                    }
                });
                if is_redirect {
                    entry.redirect_hops += 1;
                    entry.route = route;
                }
            }
            "Network.responseReceived" => {
                if !self.accepts_network_event(params) {
                    return;
                }
                let Some(req_id) = params["requestId"].as_str() else { return };
                let key = (self.nav_seq, req_id.to_string());
                if let Some(entry) = self.in_flight.get_mut(&key) {
                    entry.http_status = params["response"]["status"].as_u64().map(|s| s as u16);
                    entry.end_ts_s = params["timestamp"].as_f64().or(entry.end_ts_s);
                }
            }
            "Network.loadingFinished" => {
                let Some(req_id) = params["requestId"].as_str() else { return };
                let key = (self.nav_seq, req_id.to_string());
                if let Some(entry) = self.in_flight.get_mut(&key) {
                    entry.end_ts_s = params["timestamp"].as_f64().or(entry.end_ts_s);
                }
            }
            "Network.loadingFailed" => {
                let Some(req_id) = params["requestId"].as_str() else { return };
                let key = (self.nav_seq, req_id.to_string());
                if let Some(entry) = self.in_flight.get_mut(&key) {
                    let err_txt = params["errorText"].as_str().unwrap_or("network_error");
                    entry.failed_reason = Some(sanitize_net_error(err_txt));
                    entry.end_ts_s = params["timestamp"].as_f64().or(entry.end_ts_s);
                }
            }
            _ => {}
        }
    }

    fn context_rejected(&self, id: i64) -> bool {
        id > 0 && (self.stale_contexts.contains(&id)
            || (self.context_history_evicted && !self.valid_contexts.contains(&id)))
    }

    fn accepts_network_event(&self, params: &Value) -> bool {
        if let Some(fid) = params["frameId"].as_str() {
            if fid != self.main_frame_id {
                return false;
            }
        }
        if let Some(lid) = params["loaderId"].as_str() {
            if !self.current_loader_id.is_empty() && lid != self.current_loader_id {
                return false;
            }
        }
        true
    }

    // The live collector has already copied events into its bounded evidence buffer.
    // Keep late network callbacks and bridge deduplication scoped to recent entries.
    pub(crate) fn trim_live_history(
        &mut self,
        keep: usize,
        seen: &mut BTreeSet<(u32, String, String)>,
    ) -> bool {
        let mut incomplete = false;
        let count = self.completed_order.len().saturating_sub(keep);
        for key in self.completed_order.drain(..count) {
            if let Some(req) = self.in_flight.remove(&key) {
                incomplete |= req.http_status.is_none() && req.failed_reason.is_none();
            }
        }
        if count > 0 {
            seen.retain(|(seq, id, _)| self.in_flight.contains_key(&(*seq, id.clone())));
        }
        self.console_errors.drain(..self.console_errors.len().saturating_sub(keep));
        if self.bridge_events.len() > keep {
            self.bridge_events.drain(..self.bridge_events.len() - keep);
            incomplete = true;
        }
        for contexts in [&mut self.valid_contexts, &mut self.stale_contexts] {
            while contexts.len() > keep {
                contexts.pop_first();
                self.context_history_evicted = true;
                incomplete = true;
            }
        }
        incomplete
    }

    pub fn finalize_requests(&self) -> Vec<WebNetworkRecord> {
        let has_verified_biz = !self.bridge_events.is_empty();
        let mut out = Vec::new();
        for key in &self.completed_order {
            let Some(r) = self.in_flight.get(key) else { continue };
            let category = if r.failed_reason.is_some() {
                "network_failed"
            } else if r.http_status.is_some_and(|s| s >= 400) {
                "http_error"
            } else if r.http_status.is_some() {
                "http_ok"
            } else {
                "pending"
            };
            let elapsed_ms = match (r.start_ts_s, r.end_ts_s) {
                (Some(a), Some(b)) if b >= a => Some(((b - a) * 1000.0).round() as u64),
                _ => None,
            };
            out.push(WebNetworkRecord {
                nav_seq: r.nav_seq,
                request_id: key.1.clone(),
                method: r.method.clone(),
                route: r.route.clone(),
                redirect_hops: r.redirect_hops,
                category: category.into(),
                http_status: r.http_status,
                failure_reason: r.failed_reason.clone(),
                elapsed_ms,
                business_verified: category == "http_ok" && has_verified_biz,
            });
        }
        out
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn is_safe_code(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 48
        && !s.to_ascii_lowercase().contains("secret")
        && !s.to_ascii_lowercase().contains("nevershare")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn safe_css_token(v: Option<&str>) -> Value {
    match v {
        Some(s) if !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) => {
            json!(s)
        }
        _ => Value::Null,
    }
}

fn sanitize_exception_kind(raw: &str) -> String {
    let head = raw.split([':', ' ', '\n']).next().unwrap_or("Error");
    let cleaned: String = head.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(36).collect();
    if cleaned.is_empty()
        || cleaned.to_ascii_lowercase().contains("secret")
        || cleaned.to_ascii_lowercase().contains("nevershare")
    {
        "Error".into()
    } else {
        cleaned
    }
}

fn sanitize_fn_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'))
        .take(48)
        .collect();
    if cleaned.is_empty()
        || cleaned.to_ascii_lowercase().contains("secret")
        || cleaned.to_ascii_lowercase().contains("nevershare")
    {
        "<anonymous>".into()
    } else {
        cleaned
    }
}

fn sanitize_script_path(url: &str, allowed_origin: &str) -> String {
    match parse_origin_and_path(url) {
        Some((origin, path)) if origin == allowed_origin => sanitize_route_template(&format!("{origin}{path}"), allowed_origin, &[]),
        _ => "<inline-or-external>".into(),
    }
}

fn sanitize_net_error(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
        .take(48)
        .collect();
    if cleaned.is_empty() || cleaned.to_ascii_lowercase().contains("secret") {
        "network_error".into()
    } else {
        cleaned
    }
}

// ---- 本机回环 HTTP + RFC 6455 WebSocket 活跃连接 ----

pub struct ActiveWebSession {
    _fport: Option<FportGuard>,
    ws: WsClient,
    pub target_id: String,
    pub state: CdpReplayState,
    pub domains: BTreeMap<String, Value>,
    pub gaps: Vec<Gap>,
    next_id: u64,
    started_mono: Instant,
}

impl ActiveWebSession {
    #[allow(clippy::result_large_err)]
    pub fn connect(
        hdc: Option<&Hdc>,
        target: Option<&str>,
        verified_pids: &[u32],
        spec: &WebDiagnoseSpec,
        started_mono: Instant,
    ) -> Result<Self, (WebDiagnosticsSummary, Vec<Gap>)> {
        let fail = |reason: &str| -> (WebDiagnosticsSummary, Vec<Gap>) {
            let gap = Gap {
                source: "web".into(),
                reason: reason.into(),
                step: None,
            };
            (
                WebDiagnosticsSummary {
                    state: WebState::Unavailable,
                    reason: Some(reason.into()),
                    origin: spec.origin.clone(),
                    path: normalize_path(&spec.path),
                    target_id: None,
                    expected_build: spec.expected_build.clone(),
                    observed_build: None,
                    build_matched: None,
                    navigation_count: 0,
                    paused_reason: None,
                    domains: BTreeMap::new(),
                    exceptions: Vec::new(),
                    console_errors: Vec::new(),
                    requests: Vec::new(),
                    layouts: Vec::new(),
                    bridge_events: Vec::new(),
                },
                vec![gap],
            )
        };

        let Some(hdc) = hdc else {
            return Err(fail("hdc_unavailable"));
        };
        if verified_pids.is_empty() {
            return Err(fail("host_instance_unverified"));
        }

        // 在 /proc/net/unix 查找属于已验证宿主 PID 的 ArkWeb 调试端点。
        let unix_raw = hdc
            .shell(target, "cat /proc/net/unix")
            .map_err(|_| fail("proc_unix_unavailable"))?;
        let mut matched_sockets: Vec<String> = Vec::new();
        for pid in verified_pids {
            let needle = format!("webview_devtools_remote_{pid}");
            if unix_raw.lines().any(|l| {
                l.split_whitespace()
                    .last()
                    .is_some_and(|p| p.trim_start_matches('@') == needle)
            }) && !matched_sockets.contains(&needle)
            {
                matched_sockets.push(needle);
            }
        }
        let socket_name = match matched_sockets.as_slice() {
            [] => return Err(fail("web_debugging_disabled")),
            [one] => one.clone(),
            _ => return Err(fail("ambiguous_host_sockets")),
        };

        let remote_spec = format!("localabstract:{socket_name}");
        let (port, guard) = setup_fport(hdc, target, &remote_spec).map_err(fail)?;

        // 本机回环 HTTP 目标发现（禁止重定向与外部地址）。
        let targets = match http_get_targets(port) {
            Ok(t) => t,
            Err(reason) => {
                drop(guard);
                return Err(fail(reason));
            }
        };
        let chosen = match select_unique_page_target(&targets, spec) {
            Ok(c) => c,
            Err(reason) => {
                drop(guard);
                return Err(fail(reason));
            }
        };
        let Some(raw_ws_url) = chosen.ws_url.as_deref() else {
            drop(guard);
            return Err(fail("missing_debugger_url"));
        };
        let ws_path = match validate_loopback_ws_url(raw_ws_url, port) {
            Ok(p) => p,
            Err(reason) => {
                drop(guard);
                return Err(fail(reason));
            }
        };
        let ws = match WsClient::connect(port, &ws_path) {
            Ok(w) => w,
            Err(reason) => {
                drop(guard);
                return Err(fail(reason));
            }
        };

        let mut sess = Self {
            _fport: Some(guard),
            ws,
            target_id: chosen.id.clone(),
            state: CdpReplayState::new(spec.clone(), "main".into(), String::new()),
            domains: BTreeMap::new(),
            gaps: Vec::new(),
            next_id: 1,
            started_mono,
        };
        sess.handshake();
        Ok(sess)
    }

    fn handshake(&mut self) {
        if let Ok(res) = self.call("Page.getFrameTree", json!({})) {
            let frame = &res["frameTree"]["frame"];
            if let Some(fid) = frame["id"].as_str() {
                self.state.main_frame_id = fid.to_string();
            }
            if let Some(lid) = frame["loaderId"].as_str() {
                self.state.current_loader_id = lid.to_string();
            }
            if let Some(url) = frame["url"].as_str() {
                if parse_origin_and_path(url).is_none_or(|(o, _)| o != self.state.spec.origin) {
                    self.state.paused_reason = Some("navigated_outside_allowed_origin".into());
                }
            }
        }
        for (domain, method) in [
            ("page", "Page.enable"),
            ("runtime", "Runtime.enable"),
            ("network", "Network.enable"),
        ] {
            match self.call(method, json!({})) {
                Ok(_) => {
                    let ack_ms = self.started_mono.elapsed().as_millis() as u64;
                    self.domains.insert(
                        domain.into(),
                        json!({"enabled": true, "ack_mono_ms": ack_ms}),
                    );
                }
                Err(reason) => {
                    self.domains.insert(
                        domain.into(),
                        json!({"enabled": false, "reason": reason}),
                    );
                    self.gaps.push(Gap {
                        source: format!("web.{domain}"),
                        reason: "domain_unsupported".into(),
                        step: None,
                    });
                }
            }
        }
        self.probe_build_and_bridge();
    }

    pub fn check_subscription_timing(&mut self, first_action_mono_ms: u64) {
        for (domain, info) in &self.domains {
            if let Some(ack) = info["ack_mono_ms"].as_u64() {
                if ack > first_action_mono_ms {
                    let g = Gap {
                        source: format!("web.{domain}"),
                        reason: "late_subscription".into(),
                        step: None,
                    };
                    if !self.gaps.contains(&g) {
                        self.gaps.push(g);
                    }
                }
            }
        }
    }

    pub fn probe_build_and_bridge(&mut self) {
        if self.state.paused_reason.is_some() {
            return;
        }
        let expr = "/* __HM_BUILD_probe__ */ (() => ({ build_id: (document.documentElement && document.documentElement.dataset && document.documentElement.dataset.hmBuildId) || globalThis.__HM_BUILD_ID__ || null, events: Array.isArray(globalThis.__HM_DIAG_EVENTS__) ? globalThis.__HM_DIAG_EVENTS__.slice(0, 32) : [] }))()";
        if let Ok(res) = self.call(
            "Runtime.evaluate",
            json!({"expression": expr, "returnByValue": true}),
        ) {
            let val = &res["result"]["value"];
            if self.state.observed_build.is_none() {
                self.state
                    .set_observed_build(val["build_id"].as_str().map(str::to_string));
            }
            if let Some(arr) = val["events"].as_array() {
                self.state.ingest_bridge_events(arr);
            }
        }
    }

    pub fn probe_geometry(&mut self, label: &str, host_bounds: Option<(i32, i32, i32, i32)>) {
        if self.state.paused_reason.is_some() {
            return;
        }
        let Some(test_id) = self.state.spec.test_id.clone() else { return };
        let lit = serde_json::to_string(&test_id).unwrap_or_else(|_| "\"\"".into());
        let expr = format!(
            "/* __HM_GEOM_probe__ */ (() => {{ const tid = {lit}; const el = document.querySelector(`[data-testid=${{JSON.stringify(tid)}}]`) || document.getElementById(tid); if (!el) return {{ found: false }}; const r = el.getBoundingClientRect(); const vv = window.visualViewport; const cx = r.left + r.width / 2; const cy = r.top + r.height / 2; const topEl = document.elementFromPoint ? document.elementFromPoint(cx, cy) : null; const cs = window.getComputedStyle ? window.getComputedStyle(el) : null; return {{ found: true, rect: {{ left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }}, viewport: {{ offsetLeft: vv ? vv.offsetLeft : 0, offsetTop: vv ? vv.offsetTop : 0, pageLeft: vv ? vv.pageLeft : window.scrollX, pageTop: vv ? vv.pageTop : window.scrollY, width: vv ? vv.width : window.innerWidth, height: vv ? vv.height : window.innerHeight, scale: vv ? vv.scale : 1, dpr: window.devicePixelRatio || 1, scrollX: window.scrollX || 0, scrollY: window.scrollY || 0 }}, hit: topEl ? {{ tag: (topEl.tagName || '').toLowerCase(), testId: (topEl.dataset && topEl.dataset.testid) || null, id: topEl.id || null, isTarget: topEl === el || el.contains(topEl) }} : null, style: cs ? {{ display: cs.display, visibility: cs.visibility, pointerEvents: cs.pointerEvents, position: cs.position, zIndex: cs.zIndex }} : null }}; }})()"
        );
        if let Ok(res) = self.call(
            "Runtime.evaluate",
            json!({"expression": expr, "returnByValue": true}),
        ) {
            self.state
                .ingest_geometry(label, &res["result"]["value"], host_bounds);
        }
    }

    pub fn drain_pending(&mut self) {
        while let Some(msg) = self.ws.try_read_json(Duration::from_millis(25)) {
            if let Some(method) = msg["method"].as_str() {
                self.state.ingest_cdp_event(method, &msg["params"]);
            }
        }
        if self.ws.closed {
            let g = Gap {
                source: "web".into(),
                reason: "cdp_disconnected".into(),
                step: None,
            };
            if !self.gaps.contains(&g) {
                self.gaps.push(g);
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, &'static str> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"id": id, "method": method, "params": params});
        self.ws.send_text(&req.to_string())?;
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            let Some(msg) = self.ws.try_read_json(Duration::from_millis(100)) else {
                if self.ws.closed {
                    return Err("cdp_disconnected");
                }
                continue;
            };
            if let Some(ev_method) = msg["method"].as_str() {
                self.state.ingest_cdp_event(ev_method, &msg["params"]);
                continue;
            }
            if msg["id"].as_u64() == Some(id) {
                if msg.get("error").is_some_and(|e| !e.is_null()) {
                    return Err("domain_unsupported");
                }
                return Ok(msg["result"].clone());
            }
        }
        Err("cdp_timeout")
    }

    pub fn finish(
        mut self,
        evidence_out: &mut Vec<EvidenceItem>,
        next_seq: &mut u64,
    ) -> (WebDiagnosticsSummary, Vec<Gap>, Option<(Verdict, &'static str)>) {
        self.drain_pending();
        self.probe_build_and_bridge();
        let _ = self.ws.close();

        if self.state.navigation_aborted {
            self.gaps.push(Gap {
                source: "web.page".into(),
                reason: "navigation_aborted".into(),
                step: None,
            });
        }
        if let Some(pr) = &self.state.paused_reason {
            self.gaps.push(Gap {
                source: "web.page".into(),
                reason: pr.clone(),
                step: None,
            });
        }
        if self.state.build_matched == Some(false) {
            self.gaps.push(Gap {
                source: "web.build".into(),
                reason: "build_mismatch_no_sourcemap".into(),
                step: None,
            });
        }

        let requests = self.state.finalize_requests();
        let mono = self.started_mono.elapsed().as_millis() as u64;

        for exc in &self.state.exceptions {
            *next_seq += 1;
            evidence_out.push(EvidenceItem {
                seq: *next_seq,
                step: None,
                source: "web.runtime".into(),
                action: None,
                outcome: None,
                value: None,
                detail: Some(json!(exc)),
                host_mono_ms: mono,
                source_ts_ms: None,
                source_clock: Some("host_monotonic".into()),
                candidate: false,
                post_hoc: false,
            });
        }
        for req in &requests {
            *next_seq += 1;
            evidence_out.push(EvidenceItem {
                seq: *next_seq,
                step: None,
                source: "web.network".into(),
                action: None,
                outcome: None,
                value: req.http_status.map(|s| json!(s)),
                detail: Some(json!(req)),
                host_mono_ms: mono,
                source_ts_ms: None,
                source_clock: Some("host_monotonic".into()),
                candidate: false,
                post_hoc: false,
            });
        }
        for lay in &self.state.layouts {
            *next_seq += 1;
            evidence_out.push(EvidenceItem {
                seq: *next_seq,
                step: None,
                source: "web.layout".into(),
                action: None,
                outcome: None,
                value: lay.overflow_bottom_css_px.map(|v| json!(v)),
                detail: Some(json!(lay)),
                host_mono_ms: mono,
                source_ts_ms: None,
                source_clock: Some("host_monotonic".into()),
                candidate: false,
                post_hoc: false,
            });
        }
        for bev in &self.state.bridge_events {
            *next_seq += 1;
            evidence_out.push(EvidenceItem {
                seq: *next_seq,
                step: None,
                source: "web.bridge".into(),
                action: None,
                outcome: None,
                value: Some(json!(bev.ok)),
                detail: Some(json!(bev)),
                host_mono_ms: mono,
                source_ts_ms: None,
                source_clock: Some("host_monotonic".into()),
                candidate: false,
                post_hoc: false,
            });
        }

        let mut web_override: Option<(Verdict, &'static str)> = None;
        if self.state.bridge_events.iter().any(|b| !b.ok) {
            web_override = Some((Verdict::Fail, "business"));
        } else if !self.state.exceptions.is_empty() {
            web_override = Some((Verdict::Fail, "web.runtime"));
        } else if requests
            .iter()
            .any(|r| r.category == "network_failed" || r.category == "http_error")
        {
            web_override = Some((Verdict::Fail, "web.network"));
        } else if self.state.layouts.iter().any(|l| {
            l.overflow_bottom_css_px.is_some_and(|px| px > 0.0) || l.hit_mismatch == Some(true)
        }) {
            web_override = Some((Verdict::Fail, "web.layout"));
        }

        let web_state = if self.gaps.is_empty() {
            WebState::Ok
        } else {
            WebState::Partial
        };

        let summary = WebDiagnosticsSummary {
            state: web_state,
            reason: self.state.paused_reason.clone(),
            origin: self.state.spec.origin,
            path: normalize_path(&self.state.spec.path),
            target_id: Some(self.target_id),
            expected_build: self.state.expected_build,
            observed_build: self.state.observed_build,
            build_matched: self.state.build_matched,
            navigation_count: self.state.nav_seq,
            paused_reason: self.state.paused_reason,
            domains: self.domains,
            exceptions: self.state.exceptions,
            console_errors: self.state.console_errors,
            requests,
            layouts: self.state.layouts,
            bridge_events: self.state.bridge_events,
        };
        (summary, self.gaps, web_override)
    }
}

fn setup_fport(
    hdc: &Hdc,
    target: Option<&str>,
    remote_spec: &str,
) -> Result<(u16, FportGuard), &'static str> {
    let mut ls_args: Vec<&str> = Vec::new();
    if let Some(t) = target {
        ls_args.extend(["-t", t]);
    }
    ls_args.extend(["fport", "ls"]);
    if let Ok(existing) = hdc.run(&ls_args) {
        for (local, remote) in parse_fport_pairs(&existing) {
            if remote == remote_spec {
                if let Some(port) = local
                    .strip_prefix("tcp:")
                    .and_then(|p| p.parse::<u16>().ok())
                    .filter(|&p| p > 0)
                {
                    return Ok((
                        port,
                        FportGuard {
                            hdc: hdc.clone(),
                            target: target.map(str::to_string),
                            local_spec: local,
                            remote_spec: remote,
                            created_by_us: false,
                        },
                    ));
                }
            }
        }
    }

    for _ in 0..3 {
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .map_err(|_| "loopback_bind_failed")?;
        let local_spec = format!("tcp:{port}");
        let mut args: Vec<&str> = Vec::new();
        if let Some(t) = target {
            args.extend(["-t", t]);
        }
        args.extend(["fport", &local_spec, remote_spec]);
        if let Ok(out) = hdc.run(&args) {
            let lower = out.to_ascii_lowercase();
            if !lower.contains("fail") && !lower.contains("error") {
                return Ok((
                    port,
                    FportGuard {
                        hdc: hdc.clone(),
                        target: target.map(str::to_string),
                        local_spec,
                        remote_spec: remote_spec.to_string(),
                        created_by_us: true,
                    },
                ));
            }
        }
    }
    Err("fport_failed")
}

fn http_get_targets(port: u16) -> Result<Vec<CdpTarget>, &'static str> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).map_err(|_| "connect_failed")?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
    let req = format!(
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).map_err(|_| "http_write_failed")?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MAX_HTTP_BYTES {
                    return Err("http_response_too_large");
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(_) => return Err("http_read_failed"),
        }
    }
    let raw = String::from_utf8_lossy(&buf);
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("invalid_http_response")?;
    let status_line = head.lines().next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("invalid_http_status")?;
    if (300..400).contains(&code) {
        return Err("redirect_rejected");
    }
    if code != 200 {
        return Err("http_non_200");
    }
    serde_json::from_str::<Vec<CdpTarget>>(body.trim()).map_err(|_| "invalid_targets_json")
}

// ---- RFC 6455 WebSocket Loopback Client ----

struct WsClient {
    stream: TcpStream,
    buf: Vec<u8>,
    pub closed: bool,
    mask_seed: u64,
}

impl WsClient {
    fn connect(port: u16, path: &str) -> Result<Self, &'static str> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(1500))
            .map_err(|_| "ws_connect_failed")?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));

        let seed = crate::lease::now_ms() ^ (u64::from(std::process::id()) << 16);
        let mut nonce = [0u8; 16];
        for (i, b) in nonce.iter_mut().enumerate() {
            *b = ((seed.wrapping_mul(6364136223846793005).wrapping_add(i as u64 * 17)) >> 24) as u8;
        }
        let key = b64_encode(&nonce);
        let expected_accept = ws_accept_key(&key);

        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).map_err(|_| "ws_handshake_write_failed")?;

        let mut buf = Vec::with_capacity(1024);
        let mut tmp = [0u8; 1024];
        let header_end = loop {
            let n = stream.read(&mut tmp).map_err(|_| "ws_handshake_read_failed")?;
            if n == 0 {
                return Err("ws_handshake_eof");
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                break pos;
            }
            if buf.len() > 16384 {
                return Err("ws_handshake_too_large");
            }
        };
        let head = String::from_utf8_lossy(&buf[..header_end]);
        let mut lines = head.lines();
        let first = lines.next().unwrap_or("");
        if !first.starts_with("HTTP/1.1 101") {
            return Err("ws_upgrade_rejected");
        }
        let mut accept_ok = false;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("sec-websocket-accept")
                    && v.trim() == expected_accept
                {
                    accept_ok = true;
                }
            }
        }
        if !accept_ok {
            return Err("ws_invalid_accept");
        }
        let leftover = buf[header_end + 4..].to_vec();
        Ok(Self {
            stream,
            buf: leftover,
            closed: false,
            mask_seed: seed ^ 0x9e37_79b9_7f4a_7c15,
        })
    }

    fn next_mask(&mut self) -> [u8; 4] {
        self.mask_seed = self
            .mask_seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.mask_seed >> 32).to_be_bytes()[4..8]
            .try_into()
            .unwrap_or([0x12, 0x34, 0x56, 0x78])
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), &'static str> {
        if self.closed {
            return Err("cdp_disconnected");
        }
        let mask = self.next_mask();
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x80 | (opcode & 0x0F));
        let n = payload.len();
        if n < 126 {
            frame.push(0x80 | (n as u8));
        } else if n < 65536 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(n as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(*b ^ mask[i % 4]);
        }
        self.stream.write_all(&frame).map_err(|_| {
            self.closed = true;
            "cdp_disconnected"
        })
    }

    fn send_text(&mut self, text: &str) -> Result<(), &'static str> {
        self.send_frame(0x1, text.as_bytes())
    }

    fn close(&mut self) -> Result<(), &'static str> {
        if !self.closed {
            let _ = self.send_frame(0x8, &[]);
            self.closed = true;
        }
        Ok(())
    }

    fn try_read_json(&mut self, timeout: Duration) -> Option<Value> {
        if self.closed {
            return None;
        }
        let _ = self.stream.set_read_timeout(Some(timeout));
        let mut assembled: Option<Vec<u8>> = None;
        loop {
            if let Some((fin, opcode, payload, consumed)) = parse_ws_frame(&self.buf) {
                self.buf.drain(..consumed);
                match opcode {
                    0x8 => {
                        let _ = self.send_frame(0x8, &[]);
                        self.closed = true;
                        return None;
                    }
                    0x9 => {
                        let _ = self.send_frame(0xA, &payload);
                        continue;
                    }
                    0xA => continue,
                    0x1 => {
                        if fin {
                            return serde_json::from_slice(&payload).ok();
                        }
                        assembled = Some(payload);
                    }
                    0x0 => {
                        if let Some(acc) = assembled.as_mut() {
                            if acc.len() + payload.len() <= MAX_WS_FRAME_BYTES {
                                acc.extend_from_slice(&payload);
                            }
                            if fin {
                                let bytes = assembled.take()?;
                                return serde_json::from_slice(&bytes).ok();
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.closed = true;
                    return None;
                }
                Ok(n) => {
                    if self.buf.len() + n > MAX_WS_FRAME_BYTES * 2 {
                        self.closed = true;
                        return None;
                    }
                    self.buf.extend_from_slice(&chunk[..n]);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return None;
                }
                Err(_) => {
                    self.closed = true;
                    return None;
                }
            }
        }
    }
}

fn parse_ws_frame(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let fin = (buf[0] & 0x80) != 0;
    let opcode = buf[0] & 0x0F;
    let masked = (buf[1] & 0x80) != 0;
    let mut pos = 2usize;
    let len = match buf[1] & 0x7F {
        126 => {
            if buf.len() < 4 {
                return None;
            }
            pos = 4;
            u16::from_be_bytes([buf[2], buf[3]]) as usize
        }
        127 => {
            if buf.len() < 10 {
                return None;
            }
            pos = 10;
            u64::from_be_bytes(buf[2..10].try_into().ok()?) as usize
        }
        n => n as usize,
    };
    if len > MAX_WS_FRAME_BYTES {
        return Some((true, 0x8, Vec::new(), buf.len()));
    }
    let mask_len = if masked { 4 } else { 0 };
    if buf.len() < pos + mask_len + len {
        return None;
    }
    let mut payload = buf[pos + mask_len..pos + mask_len + len].to_vec();
    if masked {
        let m = &buf[pos..pos + 4];
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Some((fin, opcode, payload, pos + mask_len + len))
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn ws_accept_key(sec_key: &str) -> String {
    let mut input = Vec::with_capacity(sec_key.len() + WS_GUID.len());
    input.extend_from_slice(sec_key.as_bytes());
    input.extend_from_slice(WS_GUID);
    b64_encode(&sha1(&input))
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, h) in [h0, h1, h2, h3, h4].into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&h.to_be_bytes());
    }
    out
}

fn b64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn is_debuggable_bm_json(v: &Value) -> Result<(), &'static str> {
    let app_info = v.get("applicationInfo");
    let debug_flag = app_info
        .and_then(|a| a.get("debug"))
        .and_then(Value::as_bool)
        .or_else(|| v.get("debug").and_then(Value::as_bool));
    let provision = app_info
        .and_then(|a| a.get("appProvisionType"))
        .and_then(Value::as_str)
        .or_else(|| v.get("appProvisionType").and_then(Value::as_str));
    if debug_flag == Some(false) || provision == Some("release") {
        return Err("host_not_debug_build");
    }
    Ok(())
}

pub fn check_bundle_debuggable(hdc: Option<&Hdc>, target: Option<&str>, bundle: &str) -> Result<(), &'static str> {
    let Some(hdc) = hdc else { return Ok(()) };
    let Ok(raw) = hdc.shell(target, &format!("bm dump -n {}", crate::driver::shell_quote(bundle))) else {
        return Ok(());
    };
    if let Some(i) = raw.find('{') {
        if let Ok(v) = serde_json::from_str::<Value>(&raw[i..]) {
            is_debuggable_bm_json(&v)?;
        }
    }
    Ok(())
}

/// 从原生树提取唯一 Web / ArkWeb 容器的设备像素边界（不与 CSS px 混算）。
pub fn find_host_web_bounds(layout: &crate::uitest::Layout, bundle: &str) -> Option<(i32, i32, i32, i32)> {
    let mut hits = layout.elements.iter().filter(|e| {
        (e.window_bundle.is_none() || e.window_bundle.as_deref() == Some(bundle))
            && (e.class.contains("Web") || e.class == "ArkWeb")
    });
    let first = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    Some(first.bounds)
}

#[allow(dead_code)]
pub fn err_placeholder(_: HmError) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_accept_key_matches_spec_vector() {
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn replay_isolates_parallel_requests_redirects_stale_loaders_and_cross_origin_nav() {
        let spec = WebDiagnoseSpec {
            origin: "https://debug.example.invalid".into(),
            path: "/form".into(),
            test_id: Some("validate".into()),
            expected_build: Some("web-fixture-a".into()),
            allowed_routes: vec![],
        };
        let mut st = CdpReplayState::new(spec, "frame-main".into(), "loader-1".into());
        st.set_observed_build(Some("web-fixture-b".into()));
        assert_eq!(st.build_matched, Some(false));

        // 两个同名并行请求 + 一个重定向 + 一个旧 loader 迟到事件 + 含秘密 URL
        st.ingest_cdp_event(
            "Network.requestWillBeSent",
            &json!({"requestId":"r1","frameId":"frame-main","loaderId":"loader-1","timestamp":1.0,"request":{"method":"POST","url":"https://debug.example.invalid/api/submit?token=SECRET_1"}}),
        );
        st.ingest_cdp_event(
            "Network.requestWillBeSent",
            &json!({"requestId":"r2","frameId":"frame-main","loaderId":"loader-1","timestamp":1.01,"request":{"method":"POST","url":"https://debug.example.invalid/api/submit?token=SECRET_2"}}),
        );
        st.ingest_cdp_event(
            "Network.requestWillBeSent",
            &json!({"requestId":"r3","frameId":"frame-main","loaderId":"loader-1","timestamp":1.02,"request":{"method":"GET","url":"https://debug.example.invalid/api/legacy"}}),
        );
        st.ingest_cdp_event(
            "Network.requestWillBeSent",
            &json!({"requestId":"r3","frameId":"frame-main","loaderId":"loader-1","timestamp":1.05,"redirectResponse":{"status":302},"request":{"method":"GET","url":"https://debug.example.invalid/api/v2?secret=SECRET_3"}}),
        );
        st.ingest_cdp_event(
            "Network.requestWillBeSent",
            &json!({"requestId":"stale","frameId":"frame-main","loaderId":"loader-0","timestamp":0.5,"request":{"method":"GET","url":"https://debug.example.invalid/api/old"}}),
        );
        st.ingest_cdp_event(
            "Network.responseReceived",
            &json!({"requestId":"r1","frameId":"frame-main","loaderId":"loader-1","timestamp":1.10,"response":{"status":200}}),
        );
        st.ingest_cdp_event(
            "Network.responseReceived",
            &json!({"requestId":"r2","frameId":"frame-main","loaderId":"loader-1","timestamp":1.15,"response":{"status":500}}),
        );
        st.ingest_cdp_event(
            "Network.loadingFailed",
            &json!({"requestId":"r3","timestamp":1.20,"errorText":"net::ERR_INTERNET_DISCONNECTED"}),
        );

        // 跳出允许域后立即暂停，后续异常不采集
        st.ingest_cdp_event(
            "Page.frameNavigated",
            &json!({"frame":{"id":"frame-main","loaderId":"loader-2","url":"https://evil.example.org/steal?token=SECRET_4"}}),
        );
        assert_eq!(st.paused_reason.as_deref(), Some("navigated_outside_allowed_origin"));
        st.ingest_cdp_event(
            "Runtime.exceptionThrown",
            &json!({"exceptionDetails":{"text":"TypeError","url":"https://evil.example.org/a.js","lineNumber":1,"columnNumber":1}}),
        );
        assert!(st.exceptions.is_empty());

        let reqs = st.finalize_requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].category, "http_ok");
        assert!(!reqs[0].business_verified);
        assert_eq!(reqs[1].category, "http_error");
        assert_eq!(reqs[1].http_status, Some(500));
        assert_eq!(reqs[2].redirect_hops, 1);
        assert_eq!(reqs[2].category, "network_failed");
        let dump = serde_json::to_string(&reqs).unwrap();
        assert!(!dump.contains("SECRET_"));
    }

    #[test]
    fn live_history_ages_out_requests_without_accepting_stale_contexts() {
        let spec = WebDiagnoseSpec {
            origin: "https://debug.example.invalid".into(),
            path: "/".into(),
            test_id: None,
            expected_build: None,
            allowed_routes: vec![],
        };
        let mut st = CdpReplayState::new(spec, "main".into(), "loader".into());
        let mut seen = BTreeSet::new();
        for i in 1..=5 {
            st.stale_contexts.insert(i);
            st.ingest_cdp_event("Network.requestWillBeSent", &json!({
                "requestId": i.to_string(), "frameId":"main", "loaderId":"loader",
                "request":{"url":"https://debug.example.invalid/"}
            }));
            seen.insert((st.nav_seq, i.to_string(), "http_ok".into()));
        }
        assert!(st.trim_live_history(2, &mut seen));
        assert_eq!(st.finalize_requests().len(), 2);
        assert_eq!(seen.len(), 2);
        assert_eq!(st.stale_contexts.len(), 2);
        assert!(st.context_rejected(1));
        st.valid_contexts.insert(6);
        assert!(!st.context_rejected(6));
        assert_eq!(st.paused_reason, None);
    }

    #[test]
    fn viewport_overflow_and_hit_mismatch_follow_c3_rules() {
        let spec = WebDiagnoseSpec {
            origin: "https://debug.example.invalid".into(),
            path: "/form".into(),
            test_id: Some("validate".into()),
            expected_build: None,
            allowed_routes: vec![],
        };
        let mut st = CdpReplayState::new(spec, "main".into(), "l1".into());
        st.ingest_geometry(
            "before_fix",
            &json!({
                "found": true,
                "rect": {"left": 20.0, "top": 586.0, "right": 340.0, "bottom": 642.0, "width": 320.0, "height": 56.0},
                "viewport": {"offsetLeft": 0.0, "offsetTop": 0.0, "pageLeft": 0.0, "pageTop": 0.0, "width": 360.0, "height": 600.0, "scale": 1.25, "dpr": 2.75, "scrollX": 0.0, "scrollY": 0.0},
                "hit": {"tag": "div", "testId": "floating-toolbar", "id": null, "isTarget": false}
            }),
            Some((0, 120, 1080, 1920)),
        );
        st.ingest_geometry(
            "no_hit_data",
            &json!({
                "found": true,
                "rect": {"left": 20.0, "top": 586.0, "right": 340.0, "bottom": 642.0, "width": 320.0, "height": 56.0},
                "viewport": {"offsetLeft": 0.0, "offsetTop": 0.0, "pageLeft": 0.0, "pageTop": 0.0, "width": 360.0, "height": 600.0, "scale": 1.0, "dpr": 3.0, "scrollX": 0.0, "scrollY": 0.0},
                "hit": null
            }),
            None,
        );
        assert_eq!(st.layouts[0].overflow_bottom_css_px, Some(42.0));
        assert_eq!(st.layouts[0].hit_mismatch, Some(true));
        assert_eq!(
            st.layouts[0].hit_target.as_ref().and_then(|h| h.test_id.as_deref()),
            Some("floating-toolbar")
        );
        assert_eq!(st.layouts[1].overflow_bottom_css_px, Some(42.0));
        assert_eq!(st.layouts[1].hit_mismatch, None);
    }

    #[test]
    fn checks_nested_and_top_level_debuggable_bm_fields() {
        assert_eq!(
            is_debuggable_bm_json(&json!({"applicationInfo": {"debug": false, "appProvisionType": "release"}})),
            Err("host_not_debug_build")
        );
        assert_eq!(
            is_debuggable_bm_json(&json!({"applicationInfo": {"debug": true, "appProvisionType": "release"}})),
            Err("host_not_debug_build")
        );
        assert_eq!(
            is_debuggable_bm_json(&json!({"applicationInfo": {"debug": true, "appProvisionType": "debug"}})),
            Ok(())
        );
        assert_eq!(
            is_debuggable_bm_json(&json!({"debug": false})),
            Err("host_not_debug_build")
        );
        assert_eq!(is_debuggable_bm_json(&json!({"name": "com.example.app"})), Ok(()));
    }
}

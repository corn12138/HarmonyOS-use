//! hm-mcp：stdio JSON-RPC MCP Server。
//!
//! 默认只暴露 7 个高频工具（progressive disclosure）：
//! hm_status / hm_elements / hm_run_steps / hm_screenshot /
//! hm_debug_logs / hm_dev_deploy / hm_release。
//! 文本返回保持紧凑（省上下文 Token）。

use hm_core::error::HmError;
use hm_core::hdc::Hdc;
use hm_core::lease::LeaseManager;
use hm_core::outcome::ActionResult;
use hm_core::session::Session;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

fn main() {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let session: Arc<Mutex<Session>> = Arc::new(Mutex::new(Session::new("mcp", None)));
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = req.get("id").cloned();
        let Some(method) = req.get("method").and_then(Value::as_str) else {
            continue;
        };
        // 通知无需应答。
        if id.is_none() {
            continue;
        }
        let params = req.get("params").cloned().unwrap_or(Value::Null);
        let result = dispatch(method, &params, &session);
        let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result });
        let mut out = stdout.lock();
        let _ = writeln!(out, "{resp}");
        let _ = out.flush();
    }
}

fn dispatch(method: &str, params: &Value, session: &Arc<Mutex<Session>>) -> Value {
    match method {
        "initialize" => json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "hmos-mcp", "version": env!("CARGO_PKG_VERSION") }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_defs() }),
        "tools/call" => call_tool(&params, session),
        other => json!({
            "code": -32601,
            "message": format!("未知方法 {other}")
        }),
    }
}

fn call_tool(params: &Value, session: &Arc<Mutex<Session>>) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("缺少工具名");
    };
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let result = match name {
        "hm_status" => tool_status(),
        "hm_elements" => tool_elements(&args, session),
        "hm_run_steps" => tool_run_steps(&args, session),
        "hm_screenshot" => tool_screenshot(&args, session),
        "hm_debug_logs" => tool_debug_logs(&args),
        "hm_dev_deploy" => tool_dev_deploy(&args, session),
        "hm_release" => tool_release(&args),
        other => return tool_error(&format!("未知工具 {other}")),
    };
    match result {
        Ok(text) => json!({
            "content": [{ "type": "text", "text": text }],
            "isError": false
        }),
        Err(e) => json!({
            "content": [{ "type": "text", "text": format!("{} 下一步：{}", e.headline, e.next_step) }],
            "isError": true
        }),
    }
}

// ---- 工具实现（返回紧凑文本）----

fn tool_status() -> Result<String, HmError> {
    let report = hm_core::doctor::run(None);
    let lease = LeaseManager::new().ok().and_then(|m| m.read("default"));
    let lease_s = match lease {
        Some(l) => format!("lease: {}（{}ms 后到期）", l.owner, l.expires_at_ms.saturating_sub(hm_core::lease::now_ms())),
        None => "lease: 空闲".to_string(),
    };
    Ok(format!("{}\n{}", report.render(), lease_s))
}

fn tool_elements(_args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    let hdc = Hdc::detect()?;
    let mut sess = session.lock().unwrap();
    let snap_id = sess.snapshot(&hdc)?;
    let snap = sess.get(&snap_id).ok_or_else(|| HmError::snapshot_unknown(&snap_id))?;
    Ok(format!("snapshot={snap_id}\n{}", Session::compact(snap)))
}

fn tool_run_steps(args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    let Some(steps) = args.get("steps").and_then(Value::as_array) else {
        return Err(HmError::new(
            hm_core::error::FailureKind::Json,
            "缺少 steps 数组。",
            "steps: [{action:\"tap\", snapshot:\"s1\", element:\"e3\"}, ...]",
            String::new(),
        ));
    };
    let hdc = Hdc::detect()?;
    let mut out = Vec::new();
    for (idx, step) in steps.iter().enumerate() {
        let action = step.get("action").and_then(Value::as_str).unwrap_or("");
        let res: ActionResult = match action {
            "tap" => {
                let snapshot = step.get("snapshot").and_then(Value::as_str).unwrap_or("");
                let element = step.get("element").and_then(Value::as_str).unwrap_or("");
                let mut sess = session.lock().unwrap();
                sess.tap(&hdc, snapshot, element)
            }
            "text" => {
                let snapshot = step.get("snapshot").and_then(Value::as_str).unwrap_or("");
                let element = step.get("element").and_then(Value::as_str).unwrap_or("");
                let text = step.get("text").and_then(Value::as_str).unwrap_or("");
                let mut sess = session.lock().unwrap();
                sess.type_text(&hdc, snapshot, element, text)
            }
            "key_back" => {
                let driver = hm_core::driver::UiDriver::new(&hdc, None);
                match driver.key_back() {
                    Ok(()) => applied_key(&mut session.lock().unwrap(), &hdc, "key_back"),
                    Err(e) => ActionResult::unknown("key_back", &e),
                }
            }
            other => {
                return Err(HmError::new(
                    hm_core::error::FailureKind::Json,
                    format!("未知动作 {other}（第 {} 步）。", idx + 1),
                    "支持 tap / text / key_back。",
                    String::new(),
                ))
            }
        };
        let outcome = format!("{:?}", res.outcome).to_lowercase();
        out.push(format!("step{}: {} -> {}", idx + 1, action, outcome));
        out.push(res.headline.clone());
        if let Some(obs) = &res.observation {
            out.push(format!(
                "  snapshot={} elements={} added={} removed={}",
                obs.snapshot,
                obs.element_count,
                obs.added.len(),
                obs.removed.len()
            ));
        }
        // Unknown 一律中止，绝不重放。
        if !res.retry_safe && matches!(res.outcome, hm_core::outcome::Outcome::Unknown) {
            out.push("结果不确定，已中止后续步骤（不要盲目重试）。".to_string());
            break;
        }
    }
    Ok(out.join("\n"))
}

fn applied_key(sess: &mut Session, hdc: &Hdc, action: &str) -> ActionResult {
    let obs = sess.observe_public(hdc, &[]);
    ActionResult::applied(action, "按键已注入。", obs)
}

fn tool_screenshot(args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    let hdc = Hdc::detect()?;
    let sess = session.lock().unwrap();
    let dir = args
        .get("dir")
        .and_then(Value::as_str)
        .unwrap_or(".");
    let path = format!("{dir}/hmos-{}.png", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0));
    hm_core::driver::UiDriver::new(&hdc, sess.target.as_deref()).screen_cap(&path)?;
    Ok(format!("截图已保存：{path}"))
}

fn tool_debug_logs(args: &Value) -> Result<String, HmError> {
    let hdc = Hdc::detect()?;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
    let report = hm_core::hilog::collect(&hdc, None, limit)?;
    if report.is_clean() {
        return Ok("日志干净：无错误级输出，无崩溃文件。".to_string());
    }
    Ok(report.compact())
}

fn tool_dev_deploy(args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    let hdc = Hdc::detect()?;
    let root = args
        .get("project")
        .and_then(Value::as_str)
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            HmError::new(
                hm_core::error::FailureKind::BuildFailed,
                "缺少 project 参数。",
                "传入含 hvigorw 的 HarmonyOS 工程根目录。",
                String::new(),
            )
        })?;
    let bundle = args.get("bundle").and_then(Value::as_str).unwrap_or("");
    let ability = args.get("ability").and_then(Value::as_str).unwrap_or("EntryAbility");
    let report = hm_core::deploy::deploy(&root, &hdc, None, bundle, ability, 180_000)?;
    if report.ok {
        // 部署成功后自动登记首屏快照，供后续 hm_run_steps 引用。
        let mut sess = session.lock().unwrap();
        let snap = sess.snapshot(&hdc).ok();
        let mut lines = vec![report.headline()];
        if let Some(id) = snap {
            lines.push(format!("首屏快照已登记：{id}（可直接用于 hm_run_steps）"));
        }
        return Ok(lines.join("\n"));
    }
    Err(hm_core::error::HmError::new(
        hm_core::error::FailureKind::BuildFailed,
        report.headline(),
        "查看步骤详情与聚合日志后修复。",
        serde_json::to_string(&report.steps).unwrap_or_default(),
    ))
}

fn tool_release(args: &Value) -> Result<String, HmError> {
    let mgr = LeaseManager::new()?;
    let target = args.get("target").and_then(Value::as_str).unwrap_or("default");
    let owner = args.get("owner").and_then(Value::as_str).unwrap_or("mcp");
    mgr.release(target, owner)?;
    Ok("租约已释放。".to_string())
}

// ---- 工具 Schema ----

fn tool_defs() -> Value {
    let obj = |name: &str, desc: &str, schema: Value| {
        json!({ "name": name, "description": desc, "inputSchema": schema })
    };
    json!([
        obj("hm_status", "检测 hdc/设备/租约状态，返回修复命令", json!({"type":"object","properties":{}})),
        obj("hm_elements", "读屏并返回紧凑元素清单（自动登记快照）", json!({"type":"object","properties":{}})),
        obj("hm_run_steps", "批量执行 tap/text/key_back 步骤，失败即停且不重放", json!({
            "type":"object",
            "properties":{"steps":{"type":"array","items":{"type":"object"}}},
            "required":["steps"]
        })),
        obj("hm_screenshot", "按需截图到本地", json!({"type":"object","properties":{"dir":{"type":"string"}}})),
        obj("hm_debug_logs", "聚合 hilog 错误与 faultlog 崩溃栈", json!({"type":"object","properties":{"limit":{"type":"integer"}}})),
        obj("hm_dev_deploy", "一键构建→安装→启动→等首屏→聚合报错", json!({
            "type":"object",
            "properties":{"project":{"type":"string"},"bundle":{"type":"string"},"ability":{"type":"string"}},
            "required":["project","bundle"]
        })),
        obj("hm_release", "释放设备租约", json!({"type":"object","properties":{}})),
    ])
}

fn tool_error(msg: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg }],
        "isError": true
    })
}

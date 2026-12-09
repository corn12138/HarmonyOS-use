//! hm-mcp：stdio JSON-RPC MCP Server。
//!
//! 默认暴露 12 个工具（progressive disclosure）：
//! hm_status / hm_capabilities / hm_elements / hm_run_steps / hm_screenshot /
//! hm_debug_logs / hm_dev_deploy / hm_flow_list / hm_flow_run / hm_flow_draft /
//! hm_flow_publish / hm_release。
//! 文本返回保持紧凑（省上下文 Token）。

use hm_core::error::HmError;
use hm_core::hdc::Hdc;
use hm_core::lease::LeaseManager;
use hm_core::action;
use hm_core::batch::run_batch;
use hm_core::driver::UiDriver;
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
        let resp = match dispatch(method, &params, &session) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        let mut out = stdout.lock();
        let _ = writeln!(out, "{resp}");
        let _ = out.flush();
    }
}

fn dispatch(method: &str, params: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, Value> {
    Ok(match method {
        "initialize" => json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "hmos-mcp", "version": env!("CARGO_PKG_VERSION") }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_defs() }),
        "tools/call" => call_tool(params, session),
        other => return Err(json!({ "code": -32601, "message": format!("未知方法 {other}") })),
    })
}

fn call_tool(params: &Value, session: &Arc<Mutex<Session>>) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("缺少工具名");
    };
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let result = match name {
        "hm_status" => tool_status(),
        "hm_capabilities" => Ok(json!({ "action_schema": action::action_schema() }).to_string()),
        "hm_elements" => tool_elements(&args, session),
        "hm_run_steps" => tool_run_steps(&args, session),
        "hm_screenshot" => tool_screenshot(&args, session),
        "hm_debug_logs" => tool_debug_logs(&args),
        "hm_dev_deploy" => tool_dev_deploy(&args, session),
        "hm_flow_list" => tool_flow_list(&args),
        "hm_flow_run" => tool_flow_run(&args, session),
        "hm_flow_draft" => tool_flow_draft(&args, session),
        "hm_flow_publish" => tool_flow_publish(&args),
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
    let dev = UiDriver::new(&hdc, sess.target.as_deref());
    let snap_id = sess.snapshot(&dev)?;
    let snap = sess.get(&snap_id).ok_or_else(|| HmError::snapshot_unknown(&snap_id))?;
    Ok(format!("snapshot={snap_id}\n{}", Session::compact(snap)))
}

fn tool_run_steps(args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    let steps = action::parse_steps(args)?;
    let hdc = Hdc::detect()?;
    let mut sess = session.lock().unwrap();
    let dev = UiDriver::new(&hdc, sess.target.as_deref());
    let report = run_batch(&mut sess, &dev, &steps, &|ms| {
        std::thread::sleep(std::time::Duration::from_millis(ms))
    });
    hm_core::draft::DraftLog::record_if_active(&sess.owner, report.steps.iter().filter_map(|s| s.replay.as_ref()));
    if report.ok {
        Ok(report.compact())
    } else {
        // 失败报告本身就是给 Agent 的下一步说明，原样作为错误文本返回。
        Err(HmError::new(
            hm_core::error::FailureKind::OutcomeUnknown,
            report.compact(),
            if report.retry_safe { "修正参数后可整批重试。" } else { "按 resume 提示续跑，不要整批重放。" },
            String::new(),
        ))
    }
}

fn tool_screenshot(args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    let hdc = Hdc::detect()?;
    let sess = session.lock().unwrap();
    let dir = args
        .get("dir")
        .and_then(Value::as_str)
        .unwrap_or(".");
    let path = format!("{dir}/hmos-{}.png", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0));
    UiDriver::new(&hdc, sess.target.as_deref()).screen_cap(&path)?;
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
        let dev = UiDriver::new(&hdc, sess.target.as_deref());
        let snap = sess.snapshot(&dev).ok();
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

fn tool_flow_list(args: &Value) -> Result<String, HmError> {
    let store = hm_core::flow::FlowStore::open()?;
    let s = |k: &str| args.get(k).and_then(Value::as_str);
    let entries = store.list(s("app"), s("category"));
    if entries.is_empty() {
        return Ok(format!("没有 flow（目录：{}）", store.dir.display()));
    }
    Ok(entries
        .iter()
        .map(|e| match &e.invalid {
            Some(why) => format!("{} INVALID: {why}", e.id),
            None => format!("{} \"{}\" risk={} steps={}", e.id, e.name, e.risk.as_str(), e.steps),
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

fn tool_flow_run(args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    use hm_core::flow::{plan_text, run_flow, validate, FlowStore, RunOptions};
    let id_arg = args.get("flow").and_then(Value::as_str).ok_or_else(|| {
        HmError::invalid_action("缺少 flow 参数（`<category>/<slug>` 或文件路径）。", "")
    })?;
    let store = FlowStore::open()?;
    let (id, f) = store.load(id_arg)?;
    let steps = validate(&f)?;
    let u = |k: &str| args.get(k).and_then(Value::as_u64).map(|v| v as usize);
    let opts = RunOptions {
        from: u("from").unwrap_or(1),
        to: u("to"),
        confirm: args.get("confirm").and_then(Value::as_bool).unwrap_or(false),
        timeout_scale: args.get("timeout_scale").and_then(Value::as_f64).unwrap_or(1.0),
        preflight: args.get("preflight").and_then(Value::as_bool).unwrap_or(true),
        screenshot_each: false,
        inputs: args
            .get("inputs")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect())
            .unwrap_or_default(),
    };
    if args.get("dry_run").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(format!("dry-run {id}\n{}", plan_text(&steps, opts.from, opts.to.unwrap_or(steps.len()))));
    }
    let hdc = Hdc::detect()?;
    let mut sess = session.lock().unwrap();
    let dev = UiDriver::new(&hdc, sess.target.as_deref());
    let run_dir = FlowStore::new_run_dir(&id)?;
    let report = run_flow(&id, &f, &steps, &opts, &mut sess, &dev, &|ms| {
        std::thread::sleep(std::time::Duration::from_millis(ms))
    }, &run_dir, &mut |_| {})?;
    if args.get("record_trail").and_then(Value::as_bool).unwrap_or(false) {
        hm_core::draft::DraftLog::record_if_active(&sess.owner, &report.replays);
    }
    if report.ok {
        Ok(report.compact())
    } else {
        Err(HmError::new(
            hm_core::error::FailureKind::InvalidAction,
            report.compact(),
            if report.retry_safe { "修正后可重跑。" } else { "按 resume 提示用 from 续跑，不要从头重跑。" },
            String::new(),
        ))
    }
}

fn tool_flow_draft(args: &Value, session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    use hm_core::draft::{DraftLog, ExportOptions};
    let owner = session.lock().unwrap().owner.clone();
    let flag = |k: &str| args.get(k).and_then(Value::as_bool).unwrap_or(false);
    if flag("stop") {
        DraftLog::stop(&owner)?;
        return Ok("已停止录制并删除草稿。".into());
    }
    if flag("reset") {
        DraftLog::start(&owner)?;
        return Ok("已开始录制：之后 hm_run_steps 成功的步骤都会记下；再调用 hm_flow_draft（不带 reset）导出。".into());
    }
    let draft = DraftLog::active(&owner).ok_or_else(|| {
        HmError::new(
            hm_core::error::FailureKind::InvalidAction,
            "当前没有在录制。",
            "先调用 hm_flow_draft {reset:true}。",
            String::new(),
        )
    })?;
    let name = args.get("name").and_then(Value::as_str).unwrap_or("draft").to_string();
    let (flow, warnings) = draft.to_flow(&ExportOptions { name, keep_text: flag("keep_text") })?;
    let mut out = String::new();
    for w in &warnings {
        out.push_str(&format!("复查：{w}\n"));
    }
    out.push_str(&serde_json::to_string(&flow).map_err(HmError::from_json)?);
    Ok(out)
}

fn tool_flow_publish(args: &Value) -> Result<String, HmError> {
    use hm_core::flow::{parse_flow, FlowStore};
    let id = args.get("as").and_then(Value::as_str).ok_or_else(|| {
        HmError::invalid_action("缺少 as 参数（<category>/<slug>）。", "")
    })?;
    let flow = match args.get("flow") {
        Some(Value::String(path)) => parse_flow(&std::fs::read_to_string(path).map_err(HmError::from_io)?)?,
        Some(obj @ Value::Object(_)) => parse_flow(&obj.to_string())?,
        _ => return Err(HmError::invalid_action("flow 需要是 JSON 对象或文件路径。", "")),
    };
    let overwrite = args.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
    let path = FlowStore::open()?.publish(&flow, id, overwrite)?;
    Ok(format!("已发布 {id} → {}", path.display()))
}

fn tool_release(args: &Value) -> Result<String, HmError> {
    let mgr = LeaseManager::new()?;
    let target = args.get("target").and_then(Value::as_str).unwrap_or("default");
    let owner = args.get("owner").and_then(Value::as_str).unwrap_or("mcp");
    mgr.release(target, owner)?;
    Ok("租约已释放。".to_string())
}

// ---- 工具 Schema ----

const RUN_STEPS_DESC: &str = "批量执行动作：tap/longpress/type/swipe/scroll/back/home/launch_app/wait_for。\
定位三选一：snapshot+element（来自 hm_elements）、label(+element_kind)、x+y（0..1 为比例）。\
导航后用 wait_for 等 app 或 label，而不是固定等待。首个失败即停；retry_safe=false 时按 resume 提示续跑，绝不整批重放。\
字段详情见 hm_capabilities。";

fn tool_defs() -> Value {
    let obj = |name: &str, desc: &str, schema: Value| {
        json!({ "name": name, "description": desc, "inputSchema": schema })
    };
    json!([
        obj("hm_status", "检测 hdc/设备/租约状态，返回修复命令", json!({"type":"object","properties":{}})),
        obj("hm_capabilities", "列出全部动作类型与字段（action_schema）", json!({"type":"object","properties":{}})),
        obj("hm_elements", "读屏并返回紧凑元素清单（自动登记快照）", json!({"type":"object","properties":{}})),
        obj("hm_run_steps", RUN_STEPS_DESC, json!({
            "type":"object",
            "properties":{"steps":{"type":"array","items":{
                "type":"object",
                "properties":{"type":{"type":"string","enum": action::ACTIONS.iter().map(|a| a.name).collect::<Vec<_>>()}},
                "required":["type"]
            }}},
            "required":["steps"]
        })),
        obj("hm_screenshot", "按需截图到本地", json!({"type":"object","properties":{"dir":{"type":"string"}}})),
        obj("hm_debug_logs", "聚合 hilog 错误与 faultlog 崩溃栈", json!({"type":"object","properties":{"limit":{"type":"integer"}}})),
        obj("hm_dev_deploy", "一键构建→安装→启动→等首屏→聚合报错", json!({
            "type":"object",
            "properties":{"project":{"type":"string"},"bundle":{"type":"string"},"ability":{"type":"string"}},
            "required":["project","bundle"]
        })),
        obj("hm_flow_list", "列出已保存的 flow（可按 app / category 过滤）", json!({
            "type":"object","properties":{"app":{"type":"string"},"category":{"type":"string"}}
        })),
        obj("hm_flow_run", "运行已保存的 flow：每步单独执行与记录，首败即停不重试；失败给出 from 续跑步号与 run_dir 里的失败现场", json!({
            "type":"object",
            "properties":{
                "flow":{"type":"string","description":"<category>/<slug> 或 JSON 文件路径"},
                "inputs":{"type":"object","additionalProperties":{"type":"string"}},
                "from":{"type":"integer"},"to":{"type":"integer"},
                "confirm":{"type":"boolean","description":"risk=side_effect 时必须为 true"},
                "dry_run":{"type":"boolean"},
                "timeout_scale":{"type":"number"},
                "preflight":{"type":"boolean"},
                "record_trail":{"type":"boolean","description":"把本次运行的步骤也录进草稿"}
            },
            "required":["flow"]
        })),
        obj("hm_flow_draft", "草稿录制：reset:true 开始/清空；之后 hm_run_steps 成功的步骤被记录；不带参数调用导出为 v1 flow JSON（附复查提示）", json!({
            "type":"object",
            "properties":{
                "reset":{"type":"boolean"},"stop":{"type":"boolean"},
                "name":{"type":"string"},
                "keep_text":{"type":"boolean","description":"把录制时输入的原文写进 flow（默认改为 input 引用）"}
            }
        })),
        obj("hm_flow_publish", "校验后把 flow 发布到仓库", json!({
            "type":"object",
            "properties":{
                "flow":{"description":"flow JSON 对象或文件路径"},
                "as":{"type":"string","description":"<category>/<slug>"},
                "overwrite":{"type":"boolean"}
            },
            "required":["flow","as"]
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

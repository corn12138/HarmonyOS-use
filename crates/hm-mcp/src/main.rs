//! hm-mcp：stdio JSON-RPC MCP Server。
//!
//! CLI 和 MCP 共用设备选择、快照和批次执行器。紧凑文本供模型阅读，结构化结果供客户端使用。

mod screen;

use hm_core::error::HmError;
use hm_core::hdc::Hdc;
use hm_core::lease::LeaseManager;
use hm_core::action;
use hm_core::driver::UiDriver;
use hm_core::session::Session;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::{mpsc, Arc, Mutex};

fn main() {
    let panel = screen::Screen::new();
    std::thread::scope(|scope| {
        let (tools, ordinary) = mpsc::sync_channel::<Value>(16);
        let (frames, previews) = mpsc::sync_channel::<Value>(0);
        scope.spawn(|| {
            let mut native = true;
            for req in previews {
                let result = panel.frame(&req["params"]["arguments"], &mut native);
                reply(&req["id"], Ok(result));
            }
        });

        let enabled = panel.enabled;
        scope.spawn(move || read_requests(tools, frames, enabled));
        serve(ordinary, &panel);
    });
}

fn read_requests(tools: mpsc::SyncSender<Value>, frames: mpsc::SyncSender<Value>, enabled: bool) {
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
        if req.get("id").is_none() || !req["method"].is_string() {
            continue;
        }
        // 只分流侧栏的只读请求。AI 工具仍按到达顺序执行，绝不并行注入或丢弃动作。
        if enabled && req["method"] == "tools/call" && req["params"]["name"] == screen::FRAME {
            if let Err(mpsc::TrySendError::Full(req) | mpsc::TrySendError::Disconnected(req)) =
                frames.try_send(req)
            {
                reply(&req["id"], Ok(screen::unavailable("busy")));
            }
        } else if tools.send(req).is_err() {
            break;
        }
    }
}

fn reply(id: &Value, result: Result<Value, Value>) {
    let resp = match result {
        Ok(data) => json!({ "jsonrpc":"2.0", "id":id, "result":data }),
        Err(err) => json!({ "jsonrpc":"2.0", "id":id, "error":err }),
    };
    let line = resp.to_string();
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn serve(requests: mpsc::Receiver<Value>, panel: &screen::Screen) {
    let owner =
        std::env::var("HMOS_OWNER").unwrap_or_else(|_| format!("mcp-{}", std::process::id()));
    let target = std::env::var("HMOS_TARGET").ok();
    let session = Arc::new(Mutex::new(Session::new(&owner, target.as_deref())));
    let mut visual = hm_core::visual::VisualSession::default();
    let mut live_diag = hm_core::live_diag::LiveDiagnoseManager::default();
    for req in requests {
        let method = req["method"].as_str().unwrap();
        panel.foreground(method == "tools/call");
        let result = dispatch(method, &req["params"], &session, &mut visual, &mut live_diag, panel);
        panel.foreground(false);
        reply(&req["id"], result);
    }
    panel.close();
    live_diag.shutdown_all();
    let _ = tool_release(&session);
}

fn dispatch(
    method: &str,
    params: &Value,
    session: &Arc<Mutex<Session>>,
    visual: &mut hm_core::visual::VisualSession,
    live_diag: &mut hm_core::live_diag::LiveDiagnoseManager,
    panel: &screen::Screen,
) -> Result<Value, Value> {
    Ok(match method {
        "initialize" => json!({
            "protocolVersion": match params["protocolVersion"].as_str() { Some("2024-11-05") => "2024-11-05", Some("2025-03-26") => "2025-03-26", _ => "2025-06-18" },
            "capabilities": if panel.enabled { json!({"tools":{}, "resources":{}}) } else { json!({"tools":{}}) },
            "instructions":"使用鸿蒙真机时先调用 hm_status 确认连接和租约。使用 hm_elements 或 hm_visual 观察设备，不要轮询侧栏工具。",
            "serverInfo": { "name": "hmos-mcp", "version": env!("CARGO_PKG_VERSION") }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": panel.tools(tool_defs()) }),
        "resources/list" => panel.resources(),
        "resources/read" => return panel.read(&params["uri"]),
        "resources/templates/list" => json!({ "resourceTemplates": [] }),
        "tools/call" => call_tool(params, session, visual, live_diag, panel),
        other => return Err(json!({ "code": -32601, "message": format!("未知方法 {other}") })),
    })
}

fn call_tool(
    params: &Value,
    session: &Arc<Mutex<Session>>,
    visual: &mut hm_core::visual::VisualSession,
    live_diag: &mut hm_core::live_diag::LiveDiagnoseManager,
    panel: &screen::Screen,
) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return tool_error("缺少工具名");
    };
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let result = match name {
        "hm_status" => tool_status(&args, session, panel),
        "hm_screen" if panel.enabled => {
            if !args.as_object().is_some_and(|o| o.is_empty()) {
                return tool_error("hm_screen 不接受参数。");
            }
            tool_status(&args, session, panel)
        }
        "hm_mirror" => {
            if args.as_object().map(|o| o.len()) != Some(1) || !args["op"].is_string() {
                return tool_error("投屏控制只接受 op 字段");
            }
            hm_core::mirror::control(args["op"].as_str().unwrap_or_default())
                .map(|data| structured(data.to_string(), data, true))
        }
        "hm_capabilities" => {
            let data = action::capabilities();
            Ok(structured(data.to_string(), data, true))
        }
        "hm_apps" | "hm_app_info" => tool_apps(name, &args, session),
        "hm_elements" => tool_elements(&args, session),
        "hm_read_text" => tool_read_text(&args, session),
        "hm_visual" => tool_visual(&args, session, visual),
        "hm_run_steps" => tool_run_steps(&args, session, live_diag),
        "hm_screenshot" => tool_screenshot(&args, session),
        "hm_debug_logs" => tool_debug_logs(&args, session),
        "hm_diagnose" => tool_diagnose(&args, session, live_diag),
        "hm_dev_deploy" => tool_dev_deploy(&args, session),
        "hm_flow_list" => tool_flow_list(&args).map(text_result),
        "hm_flow_info" => tool_flow_info(&args),
        "hm_flow_report" | "hm_flow_update" => tool_flow_history(name, &args),
        "hm_flow_run" => tool_flow_run(&args, session),
        "hm_flow_draft" => tool_flow_draft(&args, session).map(text_result),
        "hm_flow_publish" => tool_flow_publish(&args).map(text_result),
        "hm_release" => {
            panel.close();
            visual.clear();
            live_diag.shutdown_all();
            tool_release(session).map(text_result)
        }
        other => return tool_error(&format!("未知工具 {other}")),
    };
    match result {
        Ok(result) => result,
        Err(e) => structured(format!("{} 下一步：{}", e.headline, e.next_step), e.to_json(), false),
    }
}

fn text_result(text: String) -> Value {
    json!({"content":[{"type":"text","text":text}],"isError":false})
}

fn structured(text: String, data: Value, ok: bool) -> Value {
    json!({"content":[{"type":"text","text":text}],"structuredContent":data,"isError":!ok})
}

fn device_for<'a>(hdc: &'a Hdc, sess: &mut Session) -> Result<UiDriver<'a>, HmError> {
    // 会话固定到同一台设备，切换传输路径时也不能将输入发给其他手机。
    sess.target = Some(hdc.select_target(sess.target.as_deref())?);
    Ok(UiDriver::new(hdc, sess.target.as_deref()))
}

fn capture_device_for<'a>(hdc: &'a Hdc, sess: &mut Session) -> Result<UiDriver<'a>, HmError> {
    sess.target = Some(hm_core::transport::capture_target(hdc, sess.target.as_deref())?);
    Ok(UiDriver::new(hdc, sess.target.as_deref()))
}

// ---- 工具实现（返回紧凑文本）----

fn tool_status(
    args: &Value,
    session: &Arc<Mutex<Session>>,
    panel: &screen::Screen,
) -> Result<Value, HmError> {
    let valid = args.as_object().is_some_and(|obj| obj.iter().all(|(key, val)| {
        val.is_boolean() && panel.enabled && key == "screen"
    }));
    if !valid {
        return Err(HmError::invalid_action("hm_status 参数无效。", "请查看工具定义。"));
    }
    let show = args["screen"] != false;
    if !show {
        panel.close();
    }
    let mut sess = session.lock().unwrap();
    let report = hm_core::doctor::run(sess.target.as_deref());
    if let Some(target) = &report.target {
        sess.target = Some(target.clone());
    }
    let lease = report
        .target
        .as_deref()
        .and_then(|id| LeaseManager::new().ok()?.read(id))
        .filter(|l| !l.expired());
    let summary = lease
        .as_ref()
        .map_or_else(|| "空闲".into(), |l| format!("{} ({} ms)", l.owner, l.remaining_ms()));
    let mut data = json!(report);
    data["lease"] = json!(lease);
    data["owner"] = json!(sess.owner);
    let mut result = structured(format!("{}\nlease: {summary}", report.render()), data, true);
    panel.attach(&mut result, &report, &sess.owner, show);
    Ok(result)
}

fn tool_apps(name: &str, args: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, HmError> {
    let hdc = Hdc::detect()?;
    let dev = device_for(&hdc, &mut session.lock().unwrap())?;
    if name == "hm_apps" {
        let names = hm_core::apps::list(&hdc, dev.target.as_deref(), args["filter"].as_str())?;
        return Ok(structured(names.join("\n"), json!({"apps":names}), true));
    }
    let app = dev.app_info(args["bundle"].as_str())?;
    Ok(structured(app.compact(), json!(app), true))
}

fn tool_elements(args: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, HmError> {
    let brief = args
        .get("brief")
        .map(|v| {
            v.as_bool()
                .ok_or_else(|| HmError::invalid_action("brief 需要布尔值。", ""))
        })
        .transpose()?
        .unwrap_or(false);
    let query = args
        .get("query")
        .map(|v| {
            v.as_str()
                .ok_or_else(|| HmError::invalid_action("query 需要字符串。", ""))
        })
        .transpose()?;
    let hdc = Hdc::detect()?;
    let mut sess = session.lock().unwrap();
    let dev = device_for(&hdc, &mut sess)?;
    let read = sess.read_matching(&dev, args["since"].as_str(), query)?;
    if brief {
        Ok(text_result(read.brief_text()))
    } else {
        Ok(structured(read.compact(), json!(read), true))
    }
}

fn tool_read_text(args: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, HmError> {
    let options: hm_core::read_text::TextOptions =
        serde_json::from_value(args.clone()).map_err(HmError::from_json)?;
    options.validate()?;
    let hdc = Hdc::detect()?;
    let dev = device_for(&hdc, &mut session.lock().unwrap())?;
    let read = hm_core::read_text::read(&options, || dev.capture_png())?;
    Ok(text_result(
        serde_json::to_string(&read).map_err(HmError::from_json)?,
    ))
}

fn tool_run_steps(
    args: &Value,
    session: &Arc<Mutex<Session>>,
    live_diag: &hm_core::live_diag::LiveDiagnoseManager,
) -> Result<Value, HmError> {
    let steps = action::parse_steps(args)?;
    let options = hm_core::batch::BatchOptions::parse(args)?;
    let brief = options.brief;
    let hdc = Hdc::detect()?;
    let mut sess = session.lock().unwrap();
    let dev = device_for(&hdc, &mut sess)?;
    let owner = sess.owner.clone();
    let record = |step: hm_core::batch::StepWindows<'_>| {
        live_diag.record_session_step(&owner, dev.target.as_deref(), step);
    };
    let report = hm_core::batch::run_traced(
        &mut sess,
        &dev,
        &steps,
        &|ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
        options,
        if live_diag.tracing() { Some(&record) } else { None },
    );
    hm_core::draft::DraftLog::record_if_active(
        &sess.owner,
        report.steps.iter().filter_map(|s| s.replay.as_ref()),
    );
    if brief {
        Ok(
            json!({"content":[{"type":"text","text":report.brief_text(&sess)}],"isError":!report.ok}),
        )
    } else {
        Ok(structured(report.compact(), json!(report), report.ok))
    }
}

fn tool_diagnose(
    args: &Value,
    session: &Arc<Mutex<Session>>,
    live_diag: &mut hm_core::live_diag::LiveDiagnoseManager,
) -> Result<Value, HmError> {
    // 采集与增量读不占用会话锁等待设备，也不抢占设备租约。
    let (owner, pinned) = {
        let sess = session.lock().unwrap();
        (sess.owner.clone(), sess.target.clone())
    };
    let (data, new_target) = live_diag.handle(args, &owner, pinned.as_deref())?;
    if let Some(serial) = new_target {
        let mut sess = session.lock().unwrap();
        if sess.target.is_none() {
            sess.target = Some(serial);
        }
    }
    Ok(structured(data.to_string(), data, true))
}

fn tool_screenshot(args: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, HmError> {
    use base64::Engine;
    let save = args
        .get("save")
        .map(|v| v.as_bool().ok_or_else(|| HmError::invalid_action("save 需要布尔值。", "")))
        .transpose()?
        .unwrap_or(true);
    let dir = args
        .get("dir")
        .map(|v| v.as_str().ok_or_else(|| HmError::invalid_action("dir 需要目录路径。", "")))
        .transpose()?;
    if !save && dir.is_some() {
        return Err(HmError::invalid_action(
            "指定 dir 时需要保存截图。",
            "省略 dir 或使用 save=true。",
        ));
    }
    let options = hm_core::screenshot::ScreenshotOptions {
        crop: args
            .get("crop")
            .map(|v| serde_json::from_value(v.clone()).map_err(HmError::from_json))
            .transpose()?,
        max_width: args
            .get("max_width")
            .map(|v| serde_json::from_value(v.clone()).map_err(HmError::from_json))
            .transpose()?,
    };
    options.validate()?;
    let hdc = Hdc::detect()?;
    let dev = capture_device_for(&hdc, &mut session.lock().unwrap())?;
    let png = dev.screenshot_png(options)?;
    let mut content = Vec::new();
    if save {
        let path =
            hm_core::screenshot::save_new_in(std::path::Path::new(dir.unwrap_or(".")), &png)?;
        content.push(json!({"type":"text","text":format!("截图已保存：{}", path.display())}));
    }
    content.push(json!({"type":"image","mimeType":"image/png",
        "data":base64::engine::general_purpose::STANDARD.encode(&png)}));
    Ok(json!({"content":content,"isError":false}))
}

fn tool_visual(
    args: &Value,
    session: &Arc<Mutex<Session>>,
    visual: &mut hm_core::visual::VisualSession,
) -> Result<Value, HmError> {
    use base64::Engine;
    let request = serde_json::from_value(args.clone()).map_err(HmError::from_json)?;
    let hdc = Hdc::detect()?;
    let mut sess = session.lock().unwrap();
    let dev = capture_device_for(&hdc, &mut sess)?;
    let target = dev.target.as_deref().ok_or_else(HmError::no_device)?;
    let mut try_native = true;
    let report = visual.run(
        target,
        &request,
        || dev.visual_frame(&mut try_native),
        || sess.guard_lease(),
        |x, y| dev.click(x, y),
    )?;
    let text = serde_json::to_string(&report).map_err(HmError::from_json)?;
    let mut content = vec![json!({"type":"text","text":text})];
    if let Some(frame) = visual.image() {
        match frame.jpeg() {
            Ok(bytes) => content.push(json!({
                "type":"image", "mimeType":"image/jpeg",
                "data":base64::engine::general_purpose::STANDARD.encode(bytes)
            })),
            Err(e) => content.push(json!({"type":"text","text":e.headline})),
        }
    }
    Ok(json!({"content":content,"isError":report.stop.is_some()}))
}

fn tool_debug_logs(args: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, HmError> {
    let query = hm_core::hilog::LogQuery::from_json(args)?;
    let hdc = Hdc::detect()?;
    let dev = device_for(&hdc, &mut session.lock().unwrap())?;
    let report = hm_core::hilog::collect_with_query(&hdc, dev.target.as_deref(), &query)?;
    let ok = !report.all_unavailable();
    Ok(structured(report.compact(), json!(report), ok))
}

fn tool_dev_deploy(args: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, HmError> {
    let hdc = Hdc::detect()?;
    let root =
        args.get("project").and_then(Value::as_str).map(std::path::PathBuf::from).ok_or_else(
            || {
                HmError::new(
                    hm_core::error::FailureKind::BuildFailed,
                    "缺少 project 参数。",
                    "传入含 hvigorw 的 HarmonyOS 工程根目录。",
                    String::new(),
                )
            },
        )?;
    let bundle = args.get("bundle").and_then(Value::as_str).unwrap_or("");
    let ability = args.get("ability").and_then(Value::as_str);
    let mut sess = session.lock().unwrap();
    let dev = device_for(&hdc, &mut sess)?;
    let options = hm_core::deploy::DeployOptions { bundle, ability, timeout_ms:180_000,
        hap: args["hap"].as_str().map(std::path::Path::new) };
    let report = hm_core::deploy::deploy_project(&root, &hdc, dev.target.as_deref(), options, &|| sess.guard_lease())?;
    let mut data = json!(report);
    if report.ok {
        // 部署成功后自动登记首屏快照，供后续 hm_run_steps 引用。
        let snap = sess.snapshot(&dev).ok();
        let mut lines = vec![report.headline()];
        if let Some(id) = snap {
            lines.push(format!("首屏快照已登记：{id}（可直接用于 hm_run_steps）"));
            data["snapshot"] = json!(id);
        }
        return Ok(structured(lines.join("\n"),data,true));
    }
    Ok(structured(report.headline(),data,false))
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

fn wants_brief(args: &Value) -> Result<bool, HmError> {
    args.get("brief").map_or(Some(false), Value::as_bool)
        .ok_or_else(|| HmError::invalid_action("brief 必须是布尔值。", ""))
}

fn tool_flow_run(args: &Value, session: &Arc<Mutex<Session>>) -> Result<Value, HmError> {
    use hm_core::flow::{plan_text, run_flow, run_flow_diagnosed, validate, DiagnoseRunCtx, FlowStore, RunOptions};
    let id_arg = args.get("flow").and_then(Value::as_str).ok_or_else(|| {
        HmError::invalid_action("缺少 flow 参数（`<category>/<slug>` 或文件路径）。", "")
    })?;
    let store = FlowStore::open()?;
    let (id, f) = store.load(id_arg)?;
    let steps = validate(&f)?;
    let u = |k: &str| args.get(k).and_then(Value::as_u64).map(|v| v as usize);
    let record_trail = args.get("record_trail").and_then(Value::as_bool).unwrap_or(false);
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
            .map(|m| {
                m.iter()
                    .map(|(k, v)| {
                        (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
    };
    let diag_case = match args.get("diagnose") {
        Some(v) if !v.is_null() => {
            let owner = session.lock().unwrap().owner.clone();
            let c = hm_core::diagnose::DiagnoseCase::from_value(v)?;
            c.validate_for_flow(&f, &steps, &opts, record_trail, &owner)?;
            Some(c)
        }
        _ => None,
    };
    let brief = wants_brief(args)?;
    if brief && diag_case.is_none() {
        return Err(HmError::invalid_action("精简诊断需要 diagnose 配置。", ""));
    }
    if args.get("dry_run").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(text_result(format!(
            "dry-run {id}\n{}",
            plan_text(&steps, opts.from, opts.to.unwrap_or(steps.len()))
        )));
    }
    let hdc = Hdc::detect()?;
    let mut sess = session.lock().unwrap();
    let dev = device_for(&hdc, &mut sess)?;
    if let Some(case) = &diag_case {
        let serial = dev.target.as_deref().ok_or_else(HmError::no_device)?;
        LeaseManager::new()?.check_free_or_owned(serial, &sess.owner)?;
        let mut ephemeral = Session::new(&sess.owner, Some(serial));
        let run_dir = FlowStore::new_run_dir(&id)?;
        let ctx = DiagnoseRunCtx {
            case,
            hdc: Some(&hdc),
            target: Some(serial),
        };
        let report = run_flow_diagnosed(
            &id,
            &f,
            &steps,
            &opts,
            Some(ctx),
            None,
            None,
            &mut ephemeral,
            &dev,
            &|ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
            &run_dir,
            &mut |_| {},
        )?;
        let mut data = json!(report);
        if brief {
            let summary = hm_core::brief::report(&data);
            return Ok(structured(summary.to_string(), summary, report.ok));
        }
        if !report.ok {
            data["error"] = json!("invalid_action");
            data["next_step"] = json!(if report.retry_safe {
                "修正后可重跑。"
            } else {
                "按 resume 提示用 from 续跑，不要从头重跑。"
            });
        }
        return Ok(structured(report.compact(), data, report.ok));
    }
    let run_dir = FlowStore::new_run_dir(&id)?;
    let report = run_flow(
        &id,
        &f,
        &steps,
        &opts,
        &mut sess,
        &dev,
        &|ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
        &run_dir,
        &mut |_| {},
    )?;
    if record_trail {
        hm_core::draft::DraftLog::record_if_active(&sess.owner, &report.replays);
    }
    if report.ok {
        Ok(text_result(report.compact()))
    } else {
        Err(HmError::new(
            hm_core::error::FailureKind::InvalidAction,
            report.compact(),
            if report.retry_safe {
                "修正后可重跑。"
            } else {
                "按 resume 提示用 from 续跑，不要从头重跑。"
            },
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

fn tool_flow_info(args: &Value) -> Result<Value, HmError> {
    use hm_core::flow::{plan_text, validate, FlowStore};
    let name = args["flow"].as_str().ok_or_else(|| HmError::invalid_action("缺少 flow", ""))?;
    let (id, flow) = FlowStore::open()?.load(name)?;
    let steps = validate(&flow)?;
    Ok(structured(
        format!("{id} · {}\n{}", flow.name, plan_text(&steps, 1, steps.len())),
        json!({"id":id,"name":flow.name,"app":flow.app,"risk":flow.risk,"inputs":flow.inputs,"steps":steps.len()}),
        true,
    ))
}

fn tool_flow_history(name: &str, args: &Value) -> Result<Value, HmError> {
    let store = hm_core::flow::FlowStore::open()?;
    let report = if name == "hm_flow_update" {
        store.update()?
    } else {
        let flow = args["flow"]
            .as_str()
            .ok_or_else(|| HmError::invalid_action("缺少 flow", ""))?;
        let run = args
            .get("run")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| HmError::invalid_action("run 需要字符串。", ""))
            })
            .transpose()?;
        let compare_to = args
            .get("compare_to")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| HmError::invalid_action("compare_to 需要字符串。", ""))
            })
            .transpose()?;
        let brief = wants_brief(args)?;
        let report = store.report(flow, run, compare_to)?;
        if let Some(seq) = args.get("evidence_seq") {
            if brief || run.is_none() || compare_to.is_some() {
                return Err(HmError::invalid_action("补查证据需指定 run，不能同时使用 brief 或 compare_to。", ""));
            }
            hm_core::brief::evidence(&report, seq.as_u64().unwrap_or(0))?
        } else if brief {
            hm_core::brief::report(&report)
        } else {
            report
        }
    };
    Ok(structured(report.to_string(), report, true))
}

fn tool_release(session: &Arc<Mutex<Session>>) -> Result<String, HmError> {
    let sess = session.lock().unwrap();
    if let Some(target) = &sess.target {
        LeaseManager::new()?.release(target, &sess.owner)?;
    }
    Ok("租约已释放。".into())
}

// ---- 工具 Schema ----

const RUN_STEPS_DESC: &str = "批量执行交互、导航、应用启停和条件等待，动作字段见 hm_capabilities。\
定位三选一：snapshot+element（来自 hm_elements）、label(+element_kind)、x+y（0..1 为比例）。\
导航后用 wait_for 等 app 或 label，而不是固定等待。首个失败即停；retry_safe=false 时按 resume 提示续跑，绝不整批重放。\
字段详情见 hm_capabilities。";

fn pixel_box_schema() -> Value {
    json!({"type":"array","minItems":4,"maxItems":4,"items":{"type":"integer","minimum":0}})
}

fn tool_defs() -> Value {
    let obj = |name: &str, desc: &str, schema: Value| json!({ "name": name, "description": desc, "inputSchema": schema });
    json!([
        obj("hm_status", "真机操作前检查 HDC、读屏和租约，支持 MCP Apps 时自动打开只读侧栏。", json!({"type":"object","properties":{}})),
        obj("hm_mirror", "控制本机已授权的投屏。status 只读统计，reset-stats 重置统计，stop 请求结束共享。不会启动采集或返回图像。", json!({
            "type":"object","additionalProperties":false,"required":["op"],
            "properties":{"op":{"type":"string","enum":["status","reset-stats","stop"]}}
        })),
        obj("hm_capabilities", "列出全部动作类型与字段（action_schema）", json!({"type":"object","properties":{}})),
        obj("hm_apps", "查找已安装的包名", json!({"type":"object","properties":{"filter":{"type":"string"}}})),
        obj("hm_app_info", "查询安装版本和启动入口，省略 bundle 时查询前台应用", json!({"type":"object","properties":{"bundle":{"type":"string"}}})),
        obj("hm_elements", "读屏。AI 优先 brief=true，只返回 [ID,类型,标签]。query 筛选，since 读取相同筛选条件的变化。", json!({"type":"object","properties":{"since":{"type":"string"},"query":{"type":"string","minLength":1},"brief":{"type":"boolean"}}})),
        obj("hm_visual","自绘界面连续点击。先 {} 返回 JPEG 和 frame。把同一画面中已能决定的独立目标一次提交，用预览图像素框 [左,上,右,下]。guard 选本页固定图标，targets 紧框可点击且点击后外观会变化的区域。每步只点一次，出现漂移就停。",json!({
            "type":"object","additionalProperties":false,"properties":{
            "frame":{"type":"string"},"guard":pixel_box_schema(),"targets":{"type":"array","minItems":1,"maxItems":12,"items":pixel_box_schema()}}})),
        obj("hm_read_text", "自绘页本地 OCR，只返回文字、置信度和原屏像素框。crop 为原屏 x,y,w,h 比例；核对输入时只框输入栏。", json!({"type":"object","additionalProperties":false,"properties":{
            "crop":{"type":"array","items":{"type":"number","minimum":0,"maximum":1},"minItems":4,"maxItems":4},
            "query":{"type":"string","minLength":1},"exact":{"type":"boolean"},
            "min_confidence":{"type":"number","minimum":0,"maximum":1},
            "wait_ms":{"type":"integer","minimum":0,"maximum":30000}}})),
        obj("hm_run_steps", RUN_STEPS_DESC, json!({
            "type":"object",
            "properties":{"brief":{"type":"boolean","description":"AI 优先启用，返回变更行及失败恢复信息"},"observe":{"type":"boolean"},"settle_ms":{"type":"integer","minimum":0,"maximum":10000},
                          "steps":{"type":"array","minItems":1,"maxItems":32,"items":{
                "type":"object",
                "properties":{"type":{"type":"string","enum": action::ACTIONS.iter().map(|a| a.name).collect::<Vec<_>>()}},
                "required":["type"]
            }}},
            "required":["steps"]
        })),
        obj("hm_screenshot", "返回 PNG 并保存到 dir（默认当前目录），save=false 仅返回图片", json!({"type":"object","properties":{
            "dir":{"type":"string"},"save":{"type":"boolean","default":true},"max_width":{"type":"integer","minimum":1},
            "crop":{"type":"array","items":{"type":"number"},"minItems":4,"maxItems":4}}})),
        obj("hm_debug_logs", "按已核实的进程与设备端 Unix 毫秒区间聚合 hilog 错误与 faultlog 崩溃栈", json!({
            "type":"object",
            "additionalProperties":false,
            "properties":{
                "pid":{"type":"integer","minimum":1},
                "since_ms":{"type":"integer","minimum":0},
                "until_ms":{"type":"integer","minimum":1},
                "limit":{"type":"integer","minimum":0,"maximum":500,"default":30}
            }
        })),
        obj("hm_diagnose", "实时按序增量诊断：start 核实实例并启动本地有界采集（最多 512 条/1 MiB），read 按 after_seq 游标非消费式读取新增证据或按 evidence_seq 补查单条，stop 结束并回收资源。", json!({
            "type":"object",
            "additionalProperties":false,
            "properties":{
                "op":{"type":"string","enum":["start","read","stop"]},
                "diagnose":{"type":"object","description":"op=start 时传入诊断配置"},
                "manual_stop":{"type":"boolean","description":"start 时设为 true 可取消空闲超时。通过 stop、hm_release 或结束 MCP 连接回收。"},
                "run_id":{"type":"string","description":"op=read/stop 时传入 start 返回的 run_id"},
                "after_seq":{"type":"integer","minimum":0,"description":"op=read 游标，只返回 seq > after_seq 的事件"},
                "brief":{"type":"boolean","description":"read 返回限长摘要，保留游标及证据编号"},
                "wait_ms":{"type":"integer","minimum":0,"maximum":10000,"description":"read 等待新事件的最长毫秒数"},
                "limit":{"type":"integer","minimum":1,"maximum":200,"default":20},
                "evidence_seq":{"type":"integer","minimum":1,"description":"按证据编号补查单条证据（禁止传本地路径）"}
            },
            "required":["op"]
        })),
        obj("hm_dev_deploy", "一键构建→安装→启动→等首屏→聚合报错", json!({
            "type":"object",
            "properties":{"project":{"type":"string"},"bundle":{"type":"string"},"ability":{"type":"string"},"hap":{"type":"string"}},
            "required":["project","bundle"]
        })),
        obj("hm_flow_list", "列出已保存的 flow（可按 app / category 过滤）", json!({
            "type":"object","properties":{"app":{"type":"string"},"category":{"type":"string"}}
        })),
        obj("hm_flow_update", "显式同步 Flow 仓库并重新索引", json!({"type":"object","properties":{}})),
        obj("hm_flow_report", "查看最近一次或指定运行的结果、失败事件，或通过 compare_to 与基线运行做只读同条件复测比对", json!({
            "type":"object",
            "additionalProperties":false,
            "properties":{
                "flow":{"type":"string"},
                "run":{"type":"string","description":"可选运行目录编号"},
                "brief":{"type":"boolean","description":"只返回可核验的诊断摘要"},
                "evidence_seq":{"type":"integer","minimum":1,"description":"配合 run 补查单条证据"},
                "compare_to":{"type":"string","description":"可选基线运行目录编号（只读同条件比对）"}
            },
            "required":["flow"]
        })),
        obj("hm_flow_info", "离线查看 flow 的输入与步骤", json!({"type":"object","properties":{"flow":{"type":"string"}},"required":["flow"]})),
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
                "record_trail":{"type":"boolean","description":"把本次运行的步骤也录进草稿"},
                "diagnose":{"type":"object","description":"可选真机诊断配置（bundle/fixture/watch/web）"},
                "brief":{"type":"boolean","description":"配合 diagnose 只回传精简结果及证据编号"}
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

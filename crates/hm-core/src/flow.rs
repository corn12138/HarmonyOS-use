//! Flow：保存下来、可离线校验、按步回放的动作序列。
//!
//! 每个设备步单独作为一批交给 batch 执行器，所以每步都有自己的 outcome、耗时与失败现场。
//! 任何一步都不自动重试；已有变更生效后失败，只给出 `--from N` 的续跑提示。

use crate::action::{parse_action, Action};
use crate::batch::{run_configured, BatchOptions, Replay};
use crate::device::Device;
use crate::diagnose::{
    extract_actual_watch, extract_expected_watch, match_watch_for_step, DiagnoseCase,
    DiagnosticsReport, RunCollector, Verdict,
};
use crate::error::{FailureKind, HmError};
use crate::hdc::Hdc;
use crate::lease::{now_ms, LeaseManager};
use crate::outcome::Outcome;
use crate::session::Session;
use crate::uitest::Element;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const PAUSE_MAX_MS: u64 = 60_000;
const COMMON_FIELDS: &[&str] = &["note", "optional", "settle_ms"];

// ---- 文件格式 ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    ReadOnly,
    #[default]
    Navigation,
    /// 会产生外部影响（下单、发消息、改设置）：运行必须显式 --confirm。
    SideEffect,
}

impl Risk {
    pub fn as_str(&self) -> &'static str {
        match self {
            Risk::ReadOnly => "read_only",
            Risk::Navigation => "navigation",
            Risk::SideEffect => "side_effect",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    pub description: String,
    /// 失败现场里出现该值时替换为 `<input:name>`；非 secret 的值也会被替换，此标记只影响展示。
    #[serde(default)]
    pub secret: bool,
}

/// v1 顶层字段是封闭的：拼错字段名直接报错，而不是被静默忽略。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub risk: Risk,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub inputs: BTreeMap<String, InputSpec>,
    #[serde(default)]
    pub example_inputs: BTreeMap<String, String>,
    #[serde(default)]
    pub verified_on: Vec<Value>,
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StepKind {
    Device(Action),
    Pause { ms: u64 },
    Mark { name: String },
    Screenshot { name: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub kind: StepKind,
    pub note: Option<String>,
    /// 失败且确定什么都没发送时跳过，继续下一步。
    pub optional: bool,
    pub settle_ms: u64,
    /// type 步引用的输入名；运行时替换为实际文本。
    pub input: Option<String>,
}

impl Step {
    pub fn describe(&self) -> String {
        let mut s = match &self.kind {
            StepKind::Device(Action::Type { target, .. }) if self.input.is_some() => {
                let base = Action::Type { text: String::new(), target: target.clone() }.describe();
                format!("{base} <input:{}>", self.input.as_deref().unwrap_or(""))
            }
            StepKind::Device(a) => a.describe(),
            StepKind::Pause { ms } => format!("pause {ms}ms"),
            StepKind::Mark { name } => format!("mark {name}"),
            StepKind::Screenshot { name } => format!("screenshot {name}"),
        };
        if self.optional {
            s.push_str(" [optional]");
        }
        if let Some(n) = &self.note {
            s.push_str(&format!(" — {n}"));
        }
        s
    }

    fn mutates(&self) -> bool {
        matches!(&self.kind, StepKind::Device(a) if a.mutates())
    }
}

pub fn parse_flow(raw: &str) -> Result<Flow, HmError> {
    serde_json::from_str(raw).map_err(|e| HmError::invalid_action(format!("flow 文件格式错误：{e}"), ""))
}

/// 离线校验：不需要设备，失败时点名第几步、哪个字段。
pub fn validate(flow: &Flow) -> Result<Vec<Step>, HmError> {
    let bad = |msg: String| HmError::invalid_action(msg, "");
    if flow.version != 1 {
        return Err(bad(format!("不支持的 flow version {}，当前只支持 1", flow.version)));
    }
    if flow.name.trim().is_empty() {
        return Err(bad("flow.name 不能为空".into()));
    }
    if flow.steps.is_empty() {
        return Err(bad("flow.steps 为空".into()));
    }
    let total = flow.steps.len();
    let mut steps = Vec::with_capacity(total);
    for (i, v) in flow.steps.iter().enumerate() {
        let step = parse_step(v, flow).map_err(|m| bad(format!("第 {}/{total} 步不合法：{m}", i + 1)))?;
        steps.push(step);
    }
    for name in flow.inputs.keys() {
        if !steps.iter().any(|s| s.input.as_deref() == Some(name)) {
            return Err(bad(format!("声明了输入 \"{name}\" 但没有任何 type 步使用它")));
        }
    }
    for name in flow.example_inputs.keys() {
        if !flow.inputs.contains_key(name) {
            return Err(bad(format!("example_inputs 里的 \"{name}\" 未在 inputs 中声明")));
        }
    }
    Ok(steps)
}

fn parse_step(v: &Value, flow: &Flow) -> Result<Step, String> {
    let obj = v.as_object().ok_or("步骤必须是对象")?;
    let kind = obj.get("kind").or_else(|| obj.get("type")).and_then(Value::as_str).ok_or("缺少 kind 字段")?;
    let note = obj.get("note").and_then(Value::as_str).map(str::to_string);
    let optional = obj.get("optional").and_then(Value::as_bool).unwrap_or(false);
    let settle_ms = obj.get("settle_ms").and_then(Value::as_u64).unwrap_or(0);

    let only = |allowed: &[&str]| -> Result<(), String> {
        for k in obj.keys() {
            let k = k.as_str();
            if k != "kind" && k != "type" && !COMMON_FIELDS.contains(&k) && !allowed.contains(&k) {
                return Err(format!("{kind} 不接受字段 \"{k}\""));
            }
        }
        Ok(())
    };
    let name_field = |what: &str| -> Result<String, String> {
        let n = obj.get("name").and_then(Value::as_str).unwrap_or("");
        if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("{what}.name 必须是非空的字母/数字/-/_"));
        }
        Ok(n.to_string())
    };

    let mut input = None;
    let kind = match kind {
        "pause" => {
            only(&["ms"])?;
            let ms = obj.get("ms").and_then(Value::as_u64).ok_or("pause 缺少 ms")?;
            if ms > PAUSE_MAX_MS {
                return Err(format!("pause 上限 {PAUSE_MAX_MS}ms；等界面变化请用 wait_for"));
            }
            StepKind::Pause { ms }
        }
        "mark" => {
            only(&["name"])?;
            StepKind::Mark { name: name_field("mark")? }
        }
        "screenshot" => {
            only(&["name"])?;
            StepKind::Screenshot { name: name_field("screenshot")? }
        }
        _ => {
            let mut action_obj: Map<String, Value> =
                obj.iter().filter(|(k, _)| !COMMON_FIELDS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
            if let Some(name) = action_obj.remove("input") {
                if kind != "type" {
                    return Err("只有 type 步可以引用 input".into());
                }
                if action_obj.contains_key("text") {
                    return Err("type 步的 text 与 input 只能二选一".into());
                }
                let name = name.as_str().ok_or("input 必须是字符串")?.to_string();
                if !flow.inputs.contains_key(&name) {
                    return Err(format!("引用了未声明的输入 \"{name}\""));
                }
                action_obj.insert("text".into(), Value::String(String::new()));
                input = Some(name);
            }
            StepKind::Device(parse_action(&Value::Object(action_obj))?)
        }
    };
    Ok(Step { kind, note, optional, settle_ms, input })
}

/// dry-run 与 `flow info` 用的步骤清单。
pub fn plan_text(steps: &[Step], from: usize, to: usize) -> String {
    steps
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let n = i + 1;
            let mark = if n < from || n > to { "  skip" } else { "" };
            format!("{n:>3}. {}{mark}", s.describe())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---- 运行 ----

#[derive(Debug, Clone)]
pub struct RunOptions {
    /// 从 1 计，含两端。
    pub from: usize,
    pub to: Option<usize>,
    pub confirm: bool,
    pub timeout_scale: f64,
    pub preflight: bool,
    pub screenshot_each: bool,
    pub inputs: BTreeMap<String, String>,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions {
            from: 1,
            to: None,
            confirm: false,
            timeout_scale: 1.0,
            preflight: true,
            screenshot_each: false,
            inputs: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FlowReport {
    pub ok: bool,
    pub flow: String,
    pub run_dir: String,
    pub total: usize,
    pub executed: usize,
    pub skipped: usize,
    #[serde(default)]
    pub attempted_actions: usize,
    pub applied_actions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<usize>,
    pub retry_safe: bool,
    pub headline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_hint: Option<String>,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<DiagnosticsReport>,
    /// 成功设备步的可回放形式；默认不进草稿，`--record-trail` 时由调用方记录。
    #[serde(skip)]
    pub replays: Vec<Replay>,
}

impl FlowReport {
    pub fn compact(&self) -> String {
        let mut out = vec![self.headline.clone()];
        out.push(format!(
            "executed={} skipped={} attempted={} applied={} retry_safe={} · {}ms",
            self.executed,
            self.skipped,
            self.attempted_actions,
            self.applied_actions,
            self.retry_safe,
            self.elapsed_ms
        ));
        if let Some(d) = &self.diagnostics {
            out.push(format!(
                "diagnose: run_id={} verdict={:?} layer={} expected={} actual={}",
                d.run_id,
                d.verdict,
                d.layer,
                d.expected.as_ref().map_or_else(|| "null".into(), Value::to_string),
                d.actual.as_ref().map_or_else(|| "null".into(), Value::to_string),
            ));
        }
        if let Some(h) = &self.resume_hint {
            out.push(format!("resume: {h}"));
        }
        out.push(format!("run_dir: {}", self.run_dir));
        out.join("\n")
    }
}

/// 写 events.jsonl，同时回调给调用方（CLI 打到 stderr，MCP 忽略）。
struct EventLog<'a> {
    file: std::fs::File,
    start_ms: u64,
    on_event: &'a mut dyn FnMut(&Value),
}

impl EventLog<'_> {
    fn emit(&mut self, event: &str, mut fields: Value) -> u64 {
        let ts = now_ms();
        if let Value::Object(m) = &mut fields {
            m.insert("event".into(), event.into());
            m.insert("ts_ms".into(), ts.into());
            m.insert("ts".into(), utc_iso(ts).into());
            m.insert("t_ms".into(), (ts.saturating_sub(self.start_ms)).into());
        }
        let _ = writeln!(self.file, "{fields}");
        (self.on_event)(&fields);
        ts.saturating_sub(self.start_ms)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_flow(
    flow_id: &str,
    flow: &Flow,
    steps: &[Step],
    opts: &RunOptions,
    sess: &mut Session,
    dev: &dyn Device,
    sleep: &dyn Fn(u64),
    run_dir: &Path,
    on_event: &mut dyn FnMut(&Value),
) -> Result<FlowReport, HmError> {
    run_flow_diagnosed(
        flow_id, flow, steps, opts, None, None, None, sess, dev, sleep, run_dir, on_event,
    )
}

pub struct DiagnoseRunCtx<'a> {
    pub case: &'a DiagnoseCase,
    pub hdc: Option<&'a Hdc>,
    pub target: Option<&'a str>,
}

/// 运行前拒绝（什么都没发送）的情况返回 Err；开始执行后的任何结局都在 FlowReport 里。
#[allow(clippy::too_many_arguments)]
pub fn run_flow_diagnosed(
    flow_id: &str,
    flow: &Flow,
    steps: &[Step],
    opts: &RunOptions,
    diag_ctx: Option<DiagnoseRunCtx<'_>>,
    _reserved_hook: Option<()>,
    _reserved_ext: Option<()>,
    sess: &mut Session,
    dev: &dyn Device,
    sleep: &dyn Fn(u64),
    run_dir: &Path,
    on_event: &mut dyn FnMut(&Value),
) -> Result<FlowReport, HmError> {
    let total = steps.len();
    let to = opts.to.unwrap_or(total);
    if opts.from == 0 || opts.from > total || to < opts.from || to > total {
        return Err(HmError::invalid_action(format!("--from/--to 超出范围：共 {total} 步"), ""));
    }
    if flow.risk == Risk::SideEffect && !opts.confirm {
        return Err(HmError::invalid_action(
            format!(
                "flow「{}」标记为 side_effect，运行需要 --confirm（MCP: confirm:true）",
                flow.name
            ),
            "",
        ));
    }
    check_inputs(flow, steps, opts)?;
    if let Some(ctx) = &diag_ctx {
        ctx.case.validate_for_flow(flow, steps, opts, false, &sess.owner)?;
    }

    std::fs::create_dir_all(run_dir).map_err(HmError::from_io)?;
    let start_ms = now_ms();
    let run_name = run_dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| run_id(start_ms));
    let mut log = EventLog {
        file: std::fs::File::create(run_dir.join("events.jsonl")).map_err(HmError::from_io)?,
        start_ms,
        on_event,
    };
    log.emit(
        "flow_start",
        json!({"flow": flow_id, "name": flow.name, "total": total, "from": opts.from, "to": to, "timeout_scale": opts.timeout_scale}),
    );

    let starts_with_target_launch = diag_ctx.as_ref().is_some_and(|ctx| {
        steps
            .get(opts.from.saturating_sub(1))
            .is_some_and(|s| matches!(&s.kind, StepKind::Device(Action::LaunchApp { app, .. }) if app == &ctx.case.bundle))
    });
    let mut collector = match &diag_ctx {
        Some(ctx) => match RunCollector::start(
            run_name,
            flow_id,
            flow,
            ctx.case,
            (opts.from, to),
            starts_with_target_launch,
            ctx.hdc,
            ctx.target,
            dev,
        ) {
            Ok(c) => Some(c),
            Err(e) => {
                log.emit("flow_end", json!({"ok": false, "error": e.kind.as_str(), "headline": e.headline, "preflight": true}));
                return Err(e);
            }
        },
        None => {
            if opts.preflight {
                if let Err(e) = dev.layout() {
                    log.emit("flow_end", json!({"ok": false, "error": e.kind.as_str(), "headline": e.headline, "preflight": true}));
                    return Err(e);
                }
            }
            None
        }
    };

    let safe_diagnostics = collector.is_some();
    let mut executed = 0usize;
    let mut skipped = 0usize;
    let mut attempted = 0usize;
    let mut applied = 0usize;
    let mut failure: Option<(usize, Outcome, String, Option<Value>)> = None;
    let mut replays = Vec::new();
    let mut final_expected: Option<Value> = None;
    let mut final_actual: Option<Value> = None;
    let mut final_actual_reliable = false;
    let mut pending_launch = None;

    for (i, step) in steps.iter().enumerate() {
        let n = i + 1;
        if n < opts.from || n > to {
            continue;
        }
        let step_desc = if safe_diagnostics {
            crate::redact::redact_text(&step.describe(), &[])
        } else {
            step.describe()
        };
        log.emit("step_start", json!({"step": n, "action": step_desc}));
        if let Some(col) = collector.as_mut() {
            col.before_step(n, step.mutates());
        }
        let t0 = now_ms();
        let diagnose_bundle = collector.as_ref().map(|c| c.case.bundle.as_str());
        let (outcome, headline, error, replay, last_layout, step_attempted) = exec_step(
            step,
            opts,
            safe_diagnostics,
            diagnose_bundle,
            sess,
            dev,
            sleep,
            run_dir,
            &mut log,
        );
        if let Some(col) = collector.as_mut() {
            col.after_step(n, step.mutates(), last_layout.as_ref());
        }
        if let Some(mut r) = replay {
            // flow 里引用 input 的 type 步，录进草稿时仍保持 input 引用。
            if let Some(name) = &step.input {
                r.step.insert("input".into(), name.clone().into());
                r.typed = None;
            }
            replays.push(r);
        }
        if step_attempted {
            attempted += 1;
        }
        let ok = outcome == Outcome::Applied;
        if ok && step.mutates() {
            applied += 1;
        }

        if let Some(col) = collector.as_mut() {
            let is_launch = matches!(&step.kind, StepKind::Device(Action::LaunchApp { .. }));
            if is_launch && ok {
                pending_launch = Some(n);
            }
            if ok && matches!(step.kind, StepKind::Device(Action::WaitFor { .. }))
                && last_layout.as_ref().and_then(|l| l.bundle.as_ref()) == Some(&col.case.bundle)
            {
                pending_launch = None;
            }
            if !is_launch {
                if let Some(l) = last_layout.as_ref() {
                    match l.bundle.as_deref() {
                        None => col.add_gap("window", "window_bundle_unverified", Some(n)),
                        Some(fg) if fg != col.case.bundle => {
                            col.add_gap("window", "target_window_mismatch", Some(n));
                        }
                        Some(_) => {}
                    }
                } else if let Some(detail) = error
                    .as_ref()
                    .and_then(|e| e.get("detail"))
                    .and_then(Value::as_str)
                {
                    if detail == "target_window_mismatch" || detail == "window_bundle_unverified" {
                        col.add_gap("window", detail, Some(n));
                    }
                }
            }
            match &step.kind {
                StepKind::Device(Action::WaitFor { expect, .. }) => {
                    if let Some(w) = match_watch_for_step(col.case, n, expect) {
                        if let Some(exp) = extract_expected_watch(w, expect) {
                            final_expected = Some(json!(exp));
                        }
                        match extract_actual_watch(last_layout.as_ref(), &col.case.bundle, w) {
                            Ok(val) => {
                                if col.env.initial_value.is_none() && applied == 0 {
                                    col.env.initial_value = Some(val);
                                }
                                final_actual = Some(json!(val));
                                final_actual_reliable = true;
                                col.push_evidence(
                                    Some(n),
                                    "layout",
                                    None,
                                    None,
                                    Some(json!(val)),
                                    None,
                                );
                            }
                            Err(gap_reason) => {
                                final_actual = None;
                                final_actual_reliable = false;
                                col.add_gap("layout", gap_reason, Some(n));
                            }
                        }
                    } else if let Some(l) = last_layout.as_ref() {
                        let matched = l.bundle.as_deref() == Some(col.case.bundle.as_str());
                        col.push_evidence(
                            Some(n),
                            "layout",
                            Some("wait_for"),
                            Some(outcome),
                            None,
                            Some(json!({"elements": l.elements.len(), "bundle_matched": matched})),
                        );
                    } else if !ok {
                        col.add_gap("layout", "layout_read_failed", Some(n));
                    }
                }
                StepKind::Device(a) => {
                    col.push_evidence(Some(n), "action", Some(a.name()), Some(outcome), None, None);
                }
                _ => {}
            }
        }

        log.emit(
            "step_end",
            json!({
                "step": n,
                "ok": ok,
                "outcome": outcome,
                "attempted": step_attempted,
                "retry_safe": outcome != Outcome::Unknown,
                "elapsed_ms": now_ms().saturating_sub(t0),
                "headline": headline,
                "error": error.as_ref().and_then(|e| e.get("error")).cloned(),
            }),
        );
        if opts.screenshot_each && !safe_diagnostics {
            let _ = dev.screenshot(&run_dir.join(format!("step-{n:03}.png")));
        }
        if ok {
            executed += 1;
            if step.settle_ms > 0 {
                sleep(scaled(step.settle_ms, opts.timeout_scale));
                if let Some(obs) = sess.observe(dev, &[]) {
                    log.emit("settled", json!({"step": n, "snapshot": obs.snapshot, "app": obs.bundle, "elements": obs.element_count}));
                }
            }
            continue;
        }
        // optional 只放过「确定什么都没发送」的失败；结果未知仍然中止。
        if step.optional && outcome == Outcome::Rejected {
            skipped += 1;
            log.emit("step_skipped", json!({"step": n, "reason": headline}));
            continue;
        }
        failure = Some((n, outcome, headline, error));
        break;
    }

    let elapsed_ms = now_ms().saturating_sub(start_ms);
    let run_dir_s = run_dir.display().to_string();
    let mut report = match failure {
        None => FlowReport {
            ok: true,
            flow: flow_id.into(),
            run_dir: run_dir_s,
            total,
            executed,
            skipped,
            attempted_actions: attempted,
            applied_actions: applied,
            failed_step: None,
            retry_safe: true,
            headline: format!("flow {flow_id} 完成：第 {}–{to} 步全部通过。", opts.from),
            resume_hint: None,
            elapsed_ms,
            diagnostics: None,
            replays: vec![],
        },
        Some((n, outcome, headline, error)) => {
            if !safe_diagnostics {
                capture_failure(dev, run_dir, opts);
            }
            let code = error
                .as_ref()
                .and_then(|e| e.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("failed");
            let detail =
                error.as_ref().and_then(|e| e.get("detail")).and_then(Value::as_str).unwrap_or("");
            let unknown = outcome == Outcome::Unknown;
            let resume_hint = if unknown {
                Some(format!(
                    "第 {n} 步结果未知：先 `hmos elements` 读屏，未生效则 --from {n}，已生效则 --from {}。",
                    n + 1
                ))
            } else if applied > 0 {
                Some(format!("已有 {applied} 个变更生效，不要从头重跑：修正后 --from {n}。"))
            } else {
                None
            };
            let mut h = format!(
                "step {n}/{total} ({}) failed: {code} — {headline}",
                steps[n - 1].describe()
            );
            if !detail.is_empty() {
                h.push_str(&format!("\n  detail: {detail}"));
            }
            FlowReport {
                ok: false,
                flow: flow_id.into(),
                run_dir: run_dir_s,
                total,
                executed,
                skipped,
                attempted_actions: attempted,
                applied_actions: applied,
                failed_step: Some(n),
                retry_safe: !unknown && applied == 0 && attempted == 0,
                headline: h,
                resume_hint,
                elapsed_ms,
                diagnostics: None,
                replays: vec![],
            }
        }
    };
    if let Some(mut col) = collector {
        // 启动回执不能替代启动后对目标窗口的独立断言，暂停或标记也不能补足证据。
        if let Some(n) = pending_launch.filter(|_| report.ok) {
            col.add_gap("window", "launch_readback_missing", Some(n));
            report.headline = format!("第 {n} 步启动已发送，缺少后续 wait_for 验证。");
            report.retry_safe = false;
        }
        let has_win_gap = col.has_window_gap();
        let (verdict, layer, precond, actual_out) = if report.ok && !has_win_gap {
            (Verdict::Pass, "ui", Some(true), final_actual)
        } else if has_win_gap {
            let fstep = report.failed_step.unwrap_or(1);
            let pre = Some(fstep > opts.from || attempted > 0);
            (Verdict::Inconclusive, "window", pre, None)
        } else {
            let fstep = report.failed_step.unwrap_or(1);
            let pre = Some(fstep > opts.from || attempted > 0);
            if !report.retry_safe && applied == 0 && attempted > 0 {
                (Verdict::Inconclusive, "transport", pre, None)
            } else if final_actual_reliable {
                (Verdict::Fail, "ui", pre, final_actual)
            } else {
                (Verdict::Inconclusive, "ui", pre, None)
            }
        };
        if attempted > 0 {
            report.retry_safe = false;
        }
        let diag = col.finish(
            verdict,
            layer,
            report.failed_step,
            precond,
            final_expected,
            actual_out,
            attempted,
            applied,
            report.retry_safe,
            None,
            run_dir,
        );
        if diag.verdict != Verdict::Pass {
            report.ok = false;
        }
        report.diagnostics = Some(diag);
    }
    report.elapsed_ms = log.emit(
        "flow_end",
        json!({
            "ok": report.ok,
            "failed_step": report.failed_step,
            "attempted_actions": report.attempted_actions,
            "applied_actions": applied,
            "retry_safe": report.retry_safe
        }),
    );
    Ok(FlowReport { replays, ..report })
}

fn check_inputs(flow: &Flow, steps: &[Step], opts: &RunOptions) -> Result<(), HmError> {
    for k in opts.inputs.keys() {
        if !flow.inputs.contains_key(k) {
            let known: Vec<&str> = flow.inputs.keys().map(String::as_str).collect();
            return Err(HmError::invalid_action(
                format!("未知输入 \"{k}\"，此 flow 接受：{}", if known.is_empty() { "（无）".into() } else { known.join(", ") }),
                "",
            ));
        }
    }
    let needed: Vec<&str> = steps.iter().filter_map(|s| s.input.as_deref()).filter(|n| !opts.inputs.contains_key(*n)).collect();
    if !needed.is_empty() {
        let hint: Vec<String> = needed.iter().map(|n| format!("--input {n}=…")).collect();
        return Err(HmError::invalid_action(format!("缺少输入：{}", hint.join(" ")), ""));
    }
    Ok(())
}

fn scaled(ms: u64, scale: f64) -> u64 {
    (ms as f64 * scale.max(0.1)).round() as u64
}

#[allow(clippy::too_many_arguments)]
fn exec_step(
    step: &Step,
    opts: &RunOptions,
    safe_diagnostics: bool,
    diagnose_bundle: Option<&str>,
    sess: &mut Session,
    dev: &dyn Device,
    sleep: &dyn Fn(u64),
    run_dir: &Path,
    log: &mut EventLog,
) -> (Outcome, String, Option<Value>, Option<Replay>, Option<crate::uitest::Layout>, bool) {
    match &step.kind {
        StepKind::Pause { ms } => {
            sleep(scaled(*ms, opts.timeout_scale));
            (Outcome::Applied, format!("暂停 {ms}ms"), None, None, None, false)
        }
        StepKind::Mark { name } => {
            log.emit("mark", json!({"name": name}));
            (Outcome::Applied, format!("mark {name}"), None, None, None, false)
        }
        StepKind::Screenshot { name } => match dev.screenshot(&run_dir.join(format!("{name}.png"))) {
            Ok(()) => (Outcome::Applied, format!("已截图 {name}.png"), None, None, None, false),
            Err(e) => (Outcome::Rejected, e.headline.clone(), Some(e.to_json()), None, None, false),
        },
        StepKind::Device(action) => {
            let mut action = action.clone();
            if let (Action::Type { text, .. }, Some(name)) = (&mut action, &step.input) {
                *text = opts.inputs.get(name).cloned().unwrap_or_default();
            }
            if let Action::WaitFor { timeout_ms, .. } = &mut action {
                *timeout_ms = scaled(*timeout_ms, opts.timeout_scale);
            }
            let r = run_configured(
                sess,
                dev,
                std::slice::from_ref(&action),
                sleep,
                BatchOptions {
                    observe: false,
                    settle_ms: 0,
                    brief: false,
                    safe_diagnostics,
                    diagnose_bundle: diagnose_bundle.map(str::to_string),
                },
            );
            let s = r.steps.into_iter().next().expect("单步批次必有一个结果");
            (s.outcome, s.headline, s.error, s.replay, s.last_layout, s.attempted_mutation)
        }
    }
}

/// 失败现场：元素树（脱敏）、截图、错误日志。每项尽力而为，任何一项失败都不影响报告。
fn capture_failure(dev: &dyn Device, run_dir: &Path, opts: &RunOptions) {
    if let Ok(layout) = dev.layout() {
        let els: Vec<Element> = layout.elements.into_iter().map(|e| redact(e, &opts.inputs)).collect();
        let body = json!({"app": layout.bundle, "elements": els});
        let _ = std::fs::write(run_dir.join("failure-elements.json"), serde_json::to_vec_pretty(&body).unwrap_or_default());
    }
    let _ = dev.screenshot(&run_dir.join("failure.png"));
    if let Ok(logs) = dev.recent_errors() {
        let _ = std::fs::write(run_dir.join("failure-hilog.txt"), logs);
    }
}

/// 输入值替换为 `<input:name>`；其余可编辑框的内容一律 `<redacted>`。截图不做脱敏。
fn redact(mut e: Element, inputs: &BTreeMap<String, String>) -> Element {
    let editable =
        ["TextInput", "TextArea", "Search", "TextField"].iter().any(|k| e.class.contains(k));
    for field in [&mut e.text, &mut e.hint, &mut e.description, &mut e.identifier] {
        if let Some((name, _)) =
            inputs.iter().find(|(_, v)| !v.is_empty() && field.contains(v.as_str()))
        {
            *field = format!("<input:{name}>");
        } else if editable && !field.is_empty() {
            *field = "<redacted>".into();
        }
    }
    e
}

// ---- 存储 ----

#[derive(Debug, Clone, Serialize)]
pub struct FlowEntry {
    pub id: String,
    pub name: String,
    pub app: Option<String>,
    pub category: Option<String>,
    pub risk: Risk,
    pub steps: usize,
    /// 校验失败时的首句；合法为 None。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid: Option<String>,
}

pub struct FlowStore {
    pub dir: PathBuf,
}

impl FlowStore {
    /// HMOS_USE_FLOWS_DIR 或 ~/.hmos-use/flows。
    pub fn open() -> Result<FlowStore, HmError> {
        let dir = match std::env::var("HMOS_USE_FLOWS_DIR") {
            Ok(d) => PathBuf::from(d),
            Err(_) => LeaseManager::home_dir()?.join("flows"),
        };
        Ok(FlowStore { dir })
    }

    /// 参数是本机已存在的文件路径时直接读；否则按 `<category>/<slug>` 在仓库里找。
    pub fn load(&self, id_or_path: &str) -> Result<(String, Flow), HmError> {
        let as_path = Path::new(id_or_path);
        let (id, path) = if as_path.is_file() {
            let stem = as_path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            (stem, as_path.to_path_buf())
        } else {
            let id = id_or_path.trim_end_matches(".json").to_string();
            if id.split('/').any(|p| p.is_empty() || p == "..") {
                return Err(HmError::invalid_action(format!("非法 flow ID \"{id_or_path}\""), ""));
            }
            let p = self.dir.join(format!("{id}.json"));
            (id, p)
        };
        let raw = std::fs::read_to_string(&path).map_err(|_| {
            HmError::new(
                FailureKind::InvalidAction,
                format!("找不到 flow \"{id_or_path}\"。"),
                "运行 `hmos flow list` 查看已有 flow，或直接传 JSON 文件路径。",
                path.display().to_string(),
            )
        })?;
        Ok((id, parse_flow(&raw)?))
    }

    pub fn list(&self, app: Option<&str>, category: Option<&str>) -> Vec<FlowEntry> {
        let mut out = Vec::new();
        let mut stack = vec![self.dir.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for ent in rd.flatten() {
                let p = ent.path();
                if ent.file_type().is_ok_and(|ty| ty.is_symlink()) {
                    continue;
                }
                if p.is_dir() {
                    if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
                        stack.push(p);
                    }
                    continue;
                }
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(rel) = p.strip_prefix(&self.dir) else { continue };
                let id = rel.with_extension("").to_string_lossy().replace('\\', "/");
                let entry = match std::fs::read_to_string(&p)
                    .map_err(HmError::from_io)
                    .and_then(|r| parse_flow(&r))
                {
                    Ok(f) => FlowEntry {
                        invalid: validate(&f).err().map(|e| e.headline),
                        id,
                        name: f.name,
                        app: f.app,
                        category: f.category,
                        risk: f.risk,
                        steps: f.steps.len(),
                    },
                    Err(e) => FlowEntry {
                        id,
                        name: String::new(),
                        app: None,
                        category: None,
                        risk: Risk::default(),
                        steps: 0,
                        invalid: Some(e.headline),
                    },
                };
                // 未写 category 时以所在目录为准，与 ID 的第一段一致。
                let cat = entry
                    .category
                    .clone()
                    .or_else(|| entry.id.split_once('/').map(|(c, _)| c.to_string()));
                if app.is_some_and(|a| entry.app.as_deref() != Some(a))
                    || category.is_some_and(|c| cat.as_deref() != Some(c))
                {
                    continue;
                }
                out.push(entry);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// 校验后写入仓库：`id` 为 `<category>/<slug>`，未写 category 时取 ID 的第一段。
    pub fn publish(&self, flow: &Flow, id: &str, overwrite: bool) -> Result<PathBuf, HmError> {
        let parts: Vec<&str> = id.split('/').collect();
        let ok_part = |p: &str| {
            !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        if parts.len() != 2 || !parts.iter().all(|p| ok_part(p)) {
            return Err(HmError::invalid_action(
                format!("flow ID \"{id}\" 必须是 <category>/<slug>，只含字母、数字、-、_"),
                "",
            ));
        }
        validate(flow)?;
        let mut flow = flow.clone();
        if flow.category.is_none() {
            flow.category = Some(parts[0].to_string());
        }
        let path = self.dir.join(format!("{id}.json"));
        if path.exists() && !overwrite {
            return Err(HmError::new(
                FailureKind::InvalidAction,
                format!("flow {id} 已存在，未覆盖。"),
                "确认要替换时加 --overwrite（MCP: overwrite:true）。",
                path.display().to_string(),
            ));
        }
        std::fs::create_dir_all(path.parent().unwrap_or(&self.dir)).map_err(HmError::from_io)?;
        let body = serde_json::to_vec_pretty(&flow).map_err(HmError::from_json)?;
        let mut staging = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(&self.dir))
            .map_err(HmError::from_io)?;
        std::io::Write::write_all(&mut staging, &body).map_err(HmError::from_io)?;
        if overwrite { staging.persist(&path) } else { staging.persist_noclobber(&path) }
            .map_err(|e| HmError::from_io(e.error))?;
        Ok(path)
    }

    /// 本次运行的目录：~/.hmos-use/flow-runs/<flow>/<UTC 时间戳>。
    pub fn new_run_dir(flow_id: &str) -> Result<PathBuf, HmError> {
        let parent = crate::flow_history::runs_dir(flow_id)?;
        std::fs::create_dir_all(&parent).map_err(HmError::from_io)?;
        Ok(tempfile::Builder::new()
            .prefix(&format!("{}-", run_id(now_ms())))
            .tempdir_in(parent)
            .map_err(HmError::from_io)?
            .keep())
    }
}

fn civil(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant 的公有领域日期公式 https://howardhinnant.github.io/date_algorithms.html#civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn split_ms(ms: u64) -> (i64, u32, u32, u64, u64, u64, u64) {
    let secs = ms / 1000;
    let (y, mo, d) = civil((secs / 86_400) as i64);
    let rem = secs % 86_400;
    (y, mo, d, rem / 3600, rem % 3600 / 60, rem % 60, ms % 1000)
}

pub fn utc_iso(ms: u64) -> String {
    let (y, mo, d, h, mi, s, milli) = split_ms(ms);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{milli:03}Z")
}

fn run_id(ms: u64) -> String {
    let (y, mo, d, h, mi, s, milli) = split_ms(ms);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{milli:03}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::fake::{el, layout, FakeDevice};
    use crate::uitest::Layout;

    fn no_sleep(_: u64) {}

    fn sample() -> Flow {
        parse_flow(
            &json!({
                "version": 1, "name": "登录", "app": "com.example", "category": "demo",
                "inputs": {"user": {"description": "用户名"}},
                "steps": [
                    {"kind": "launch_app", "app": "com.example"},
                    {"kind": "wait_for", "expect": {"label": "登录"}, "timeout_ms": 1000},
                    {"kind": "mark", "name": "login_ready"},
                    {"kind": "tap", "label": "跳过", "optional": true, "note": "广告页有时不出现"},
                    {"kind": "type", "label": "请输入用户名", "input": "user"},
                    {"kind": "tap", "label": "登录", "element_kind": "Button"}
                ]
            })
            .to_string(),
        )
        .unwrap()
    }

    fn login_screen() -> Layout {
        let mut input = el("e1", "TextInput", "", (0, 0, 100, 50));
        input.hint = "请输入用户名".into();
        layout("com.example", vec![input, el("e2", "Button", "登录", (0, 100, 100, 150))])
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hmos-flow-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn session() -> Session {
        let mut s = Session::new("t", None);
        s.lease_guard = false;
        s
    }

    fn events(dir: &Path) -> Vec<Value> {
        std::fs::read_to_string(dir.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn validate_names_step_and_field() {
        let mut f = sample();
        f.steps[3] = json!({"kind": "tap", "lable": "跳过"});
        let e = validate(&f).unwrap_err();
        assert!(e.headline.contains("第 4/6 步") && e.headline.contains("lable"), "{}", e.headline);
    }

    #[test]
    fn closed_top_level_fields() {
        let e = parse_flow(r#"{"version":1,"name":"x","stpes":[],"steps":[]}"#).unwrap_err();
        assert!(e.headline.contains("stpes"), "{}", e.headline);
    }

    #[test]
    fn inputs_must_be_declared_and_used() {
        let mut f = sample();
        f.inputs.insert("unused".into(), InputSpec { description: "x".into(), secret: false });
        assert!(validate(&f).unwrap_err().headline.contains("unused"));
        let mut f = sample();
        f.steps[4] = json!({"kind": "type", "input": "nope"});
        assert!(validate(&f).unwrap_err().headline.contains("nope"));
        let mut f = sample();
        f.steps[0] = json!({"kind": "tap", "label": "A", "input": "user"});
        assert!(validate(&f).is_err(), "只有 type 能引用 input");
    }

    #[test]
    fn runs_with_optional_skip_input_substitution_and_events() {
        let f = sample();
        let steps = validate(&f).unwrap();
        let dev = FakeDevice::new(vec![login_screen()]);
        let dir = tmp("ok");
        let opts =
            RunOptions { inputs: [("user".into(), "ann".into())].into(), ..Default::default() };
        let r = run_flow(
            "demo/login",
            &f,
            &steps,
            &opts,
            &mut session(),
            &dev,
            &no_sleep,
            &dir,
            &mut |_| {},
        )
        .unwrap();
        assert!(r.ok, "{}", r.compact());
        assert_eq!((r.executed, r.skipped, r.applied_actions), (5, 1, 3));
        let sent = dev.sent.borrow();
        assert_eq!(
            sent.as_slice(),
            ["launch com.example/AppAbility", "text Some((50, 25)) ann", "click 50 125"]
        );
        let ev = events(&dir);
        let kinds: Vec<&str> = ev.iter().map(|e| e["event"].as_str().unwrap()).collect();
        assert_eq!(kinds.first(), Some(&"flow_start"));
        assert_eq!(kinds.last(), Some(&"flow_end"));
        assert!(kinds.contains(&"mark") && kinds.contains(&"step_skipped"));
        assert!(ev.iter().all(|e| e["ts_ms"].is_u64() && e["ts"].as_str().unwrap().ends_with('Z')));
        assert!(
            !std::fs::read_to_string(dir.join("events.jsonl")).unwrap().contains("ann"),
            "事件里不得出现输入值"
        );
    }

    #[test]
    fn failure_after_mutation_captures_and_hints_resume() {
        let f = sample();
        let steps = validate(&f).unwrap();
        // 没有「登录」按钮：wait_for 超时，前面的 launch 已生效。
        let dev = FakeDevice::new(vec![layout("com.example", vec![el("e1", "TextInput", "ann", (0, 0, 1, 1))])]);
        let dir = tmp("fail");
        let opts = RunOptions { inputs: [("user".into(), "ann".into())].into(), ..Default::default() };
        let r = run_flow("demo/login", &f, &steps, &opts, &mut session(), &dev, &no_sleep, &dir, &mut |_| {}).unwrap();
        assert_eq!(r.failed_step, Some(2));
        assert!(!r.retry_safe);
        assert!(r.resume_hint.unwrap().contains("--from 2"));
        assert!(r.headline.contains("wait_timeout"));
        let cap = std::fs::read_to_string(dir.join("failure-elements.json")).unwrap();
        assert!(cap.contains("<input:user>") && !cap.contains("\"ann\""), "{cap}");
        assert!(dir.join("failure.png").exists() && dir.join("failure-hilog.txt").exists());
    }

    #[test]
    fn refusals_send_nothing() {
        let f = sample();
        let steps = validate(&f).unwrap();
        let dev = FakeDevice::new(vec![login_screen()]);
        let run = |opts: RunOptions| run_flow("x", &f, &steps, &opts, &mut session(), &dev, &no_sleep, &tmp("ref"), &mut |_| {});
        assert!(run(RunOptions::default()).unwrap_err().headline.contains("--input user="));
        let bad_input = RunOptions { inputs: [("user".into(), "a".into()), ("x".into(), "b".into())].into(), ..Default::default() };
        assert!(run(bad_input).unwrap_err().headline.contains("\"x\""));
        let mut se = f.clone();
        se.risk = Risk::SideEffect;
        let opts = RunOptions { inputs: [("user".into(), "a".into())].into(), ..Default::default() };
        let e = run_flow("x", &se, &steps, &opts, &mut session(), &dev, &no_sleep, &tmp("se"), &mut |_| {}).unwrap_err();
        assert!(e.headline.contains("--confirm"));
        assert!(dev.sent.borrow().is_empty());
    }

    #[test]
    fn from_to_window_only_runs_selected_steps() {
        let f = sample();
        let steps = validate(&f).unwrap();
        let dev = FakeDevice::new(vec![login_screen()]);
        let opts = RunOptions { from: 6, inputs: [("user".into(), "a".into())].into(), ..Default::default() };
        let r = run_flow("x", &f, &steps, &opts, &mut session(), &dev, &no_sleep, &tmp("from"), &mut |_| {}).unwrap();
        assert!(r.ok);
        assert_eq!(dev.sent.borrow().as_slice(), ["click 50 125"]);
    }

    #[test]
    fn store_lists_by_category_and_flags_invalid() {
        let dir = tmp("store");
        std::fs::create_dir_all(dir.join("demo")).unwrap();
        std::fs::write(dir.join("demo/login.json"), serde_json::to_string(&sample()).unwrap()).unwrap();
        std::fs::write(dir.join("demo/broken.json"), r#"{"version":2,"name":"b","steps":[{"kind":"back"}]}"#).unwrap();
        let store = FlowStore { dir: dir.clone() };
        let all = store.list(None, Some("demo"));
        assert_eq!(all.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["demo/broken", "demo/login"]);
        assert!(all[0].invalid.is_some() && all[1].invalid.is_none());
        assert!(store.list(Some("com.other"), None).is_empty());
        assert_eq!(store.load("demo/login").unwrap().1.name, "登录");
        assert!(store.load("../etc/passwd").is_err());
    }

    #[test]
    fn publish_sets_category_and_refuses_overwrite() {
        let dir = tmp("publish");
        let store = FlowStore { dir: dir.clone() };
        let mut f = sample();
        f.category = None;
        let p = store.publish(&f, "auth/login", false).unwrap();
        assert!(p.ends_with("auth/login.json"));
        assert_eq!(store.load("auth/login").unwrap().1.category.as_deref(), Some("auth"));
        assert!(store.publish(&f, "auth/login", false).unwrap_err().headline.contains("已存在"));
        assert!(store.publish(&f, "auth/login", true).is_ok());
        assert!(store.publish(&f, "../x", false).is_err());
        assert!(store.publish(&f, "nocategory", false).is_err());
    }

    #[test]
    fn run_returns_replays_keeping_input_refs() {
        let f = sample();
        let steps = validate(&f).unwrap();
        let dev = FakeDevice::new(vec![login_screen()]);
        let opts = RunOptions { inputs: [("user".into(), "ann".into())].into(), ..Default::default() };
        let r = run_flow("x", &f, &steps, &opts, &mut session(), &dev, &no_sleep, &tmp("trail"), &mut |_| {}).unwrap();
        // launch, wait_for, type, tap（optional 跳过的与 mark 不算）
        assert_eq!(r.replays.len(), 4);
        assert_eq!(r.replays[2].step["input"], "user");
        assert!(r.replays[2].typed.is_none());
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(utc_iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc_iso(1_796_000_000_123), "2026-11-30T00:53:20.123Z");
        assert_eq!(run_id(951_782_400_000), "20000229-000000-000");
    }
}

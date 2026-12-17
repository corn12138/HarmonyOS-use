//! 批处理执行器：CLI `act` 与 MCP `hm_run_steps` 共用。
//!
//! 语义与 android-use 对齐：
//! - 整批先校验（在 action::parse_steps 完成），不合法则一条输入都不发；
//! - 首个失败即停，区分「完成的步数」和「已生效的变更数」；
//! - 只要有变更已生效或结果未知，整批 retry_safe=false，给出从第几步续跑的提示；
//! - 结束时只读一次屏做增量观测，而不是每步都读。

use crate::action::{is_editable_class, resolve_label, visible_labels, Action, Direction, Expect, Target};
use crate::device::{Device, Key};
use crate::error::{FailureKind, HmError};
use crate::outcome::{ActionResult, Observation, Outcome};
use crate::session::{find_anchor, Session};
use crate::uitest::{Element, Layout};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::time::Instant;

pub const MAX_SETTLE_MS: u64 = 10_000;

#[derive(Debug, Clone)]
pub struct BatchOptions {
    pub observe: bool,
    pub settle_ms: u64,
    pub brief: bool,
    pub safe_diagnostics: bool,
    pub diagnose_bundle: Option<String>,
}

impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            observe: true,
            settle_ms: 0,
            brief: false,
            safe_diagnostics: false,
            diagnose_bundle: None,
        }
    }
}

impl BatchOptions {
    pub fn parse(input: &Value) -> Result<Self, HmError> {
        let mut options = Self::default();
        let Some(obj) = input.as_object().filter(|o| o.contains_key("steps")) else {
            return Ok(options);
        };
        for key in obj.keys() {
            if !matches!(key.as_str(), "steps" | "observe" | "settle_ms" | "brief") {
                return Err(HmError::invalid_action(format!("未知批次字段 {key}。"), ""));
            }
        }
        if let Some(value) = obj.get("brief") {
            options.brief = value
                .as_bool()
                .ok_or_else(|| HmError::invalid_action("brief 必须为布尔值。", ""))?;
        }
        if let Some(value) = obj.get("observe") {
            options.observe = value
                .as_bool()
                .ok_or_else(|| HmError::invalid_action("observe 必须为布尔值。", ""))?;
        }
        if let Some(value) = obj.get("settle_ms") {
            options.settle_ms =
                value.as_u64().filter(|ms| *ms <= MAX_SETTLE_MS).ok_or_else(|| {
                    HmError::invalid_action(
                        format!("settle_ms 需为 0 至 {MAX_SETTLE_MS} 的整数。"),
                        "",
                    )
                })?;
        }
        if !options.observe && options.settle_ms > 0 {
            return Err(HmError::invalid_action("settle_ms 需要 observe=true。", ""));
        }
        Ok(options)
    }
}

/// 一个成功步骤的可回放形式，供 flow draft 录制。
#[derive(Debug, Clone, PartialEq)]
pub struct Replay {
    /// flow 步骤 JSON（kind 写法）。type 步不含 text，文本在 `typed` 里单独保存。
    pub step: Map<String, Value>,
    pub typed: Option<String>,
    /// 非 None 表示回放可能不可靠（如坐标定位），值为原因。
    pub fragile: Option<&'static str>,
    /// 执行时的前台应用（读过屏才知道）。
    pub app: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepReport {
    /// 从 1 计。
    pub index: usize,
    pub action: String,
    pub outcome: Outcome,
    pub headline: String,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<serde_json::Value>,
    #[serde(skip)]
    pub replay: Option<Replay>,
    #[serde(skip)]
    pub last_layout: Option<Layout>,
    #[serde(skip)]
    pub observed_bundle: Option<String>,
    #[serde(skip)]
    pub attempted_mutation: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchReport {
    #[serde(skip)]
    baseline_id: Option<String>,
    pub ok: bool,
    pub total: usize,
    pub completed: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub attempted_actions: usize,
    pub applied_actions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<usize>,
    pub retry_safe: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_hint: Option<String>,
    pub elapsed_ms: u64,
    pub steps: Vec<StepReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation: Option<Observation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_error: Option<serde_json::Value>,
}

/// `sleep` 由调用方注入：真机传 thread::sleep，单测传空函数。
pub fn run_batch(
    sess: &mut Session,
    dev: &dyn Device,
    steps: &[Action],
    sleep: &dyn Fn(u64),
) -> BatchReport {
    run_batch_opts(sess, dev, steps, sleep, true)
}

/// `observe=false` 跳过末尾读屏：flow 一步一批，每步都读屏会让耗时翻倍。
pub fn run_batch_opts(
    sess: &mut Session,
    dev: &dyn Device,
    steps: &[Action],
    sleep: &dyn Fn(u64),
    observe: bool,
) -> BatchReport {
    run_configured(
        sess,
        dev,
        steps,
        sleep,
        BatchOptions {
            observe,
            ..Default::default()
        },
    )
}

pub fn run_configured(
    sess: &mut Session,
    dev: &dyn Device,
    steps: &[Action],
    sleep: &dyn Fn(u64),
    options: BatchOptions,
) -> BatchReport {
    run_traced(sess, dev, steps, sleep, options, None)
}

pub struct StepWindows<'a> {
    pub index: usize,
    pub action: &'a Action,
    pub outcome: Outcome,
    pub before: Option<&'a str>,
    pub after: Option<&'a str>,
}

pub fn run_traced(
    sess: &mut Session,
    dev: &dyn Device,
    steps: &[Action],
    sleep: &dyn Fn(u64),
    options: BatchOptions,
    trace: Option<&dyn Fn(StepWindows<'_>)>,
) -> BatchReport {
    let started = Instant::now();
    let baseline_id = sess.latest().map(|s| s.id.clone());
    let baseline: Vec<Element> = sess
        .latest()
        .filter(|_| options.observe)
        .map(|s| s.elements.clone())
        .unwrap_or_default();
    let mut reports = Vec::with_capacity(steps.len());
    let mut attempted_actions = 0usize;
    let mut applied_actions = 0usize;
    let mut stopped_at = None;
    let mut wait_frame = None;

    for (i, action) in steps.iter().enumerate() {
        // 仅批末成功等待的帧能作为动作后的观测；任何下一步都需要重新确认现场。
        wait_frame = None;
        let mut step_last_layout = None;
        let mut before = None;
        let t0 = Instant::now();
        let (res, replay, attempted_mutation) = if action.mutates() {
            match sess.guard_lease() {
                Ok(()) => {
                    // 定位型操作已在执行前读屏。按键等操作需要另取前台，不能借用上一帧。
                    let needs_before = match action {
                        Action::Back | Action::Enter | Action::Home | Action::Recents
                        | Action::LaunchApp { .. } | Action::StopApp { .. }
                        | Action::Type { target: None, .. } | Action::Swipe { .. } => true,
                        Action::Tap(Target::Point { x, y })
                        | Action::LongPress(Target::Point { x, y })
                        | Action::Type { target: Some(Target::Point { x, y }), .. } => *x > 1.0 || *y > 1.0,
                        _ => false,
                    };
                    if trace.is_some() && needs_before {
                        before = dev.layout().ok().and_then(|l| l.bundle);
                    }
                    exec(
                        sess,
                        dev,
                        action,
                        sleep,
                        options.safe_diagnostics,
                        options.diagnose_bundle.as_deref(),
                        &mut wait_frame,
                        &mut step_last_layout,
                    )
                }
                Err(e) => (
                    ActionResult::rejected(action.name(), e.headline.clone(), e.to_json()),
                    None,
                    false,
                ),
            }
        } else {
            exec(
                sess,
                dev,
                action,
                sleep,
                options.safe_diagnostics,
                options.diagnose_bundle.as_deref(),
                &mut wait_frame,
                &mut step_last_layout,
            )
        };
        if attempted_mutation {
            attempted_actions += 1;
        }
        if res.outcome == Outcome::Applied && action.mutates() {
            applied_actions += 1;
        }
        let failed = res.outcome != Outcome::Applied;
        let observed_bundle = step_last_layout.as_ref().and_then(|l| l.bundle.clone());
        if let Some(observe_step) = trace {
            let after = if attempted_mutation {
                dev.layout().ok().and_then(|l| l.bundle)
            } else if !action.mutates() {
                observed_bundle.clone()
            } else {
                None
            };
            observe_step(StepWindows {
                index: i + 1,
                action,
                outcome: res.outcome,
                before: if action.mutates() { observed_bundle.as_deref().or(before.as_deref()) } else { None },
                after: after.as_deref(),
            });
        }
        reports.push(StepReport {
            index: i + 1,
            action: action.describe(),
            outcome: res.outcome,
            headline: res.headline,
            elapsed_ms: t0.elapsed().as_millis() as u64,
            error: res.error,
            replay: if failed { None } else { replay },
            last_layout: step_last_layout,
            observed_bundle,
            attempted_mutation,
        });
        if failed {
            stopped_at = Some(i + 1);
            break;
        }
    }

    let last_unknown = reports.last().is_some_and(|r| r.outcome == Outcome::Unknown);
    let retry_safe = stopped_at.is_none() || (applied_actions == 0 && !last_unknown);
    let resume_hint = stopped_at.and_then(|n| {
        if last_unknown {
            Some(format!(
                "第 {n} 步结果未知：先 `hmos elements` 读屏确认，未生效则从第 {n} 步续跑，已生效则从第 {} 步续跑。",
                n + 1
            ))
        } else if applied_actions > 0 {
            Some(format!("前 {applied_actions} 个变更已生效，不要整批重放：修正第 {n} 步后只从第 {n} 步续跑。"))
        } else {
            None
        }
    });
    // 发送动作后仅重读布局。动画或读屏失败不影响已完成步数。
    let mut observation = None;
    let mut observation_error = None;
    let mut settled = None;
    if options.observe {
        let expected_app = steps
            .iter()
            .zip(&reports)
            .rev()
            .find(|(step, report)| {
                report.outcome == Outcome::Applied
                    && (step.mutates()
                        || matches!(step, Action::WaitFor { expect, .. } if expect.app.is_some()))
            })
            .and_then(|(step, _)| match step {
                Action::LaunchApp { app, .. } => Some(app.as_str()),
                Action::WaitFor { expect, .. } => expect.app.as_deref(),
                _ => None,
            });
        let deadline = Instant::now() + std::time::Duration::from_millis(options.settle_ms);
        let mut previous = None;
        for _ in 0..=(options.settle_ms / 80 + 1) {
            match wait_frame.take().map_or_else(|| dev.layout(), Ok) {
                Ok(layout) => {
                    let stable = previous.as_ref() == Some(&layout)
                        && expected_app.is_none_or(|app| layout.bundle.as_deref() == Some(app));
                    previous = Some(layout);
                    if options.settle_ms == 0 {
                        break;
                    }
                    settled = Some(stable);
                    let remaining =
                        deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
                    if stable || remaining == 0 {
                        break;
                    }
                    sleep(remaining.min(80));
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                Err(e) => {
                    observation_error = Some(e.to_json());
                    if options.settle_ms > 0 {
                        settled = Some(false);
                    }
                    break;
                }
            }
        }
        if let Some(layout) = previous {
            observation = Some(sess.observe_layout(layout, &baseline));
        }
    }
    BatchReport {
        baseline_id,
        ok: stopped_at.is_none(),
        total: steps.len(),
        completed: reports.iter().filter(|r| r.outcome == Outcome::Applied).count(),
        attempted_actions,
        applied_actions,
        stopped_at,
        retry_safe,
        resume_hint,
        elapsed_ms: started.elapsed().as_millis() as u64,
        steps: reports,
        observation,
        settled,
        observation_error,
    }
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

fn verify_diagnose_window(layout: &Layout, target_bundle: &str) -> Result<(), HmError> {
    match layout.bundle.as_deref() {
        None => Err(HmError::new(
            FailureKind::InvalidAction,
            "当前前台窗口未知，已阻止操作。",
            "先确认目标应用处于前台。",
            "window_bundle_unverified",
        )),
        Some(fg) if fg != target_bundle => Err(HmError::new(
            FailureKind::InvalidAction,
            format!("当前前台窗口为 {fg}，非诊断目标 {target_bundle}，已阻止操作。"),
            "切回目标应用后重试。",
            "target_window_mismatch",
        )),
        Some(_) => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn exec(
    sess: &Session,
    dev: &dyn Device,
    action: &Action,
    sleep: &dyn Fn(u64),
    safe_diagnostics: bool,
    diagnose_bundle: Option<&str>,
    wait_frame: &mut Option<Layout>,
    step_last_layout: &mut Option<Layout>,
) -> (ActionResult, Option<Replay>, bool) {
    let name = action.name();
    let reject =
        |e: HmError| (ActionResult::rejected(name, e.headline.clone(), e.to_json()), None, false);
    let mut step = Map::new();
    step.insert("kind".into(), name.into());
    let mut fragile = None;
    let mut typed = None;
    let mut app = None;

    // 先把定位全部解析成坐标：这一段失败时设备上什么都没发生。
    let sent: Result<String, HmError> = match action {
        Action::Tap(t) | Action::LongPress(t) => {
            let r = match resolve(sess, dev, t, safe_diagnostics, diagnose_bundle, step_last_layout) {
                Ok(v) => v,
                Err(e) => return reject(e),
            };
            if let Some(f) = r.fresh.as_ref() {
                *step_last_layout = Some(f.clone());
            }
            fragile = replay_target(t, &r, &mut step, true);
            app = r.app();
            let p = r.point;
            let sent = if matches!(action, Action::Tap(_)) {
                dev.click(p.0, p.1)
            } else {
                dev.long_click(p.0, p.1)
            };
            sent.map(|_| {
                format!(
                    "已{} {} @({},{})",
                    if name == "tap" { "点击" } else { "长按" },
                    label_of(r.el.as_ref(), safe_diagnostics),
                    p.0,
                    p.1
                )
            })
        }
        Action::Type { text, target } => {
            let at = match target {
                Some(t) => match resolve(sess, dev, t, safe_diagnostics, diagnose_bundle, step_last_layout) {
                    Ok(r) => {
                        if let Some(f) = r.fresh.as_ref() {
                            *step_last_layout = Some(f.clone());
                        }
                        fragile = replay_target(t, &r, &mut step, true);
                        app = r.app();
                        Some(r.point)
                    }
                    Err(e) => return reject(e),
                },
                None => {
                    if let Some(tb) = diagnose_bundle {
                        let fresh = match dev.layout() {
                            Ok(l) => l,
                            Err(e) => return reject(e),
                        };
                        *step_last_layout = Some(fresh.clone());
                        if let Err(e) = verify_diagnose_window(&fresh, tb) {
                            return reject(e);
                        }
                    }
                    None
                }
            };
            typed = Some(text.clone());
            dev.input_text(at, text).map(|_| format!("已输入 {} 个字符。", text.chars().count()))
        }
        Action::Swipe { from, to, speed } => {
            let need_ratio = [from.0, from.1, to.0, to.1].iter().all(|v| *v <= 1.0);
            let screen = if need_ratio || diagnose_bundle.is_some() {
                let fresh = match dev.layout() {
                    Ok(l) => l,
                    Err(e) => return reject(e),
                };
                *step_last_layout = Some(fresh.clone());
                if let Some(tb) = diagnose_bundle {
                    if let Err(e) = verify_diagnose_window(&fresh, tb) {
                        return reject(e);
                    }
                }
                if need_ratio {
                    match screen_of(fresh) {
                        Ok(s) => Some(s),
                        Err(e) => return reject(e),
                    }
                } else {
                    None
                }
            } else {
                None
            };
            for (k, v) in [("x1", from.0), ("y1", from.1), ("x2", to.0), ("y2", to.1)] {
                step.insert(k.into(), json!(v));
            }
            step.insert("speed".into(), json!(speed));
            fragile = Some("swipe 使用坐标");
            let a = to_px(*from, screen);
            let b = to_px(*to, screen);
            dev.swipe(a, b, *speed).map(|_| format!("已滑动 ({},{})→({},{})", a.0, a.1, b.0, b.1))
        }
        Action::Scroll { direction, target } => {
            step.insert("direction".into(), format!("{direction:?}").to_lowercase().into());
            let region = match target {
                Some(Target::Point { .. }) => {
                    return reject(HmError::invalid_action(
                        "scroll 的容器只能用 snapshot+element 或 label 指定。",
                        "",
                    ))
                }
                Some(t) => match resolve(sess, dev, t, safe_diagnostics, diagnose_bundle, step_last_layout) {
                    Ok(r) => {
                        if let Some(f) = r.fresh.as_ref() {
                            *step_last_layout = Some(f.clone());
                        }
                        fragile = replay_target(t, &r, &mut step, false);
                        app = r.app();
                        match r.el {
                            Some(el) => el.bounds,
                            None => unreachable!("非坐标定位必有元素"),
                        }
                    }
                    Err(e) => return reject(e),
                },
                None => {
                    let fresh = match dev.layout() {
                        Ok(l) => l,
                        Err(e) => return reject(e),
                    };
                    *step_last_layout = Some(fresh.clone());
                    if let Some(tb) = diagnose_bundle {
                        if let Err(e) = verify_diagnose_window(&fresh, tb) {
                            return reject(e);
                        }
                    }
                    match screen_of(fresh) {
                        Ok((w, h)) => (0, 0, w, h),
                        Err(e) => return reject(e),
                    }
                }
            };
            let (a, b) = scroll_gesture(region, *direction);
            dev.swipe(a, b, 2000).map(|_| format!("已滚动 {direction:?}").to_lowercase())
        }
        Action::Back => {
            if let Some(tb) = diagnose_bundle {
                let fresh = match dev.layout() {
                    Ok(l) => l,
                    Err(e) => return reject(e),
                };
                *step_last_layout = Some(fresh.clone());
                if let Err(e) = verify_diagnose_window(&fresh, tb) {
                    return reject(e);
                }
            }
            dev.key(Key::Back).map(|_| "已按返回键。".into())
        }
        Action::Recents => dev.key(Key::Recents).map(|_| "已发送最近任务按键。".into()),
        Action::StopApp { app: bundle } => {
            step.insert("app".into(), bundle.clone().into());
            dev.stop(bundle).map(|_| format!("已停止 {bundle}。"))
        }
        Action::Enter => {
            if let Some(tb) = diagnose_bundle {
                let fresh = match dev.layout() {
                    Ok(l) => l,
                    Err(e) => return reject(e),
                };
                *step_last_layout = Some(fresh.clone());
                if let Err(e) = verify_diagnose_window(&fresh, tb) {
                    return reject(e);
                }
            }
            dev.key(Key::Enter).map(|_| "已发送回车键。".into())
        }
        Action::Home => dev.key(Key::Home).map(|_| "已回到桌面。".into()),
        Action::LaunchApp { app: bundle, ability } => {
            step.insert("app".into(), bundle.clone().into());
            let resolved = match ability {
                Some(name) => {
                    step.insert("ability".into(), name.clone().into());
                    name.clone()
                }
                None => match dev.main_ability(bundle) {
                    Ok(name) => name,
                    Err(e) => return reject(e),
                },
            };
            app = Some(bundle.clone());
            dev.launch(bundle, &resolved).map(|_| format!("已启动 {bundle}/{resolved}。"))
        }
        Action::WaitFor { expect, timeout_ms, poll_ms } => {
            // 诊断模式下未显式填写 expect.app 时，默认绑定到诊断目标包，避免把其他应用的标题当成通过证据。
            let mut effective = expect.clone();
            if effective.app.is_none() {
                if let Some(tb) = diagnose_bundle {
                    effective.app = Some(tb.to_string());
                }
            }
            let res = wait_for(
                dev,
                &effective,
                *timeout_ms,
                *poll_ms,
                sleep,
                safe_diagnostics,
                wait_frame,
                step_last_layout,
            );
            let mut e = Map::new();
            if let Some(a) = &expect.app {
                e.insert("app".into(), a.clone().into());
            }
            if let Some(l) = &expect.label {
                e.insert("label".into(), l.clone().into());
            }
            if let Some(text) = &expect.text {
                e.insert("text".into(), text.clone().into());
            }
            if let Some(k) = &expect.element_kind {
                e.insert("element_kind".into(), k.clone().into());
            }
            if expect.exact {
                e.insert("exact".into(), true.into());
            }
            if expect.gone {
                e.insert("gone".into(), true.into());
            }
            step.insert("expect".into(), Value::Object(e));
            step.insert("timeout_ms".into(), json!(timeout_ms));
            let replay = Replay { step, typed: None, fragile: None, app: expect.app.clone() };
            return (res, Some(replay), false);
        }
    };

    match sent {
        Ok(headline) => (
            ActionResult::applied(name, headline, None),
            Some(Replay { step, typed, fragile, app }),
            action.mutates(),
        ),
        // 命令已发出但报告失败：能确定没生效的（如 aa start 明确报错）算拒绝，其余一律未知。
        Err(e) if matches!(e.kind, FailureKind::StartFailed | FailureKind::StopFailed) => reject(e),
        Err(e) => (
            ActionResult::unknown(
                name,
                &HmError::outcome_unknown(format!("{}：{}", e.headline, e.detail)),
            ),
            None,
            action.mutates(),
        ),
    }
}

/// 定位解析结果：坐标、命中的元素，以及解析时读到的界面（坐标且像素定位时可能没有）。
struct Resolved {
    point: (i32, i32),
    el: Option<Element>,
    fresh: Option<Layout>,
}

impl Resolved {
    fn app(&self) -> Option<String> {
        self.fresh.as_ref().and_then(|l| l.bundle.clone())
    }
}

/// 把定位写成可回放的字段，返回不可靠原因。
///
/// 快照 ID 离开本次会话就失效，所以按元素 ID 的定位必须改写成 label：只有在录制当下的界面里
/// 按该 label（+组件类型）能唯一找回同一个元素时才用，否则退回屏幕比例坐标并标记。
fn replay_target(
    t: &Target,
    r: &Resolved,
    step: &mut Map<String, Value>,
    allow_coords: bool,
) -> Option<&'static str> {
    match t {
        Target::Kind(kind) => {
            step.insert("element_kind".into(), kind.clone().into());
            None
        }
        Target::Label { label, kind } => {
            step.insert("label".into(), label.clone().into());
            if let Some(k) = kind {
                step.insert("element_kind".into(), k.clone().into());
            }
            None
        }
        Target::Point { x, y } => {
            step.insert("x".into(), json!(x));
            step.insert("y".into(), json!(y));
            Some("录制时使用坐标定位")
        }
        Target::Ref { .. } => {
            let (Some(el), Some(fresh)) = (&r.el, &r.fresh) else {
                return Some("元素无法转写为 label");
            };
            let label = el.label();
            if !label.is_empty() {
                let found = resolve_label(&fresh.elements, label, Some(&el.class));
                if found.is_ok_and(|f| f.bounds == el.bounds) {
                    step.insert("label".into(), label.into());
                    step.insert("element_kind".into(), el.class.clone().into());
                    return None;
                }
            }
            if !allow_coords {
                return Some("滚动容器没有唯一 label，回放改为全屏滚动");
            }
            let (cx, cy) = el.center();
            match fresh.screen {
                Some((w, h)) if w > 0 && h > 0 => {
                    let round = |v: f64| (v * 1000.0).round() / 1000.0;
                    step.insert("x".into(), json!(round(cx as f64 / w as f64)));
                    step.insert("y".into(), json!(round(cy as f64 / h as f64)));
                }
                _ => {
                    step.insert("x".into(), json!(cx));
                    step.insert("y".into(), json!(cy));
                }
            }
            Some("元素没有唯一 label，已转为坐标")
        }
    }
}

/// 解析定位，返回点击坐标、目标元素与当时的界面。
fn resolve(
    sess: &Session,
    dev: &dyn Device,
    t: &Target,
    safe_diagnostics: bool,
    diagnose_bundle: Option<&str>,
    step_last_layout: &mut Option<Layout>,
) -> Result<Resolved, HmError> {
    match t {
        Target::Ref { snapshot, element } => {
            let snap = sess.get(snapshot).ok_or_else(|| HmError::snapshot_unknown(snapshot))?;
            let el = snap.elements.iter().find(|e| &e.id == element).ok_or_else(|| {
                HmError::element_missing(format!("快照 {snapshot} 中没有 {element}"))
            })?;
            let fresh = dev.layout()?;
            *step_last_layout = Some(fresh.clone());
            if let Some(tb) = diagnose_bundle {
                verify_diagnose_window(&fresh, tb)?;
            }
            if snap.bundle != fresh.bundle {
                return Err(HmError::ui_drifted("前台应用已切换"));
            }
            // 未变的树里索引仍有效；树变化时旧树、新树都必须能唯一标识同一个控件。
            let anchor = if snap.elements == fresh.elements {
                Some(el)
            } else {
                find_anchor(&snap.elements, el).and_then(|_| find_anchor(&fresh.elements, el))
            }
            .ok_or_else(|| {
                if safe_diagnostics || is_editable_class(&el.class) {
                    HmError::ui_drifted(format!("{element}@{snapshot} [{}] 已不在当前界面", el.class))
                } else {
                    HmError::ui_drifted(format!(
                        "{element}@{snapshot} [{}] \"{}\" 已不在当前界面",
                        el.class,
                        crate::redact::redact_text(&el.text, &[])
                    ))
                }
            })?
            .clone();
            Ok(Resolved { point: anchor.center(), el: Some(anchor), fresh: Some(fresh) })
        }
        Target::Kind(kind) => {
            let fresh = dev.layout()?;
            *step_last_layout = Some(fresh.clone());
            if let Some(tb) = diagnose_bundle {
                verify_diagnose_window(&fresh, tb)?;
            }
            let mut candidates = fresh
                .elements
                .iter()
                .filter(|e| e.class == *kind && (diagnose_bundle.is_none() || e.window_bundle.is_none()));
            let first = candidates
                .next()
                .ok_or_else(|| HmError::element_missing(format!("当前界面没有 {kind} 控件")))?;
            if candidates.next().is_some() {
                return Err(HmError::ambiguous_element(format!(
                    "当前有多个 {kind} 控件，请用 label 或快照中的元素 ID 定位。"
                )));
            }
            Ok(Resolved { point: first.center(), el: Some(first.clone()), fresh: Some(fresh) })
        }
        Target::Label { label, kind } => {
            let fresh = dev.layout()?;
            *step_last_layout = Some(fresh.clone());
            if let Some(tb) = diagnose_bundle {
                verify_diagnose_window(&fresh, tb)?;
            }
            let filtered: Vec<Element> = if diagnose_bundle.is_some() {
                fresh
                    .elements
                    .iter()
                    .filter(|e| e.window_bundle.is_none())
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            let pool: &[Element] = if diagnose_bundle.is_some() {
                &filtered
            } else {
                &fresh.elements
            };
            match resolve_label(pool, label, kind.as_deref()) {
                Ok(el) => {
                    let el = el.clone();
                    Ok(Resolved { point: el.center(), el: Some(el), fresh: Some(fresh) })
                }
                Err(mut e) => {
                    if e.kind == FailureKind::ElementMissing {
                        if safe_diagnostics {
                            e.detail = format!(
                                "{}；当前可见控件 {} 个",
                                e.detail,
                                fresh.elements.len()
                            );
                        } else {
                            e.detail = format!(
                                "{}；当前可见：{}",
                                e.detail,
                                visible_labels(&fresh.elements, 15)
                            );
                        }
                    }
                    Err(e)
                }
            }
        }
        Target::Point { x, y } => {
            if (*x <= 1.0 && *y <= 1.0) || diagnose_bundle.is_some() {
                let fresh = dev.layout()?;
                *step_last_layout = Some(fresh.clone());
                if let Some(tb) = diagnose_bundle {
                    verify_diagnose_window(&fresh, tb)?;
                }
                let screen = if *x <= 1.0 && *y <= 1.0 {
                    Some(screen_of(fresh.clone())?)
                } else {
                    None
                };
                Ok(Resolved { point: to_px((*x, *y), screen), el: None, fresh: Some(fresh) })
            } else {
                Ok(Resolved { point: to_px((*x, *y), None), el: None, fresh: None })
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_for(
    dev: &dyn Device,
    expect: &Expect,
    timeout_ms: u64,
    poll_ms: u64,
    sleep: &dyn Fn(u64),
    safe_diagnostics: bool,
    wait_frame: &mut Option<Layout>,
    step_last_layout: &mut Option<Layout>,
) -> ActionResult {
    let start = Instant::now();
    // 次数上限保证注入空 sleep 的单测也会结束。
    let max_attempts = timeout_ms / poll_ms + 1;
    let mut last: Option<Layout> = None;
    for attempt in 0..max_attempts {
        if let Ok(l) = dev.layout() {
            if satisfied(&l, expect) {
                *step_last_layout = Some(l.clone());
                *wait_frame = Some(l);
                return ActionResult::applied(
                    "wait_for",
                    format!("条件已满足（{}ms）。", start.elapsed().as_millis()),
                    None,
                );
            }
            last = Some(l);
        }
        if start.elapsed().as_millis() as u64 >= timeout_ms || attempt + 1 == max_attempts {
            break;
        }
        sleep(poll_ms.min(timeout_ms.saturating_sub(start.elapsed().as_millis() as u64)));
    }
    let detail = match &last {
        Some(l) if safe_diagnostics => format!(
            "当前 app={}，可见控件 {} 个",
            l.bundle.as_deref().unwrap_or("?"),
            l.elements.len()
        ),
        Some(l) => format!(
            "当前 app={}；可见：{}",
            l.bundle.as_deref().unwrap_or("?"),
            visible_labels(&l.elements, 15)
        ),
        None => "超时期间一次也没读到屏幕".into(),
    };
    *step_last_layout = last;
    let e = HmError::wait_timeout(detail);
    ActionResult::rejected("wait_for", e.headline.clone(), e.to_json())
}

fn satisfied(l: &Layout, expect: &Expect) -> bool {
    if let Some(app) = &expect.app {
        if l.bundle.as_deref() != Some(app.as_str()) {
            return false;
        }
    }
    // 输入法候选词与应用文字可出现在同一棵树。等待目标应用时只接受该窗口的证据。
    let matches_kind = |e: &Element| {
        expect
            .element_kind
            .as_deref()
            .is_none_or(|kind| kind == e.class)
            && (expect.app.is_none() || e.window_bundle.is_none())
    };
    let present = if let Some(text) = &expect.text {
        l.elements.iter().any(|e| matches_kind(e) && e.text == *text)
    } else if let Some(label) = &expect.label {
        // 命中多个也算「出现」：wait_for 只关心存在性。
        if expect.exact {
            l.elements.iter().any(|e| {
                matches_kind(e)
                    && [&e.text, &e.hint, &e.description, &e.identifier]
                        .iter()
                        .any(|v| v.trim() == label)
            })
        } else {
            l.elements.iter().any(|e| {
                matches_kind(e)
                    && (e.identifier == *label
                        || [&e.text, &e.hint, &e.description]
                            .iter()
                            .any(|v| v.contains(label)))
            })
        }
    } else if expect.element_kind.is_some() {
        l.elements.iter().any(matches_kind)
    } else {
        return true;
    };
    present != expect.gone
}

fn screen_of(l: Layout) -> Result<(i32, i32), HmError> {
    l.screen.ok_or_else(|| HmError::uitest_unavailable("布局里没有根节点尺寸，无法换算比例坐标；请改用像素坐标"))
}

fn to_px(p: (f64, f64), screen: Option<(i32, i32)>) -> (i32, i32) {
    match screen {
        Some((w, h)) => (
            ((p.0 * w as f64).round() as i32).min(w - 1),
            ((p.1 * h as f64).round() as i32).min(h - 1),
        ),
        None => (p.0.round() as i32, p.1.round() as i32),
    }
}

/// direction 指内容方向：down = 想看下面的内容，手指从下往上划。
fn scroll_gesture(b: (i32, i32, i32, i32), d: Direction) -> ((i32, i32), (i32, i32)) {
    let (x1, y1, x2, y2) = b;
    let (cx, cy) = ((x1 + x2) / 2, (y1 + y2) / 2);
    let at = |lo: i32, hi: i32, f: f64| lo + ((hi - lo) as f64 * f) as i32;
    match d {
        Direction::Down => ((cx, at(y1, y2, 0.75)), (cx, at(y1, y2, 0.25))),
        Direction::Up => ((cx, at(y1, y2, 0.25)), (cx, at(y1, y2, 0.75))),
        Direction::Right => ((at(x1, x2, 0.75), cy), (at(x1, x2, 0.25), cy)),
        Direction::Left => ((at(x1, x2, 0.25), cy), (at(x1, x2, 0.75), cy)),
    }
}

fn label_of(el: Option<&Element>, safe_diagnostics: bool) -> String {
    match el {
        Some(e) if safe_diagnostics || is_editable_class(&e.class) => format!("[{}]", e.class),
        Some(e) if !e.label().is_empty() => {
            format!("[{}] \"{}\"", e.class, crate::redact::redact_text(e.label(), &[]))
        }
        Some(e) => format!("[{}]", e.class),
        None => "坐标".into(),
    }
}

impl BatchReport {
    /// 精简批次仍须告诉模型哪一步失败、设备是否可能已经改变以及从哪里恢复。
    pub fn brief(&self, session: &Session) -> Value {
        let mut data = json!({"ok":self.ok,"completed":self.completed,"total":self.total,
            "applied_actions":self.applied_actions,"retry_safe":self.retry_safe});
        if let Some(n) = self.stopped_at {
            data["stopped_at"] = json!(n);
            data["failed_step"] = json!(self.steps[n - 1]);
            if let Some(hint) = &self.resume_hint {
                data["resume_hint"] = json!(hint);
            }
        }
        if let Some(settled) = self.settled {
            data["settled"] = json!(settled);
        }
        if let Some(error) = &self.observation_error {
            data["observation_error"] = error.clone();
        }
        if let Some(obs) = &self.observation {
            data["observation"] = session
                .observation_since(&obs.snapshot, self.baseline_id.as_deref())
                .map(|s| s.brief())
                .unwrap_or_else(
                    || json!({"snapshot":obs.snapshot,"element_count":obs.element_count}),
                );
        }
        data
    }
    fn summary_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.stopped_at {
            None => out.push(format!(
                "ok {}/{} · applied={} · {}ms",
                self.completed, self.total, self.applied_actions, self.elapsed_ms
            )),
            Some(n) => {
                let step = &self.steps[n - 1];
                let code = step
                    .error
                    .as_ref()
                    .and_then(|e| e.get("error"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("failed");
                out.push(format!(
                    "failed at step {n}/{} ({}): {code} — {}",
                    self.total, step.action, step.headline
                ));
                if let Some(e) = &step.error {
                    for k in ["detail", "next_step"] {
                        if let Some(v) = e.get(k).and_then(|v| v.as_str()).filter(|v| !v.is_empty())
                        {
                            out.push(format!("  {k}: {v}"));
                        }
                    }
                }
                out.push(format!(
                    "completed={} applied={} retry_safe={}",
                    self.completed, self.applied_actions, self.retry_safe
                ));
                if let Some(h) = &self.resume_hint {
                    out.push(format!("resume: {h}"));
                }
            }
        }
        if let Some(stable) = self.settled {
            out.push(format!("settled={stable}"));
        }
        if let Some(error) = &self.observation_error {
            out.push(format!("读屏失败：{}", error["headline"].as_str().unwrap_or("无法读取布局")));
        }
        out
    }

    pub fn brief_text(&self, session: &Session) -> String {
        let mut out = self.summary_lines();
        if let Some(o) = &self.observation {
            let text = session
                .observation_since(&o.snapshot, self.baseline_id.as_deref())
                .map(|s| s.brief_text())
                .unwrap_or_else(|| format!("snapshot={}", o.snapshot));
            out.push(text);
        }
        out.join("\n")
    }

    /// MCP / CLI 的紧凑文本：首行结论，失败时给出原因、下一步与续跑提示。
    pub fn compact(&self) -> String {
        let mut out = self.summary_lines();
        if let Some(o) = &self.observation {
            out.push(format!(
                "app={} snapshot={} elements={} (+{} -{})",
                o.bundle.as_deref().unwrap_or("?"),
                o.snapshot,
                o.element_count,
                o.added.len(),
                o.removed.len()
            ));
            const SHOW: usize = 12;
            for (sign, list) in [("+", &o.added), ("-", &o.removed)] {
                for k in list.iter().take(SHOW) {
                    out.push(format!("  {sign} {k}"));
                }
                if list.len() > SHOW {
                    out.push(format!("  {sign} …另 {} 个", list.len() - SHOW));
                }
            }
        }
        out.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::parse_steps;
    use crate::device::fake::{el, layout, FakeDevice};
    use serde_json::json;

    fn session() -> Session {
        let mut s = Session::new("t", None);
        s.lease_guard = false;
        s
    }
    fn no_sleep(_: u64) {}

    fn home() -> Layout {
        layout("com.home", vec![el("e1", "Button", "设置", (0, 0, 100, 100)), el("e2", "Button", "相机", (0, 200, 100, 300))])
    }
    fn settings() -> Layout {
        layout("com.settings", vec![el("e1", "Text", "蓝牙", (0, 0, 100, 100))])
    }

    #[test]
    fn identical_buttons_after_app_switch_or_ambiguous_drift_are_rejected() {
        let button = el("e1", "Button", "搜索", (0, 0, 100, 80));
        let duplicate = el("e2", "Button", "搜索", (0, 100, 100, 180));
        let initial = layout("video", vec![button.clone()]);
        for changed in
            [layout("other", vec![button.clone()]), layout("video", vec![button, duplicate])]
        {
            let mut s = session();
            let snap = s.register(initial.clone());
            let dev = FakeDevice::new(vec![changed]);
            let steps = parse_steps(&json!({"type":"tap","snapshot":snap,"element":"e1"})).unwrap();
            let report = run_batch(&mut s, &dev, &steps, &no_sleep);
            assert_eq!(report.steps[0].outcome, Outcome::Rejected);
            assert!(dev.sent.borrow().is_empty());
        }
    }

    #[test]
    fn observation_failure_preserves_confirmed_action() {
        let dev = FakeDevice::new(vec![]);
        let report = run_batch(&mut session(), &dev, &[Action::Home], &no_sleep);
        assert_eq!((report.completed, report.applied_actions), (1, 1));
        assert!(report.ok && report.observation_error.is_some());
        assert_eq!(dev.sent.borrow().len(), 1);
    }

    #[test]
    fn stable_old_foreground_does_not_confirm_launch() {
        let dev = FakeDevice::new(vec![home()]);
        let steps = parse_steps(&json!({"type":"launch_app","app":"com.video"})).unwrap();
        let opts = BatchOptions {
            settle_ms: 160,
            ..Default::default()
        };
        let report = run_configured(&mut session(), &dev, &steps, &no_sleep, opts);
        assert_eq!(report.settled, Some(false));
        assert_eq!(report.applied_actions, 1);
        assert_eq!(dev.sent.borrow().len(), 1);
    }

    #[test]
    fn exact_wait_distinguishes_a_title_from_a_trailer() {
        let screen = layout("video", vec![el("e1", "Text", "诛仙预告", (0, 0, 100, 80))]);
        let mut condition = Expect { label: Some("诛仙".into()), ..Default::default() };
        assert!(satisfied(&screen, &condition));
        condition.exact = true;
        assert!(!satisfied(&screen, &condition));
    }

    #[test]
    fn final_wait_returns_the_matching_frame_but_a_later_input_requires_a_new_read() {
        let ready = layout("video", vec![el("e1", "Text", "已就绪", (0, 0, 80, 30))]);
        let next = layout("video", vec![el("e1", "Text", "下一页", (0, 0, 80, 30))]);
        let wait = parse_steps(&json!({"type":"wait_for","expect":{"label":"已就绪"}})).unwrap();
        for (after_input, expected) in [(false, "已就绪"), (true, "下一页")] {
            let dev = FakeDevice::new(vec![ready.clone(), next.clone()]);
            let mut steps = wait.clone();
            if after_input {
                steps.push(Action::Enter);
            }
            let report = run_batch(&mut session(), &dev, &steps, &no_sleep);
            assert_eq!(report.observation.unwrap().elements[0].text, expected);
            assert_eq!(dev.sent.borrow().len(), usize::from(after_input));
        }
    }

    #[test]
    fn waiting_for_app_text_excludes_an_ime_candidate_of_the_same_name() {
        let tree = r#"<root bundleName="video" bounds="[0,0][100,200]">
            <node type="TextInput" bounds="[0,0][100,40]" hint="片名"/>
            <root bundleName="ime"><node type="Text" text="诛仙" bounds="[0,140][100,170]"/></root>
        </root>"#;
        let screen = crate::uitest::parse_layout_full(tree);
        let mut expect = Expect {
            label: Some("诛仙".into()),
            ..Default::default()
        };
        assert!(satisfied(&screen, &expect));
        expect.app = Some("video".into());
        assert!(!satisfied(&screen, &expect));
        expect.gone = true;
        assert!(satisfied(&screen, &expect));
    }

    #[test]
    fn input_readback_ignores_a_matching_placeholder_and_requires_unique_typing_target() {
        let mut empty = el("e1", "TextInput", "", (0, 0, 10, 10));
        empty.hint = "诛仙".into();
        let readback = Expect {
            element_kind: Some("TextInput".into()),
            text: Some("诛仙".into()),
            ..Default::default()
        };
        let screen = layout("video", vec![empty.clone()]);
        assert!(!satisfied(&screen, &readback));
        let mut filled = empty.clone();
        filled.id = "e2".into();
        filled.text = "诛仙".into();
        let screen = layout("video", vec![empty, filled]);
        assert!(satisfied(&screen, &readback));
        let dev = FakeDevice::new(vec![screen]);
        let steps =
            parse_steps(&json!({"type":"type","element_kind":"TextInput","text":"诛仙"})).unwrap();
        let report = run_batch(&mut session(), &dev, &steps, &no_sleep);
        assert_eq!(report.steps[0].error.as_ref().unwrap()["error"], "ambiguous_element");
        assert!(dev.sent.borrow().is_empty());
    }

    #[test]
    fn label_tap_then_wait_for_app() {
        let dev = FakeDevice::new(vec![home(), settings()]);
        let mut s = session();
        let steps = parse_steps(&json!([
            {"type":"tap","label":"设置"},
            {"type":"wait_for","expect":{"app":"com.settings"},"timeout_ms":1000}
        ]))
        .unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert!(r.ok, "{}", r.compact());
        assert_eq!(r.applied_actions, 1);
        assert_eq!(dev.sent.borrow().as_slice(), ["click 50 50"]);
        assert_eq!(r.observation.unwrap().bundle.as_deref(), Some("com.settings"));
    }

    #[test]
    fn drifted_ref_sends_nothing_and_is_retry_safe() {
        let dev = FakeDevice::new(vec![settings()]);
        let mut s = session();
        let snap = s.register(home());
        let steps = parse_steps(&json!({"type":"tap","snapshot":snap,"element":"e2"})).unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert!(!r.ok);
        assert!(dev.sent.borrow().is_empty(), "漂移时不得注入");
        assert!(r.retry_safe);
        assert!(r.compact().contains("ui_drifted"));
    }

    #[test]
    fn failure_after_mutation_is_not_retry_safe_and_hints_resume() {
        let dev = FakeDevice::new(vec![home()]);
        let mut s = session();
        let steps = parse_steps(&json!([{"type":"back"},{"type":"tap","label":"不存在"},{"type":"home"}])).unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert_eq!(r.stopped_at, Some(2));
        assert_eq!(r.applied_actions, 1);
        assert!(!r.retry_safe);
        assert!(r.resume_hint.as_deref().unwrap().contains("第 2 步"));
        assert_eq!(dev.sent.borrow().len(), 1, "失败后不再执行后续步骤");
        assert!(r.compact().contains("\"设置\""), "找不到时列出可见 label");
    }

    #[test]
    fn send_error_is_unknown_and_stops() {
        let mut dev = FakeDevice::new(vec![home()]);
        dev.fail_input_at = Some(0);
        let mut s = session();
        let steps = parse_steps(&json!([{"type":"tap","x":10,"y":10},{"type":"back"}])).unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert_eq!(r.steps[0].outcome, Outcome::Unknown);
        assert!(!r.retry_safe);
        assert!(r.resume_hint.unwrap().contains("第 2 步"));
        assert_eq!(dev.sent.borrow().len(), 1);
    }

    #[test]
    fn wait_for_times_out_with_visible_labels() {
        let dev = FakeDevice::new(vec![home()]);
        let mut s = session();
        let steps = parse_steps(&json!({"type":"wait_for","expect":{"label":"蓝牙"},"timeout_ms":600,"poll_ms":100})).unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert!(!r.ok);
        assert!(r.retry_safe, "只读等待失败不影响重试");
        assert!(r.compact().contains("wait_timeout"));
    }

    #[test]
    fn ref_taps_replay_as_unique_label_else_ratio_coords() {
        // 两个同为 "登录" 的 Text 无法用 label 区分；Button "设置" 可以。
        let screen = layout(
            "com.home",
            vec![
                el("e1", "Button", "设置", (0, 0, 100, 100)),
                el("e2", "Text", "登录", (0, 200, 100, 300)),
                el("e3", "Text", "登录", (0, 400, 100, 500)),
            ],
        );
        let dev = FakeDevice::new(vec![screen.clone()]);
        let mut s = session();
        let snap = s.register(screen);
        let steps = parse_steps(&json!([
            {"type":"tap","snapshot":snap,"element":"e1"},
            {"type":"tap","snapshot":snap,"element":"e2"},
            {"type":"type","text":"secret","label":"设置"},
            {"type":"wait_for","expect":{"label":"设置"},"timeout_ms":100}
        ]))
        .unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert!(r.ok, "{}", r.compact());
        let rp: Vec<&Replay> = r.steps.iter().map(|s| s.replay.as_ref().unwrap()).collect();
        assert_eq!(Value::Object(rp[0].step.clone()), json!({"kind":"tap","label":"设置","element_kind":"Button"}));
        assert!(rp[0].fragile.is_none());
        assert_eq!(Value::Object(rp[1].step.clone()), json!({"kind":"tap","x":0.05,"y":0.125}));
        assert!(rp[1].fragile.is_some());
        assert_eq!(rp[2].typed.as_deref(), Some("secret"));
        assert!(!rp[2].step.contains_key("text"), "文本不进步骤 JSON");
        assert_eq!(rp[0].app.as_deref(), Some("com.home"));
        assert_eq!(rp[3].step["kind"], "wait_for");
    }

    #[test]
    fn failed_steps_have_no_replay() {
        let dev = FakeDevice::new(vec![home()]);
        let mut s = session();
        let steps = parse_steps(&json!([{"type":"back"},{"type":"tap","label":"不存在"}])).unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert!(r.steps[0].replay.is_some());
        assert!(r.steps[1].replay.is_none());
    }

    #[test]
    fn normalized_point_and_scroll_use_screen_size() {
        let dev = FakeDevice::new(vec![home()]);
        let mut s = session();
        let steps = parse_steps(&json!([{"type":"tap","x":0.5,"y":0.25},{"type":"scroll","direction":"down"}])).unwrap();
        let r = run_batch(&mut s, &dev, &steps, &no_sleep);
        assert!(r.ok, "{}", r.compact());
        let sent = dev.sent.borrow();
        assert_eq!(sent[0], "click 500 500");
        assert_eq!(sent[1], "swipe (500, 1500) (500, 500) 2000");
    }
}

//! 原生（Batch B）与 H5（Batch C）真机诊断模型、实例核验、时钟窗口与原子落盘。

use crate::action::{is_editable_class, Action, Expect};
use crate::apps;
use crate::device::Device;
use crate::driver::shell_quote;
use crate::error::{FailureKind, HmError};
use crate::flow::{Flow, RunOptions, Step, StepKind};
use crate::hdc::Hdc;
use crate::hilog::{self, LogQuery, SourceState};
use crate::lease::LeaseManager;
use crate::outcome::Outcome;
use crate::redact::redact_text;
use crate::uitest::Layout;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

pub const MAX_DIAGNOSTICS_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchValueKind {
    Integer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchSpec {
    pub step: usize,
    pub element_kind: String,
    pub label_prefix: String,
    pub value: WatchValueKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebDiagnoseSpec {
    pub origin: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_build: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_routes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnoseCase {
    pub version: u32,
    pub bundle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch: Vec<WatchSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<WebDiagnoseSpec>,
}

impl DiagnoseCase {
    pub fn from_file(path: &Path) -> Result<Self, HmError> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            HmError::invalid_action(
                format!("无法读取诊断配置文件 {}：{e}", path.display()),
                "",
            )
        })?;
        Self::from_str(&raw)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(raw: &str) -> Result<Self, HmError> {
        serde_json::from_str(raw)
            .map_err(|e| HmError::invalid_action(format!("诊断配置格式错误：{e}"), ""))
    }

    pub fn from_value(val: &Value) -> Result<Self, HmError> {
        if !val.is_object() {
            return Err(HmError::invalid_action("diagnose 必须是 JSON 对象。", ""));
        }
        serde_json::from_value(val.clone())
            .map_err(|e| HmError::invalid_action(format!("诊断配置格式错误：{e}"), ""))
    }

    pub fn validate_standalone(&self) -> Result<(), HmError> {
        if self.version != 1 {
            return Err(HmError::invalid_action(
                format!("不支持的 diagnose.version {}，当前仅支持 1。", self.version),
                "",
            ));
        }
        let b = self.bundle.trim();
        if b.is_empty()
            || !b.contains('.')
            || !b.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        {
            return Err(HmError::invalid_action("diagnose.bundle 不是合法的包名。", ""));
        }
        let mut seen_steps = BTreeSet::new();
        for w in &self.watch {
            if w.step == 0 {
                return Err(HmError::invalid_action("watch.step 必须从 1 开始。", ""));
            }
            if !seen_steps.insert(w.step) {
                return Err(HmError::invalid_action(
                    format!("watch 中存在重复的 step {}。", w.step),
                    "",
                ));
            }
            if w.element_kind.trim().is_empty() || is_editable_class(&w.element_kind) {
                return Err(HmError::invalid_action(
                    "watch.element_kind 必须是非空且非输入类控件。",
                    "",
                ));
            }
            if w.label_prefix.is_empty() {
                return Err(HmError::invalid_action("watch.label_prefix 不能为空。", ""));
            }
        }
        if let Some(web) = &self.web {
            validate_web_spec(web)?;
        }
        Ok(())
    }

    pub fn validate_for_flow(
        &self,
        flow: &Flow,
        steps: &[Step],
        opts: &RunOptions,
        record_trail: bool,
        owner: &str,
    ) -> Result<(), HmError> {
        self.validate_standalone()?;
        if let Some(app) = &flow.app {
            if app != &self.bundle {
                return Err(HmError::invalid_action(
                    format!("diagnose.bundle ({}) 与 flow.app ({app}) 冲突。", self.bundle),
                    "",
                ));
            }
        }
        if opts.screenshot_each {
            return Err(HmError::invalid_action(
                "诊断模式禁止启用 --screenshot-each 全屏截图。",
                "移除 --screenshot-each 后重试。",
            ));
        }
        if record_trail || crate::draft::DraftLog::active(owner).is_some() {
            return Err(HmError::invalid_action(
                "诊断模式禁止同时启用草稿录制，防止界面或输入原文落盘。",
                "先停止 flow draft 或移除 --record-trail。",
            ));
        }
        let total = steps.len();
        let to = opts.to.unwrap_or(total);
        if opts.from == 0 || opts.from > total || to < opts.from || to > total {
            return Err(HmError::invalid_action(
                format!("--from/--to 超出范围：共 {total} 步"),
                "",
            ));
        }
        for w in &self.watch {
            if w.step > total || w.step < opts.from || w.step > to {
                return Err(HmError::invalid_action(
                    format!("watch.step={} 超出本次执行的步骤范围 {}..={to}。", w.step, opts.from),
                    "",
                ));
            }
            if let StepKind::Device(Action::WaitFor { expect, .. }) = &steps[w.step - 1].kind {
                if let Some(k) = &expect.element_kind {
                    if k != &w.element_kind {
                        return Err(HmError::invalid_action(
                            format!(
                                "第 {} 步 watch.element_kind ({}) 与 wait_for ({k}) 冲突。",
                                w.step, w.element_kind
                            ),
                            "",
                        ));
                    }
                }
            }
        }
        for (idx, step) in steps.iter().enumerate() {
            let n = idx + 1;
            if n < opts.from || n > to {
                continue;
            }
            if matches!(step.kind, StepKind::Screenshot { .. }) {
                return Err(HmError::invalid_action(
                    format!("诊断模式拒绝第 {n} 步全屏 screenshot，防止未脱敏画面落盘。"),
                    "",
                ));
            }
            if let StepKind::Device(Action::LaunchApp { app, .. } | Action::StopApp { app }) = &step.kind {
                if app != &self.bundle {
                    return Err(HmError::invalid_action(
                        format!("第 {n} 步的应用与 diagnose.bundle 冲突。"),
                        "单应用诊断只能启动或停止目标应用，跨应用流程请分段验证。",
                    ));
                }
            }
            if let StepKind::Device(Action::WaitFor { expect, .. }) = &step.kind {
                if let Some(app) = &expect.app {
                    if app != &self.bundle {
                        return Err(HmError::invalid_action(
                            format!(
                                "第 {n} 步 wait_for.expect.app ({app}) 与 diagnose.bundle ({}) 冲突。",
                                self.bundle
                            ),
                            "",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

pub fn validate_web_spec(web: &WebDiagnoseSpec) -> Result<(), HmError> {
    let origin = web.origin.trim();
    let rest = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .ok_or_else(|| HmError::invalid_action("web.origin 必须以 https:// 或 http:// 开头。", ""))?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
        return Err(HmError::invalid_action(
            "web.origin 只能包含协议、主机与可选端口，不得含路径或查询串。",
            "",
        ));
    }
    let path = web.path.trim();
    if !path.starts_with('/') || path.contains(['?', '#']) {
        return Err(HmError::invalid_action(
            "web.path 必须以 / 开头且不含查询串或 hash。",
            "",
        ));
    }
    if let Some(tid) = &web.test_id {
        if tid.is_empty()
            || tid.len() > 64
            || !tid
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(HmError::invalid_action(
                "web.test_id 仅允许 1..=64 位字母、数字、_、-、.。",
                "",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceItem {
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    pub host_mono_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_ts_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_clock: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub candidate: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub post_hoc: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub source: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsEnv {
    pub device_alias: String,
    pub bundle: String,
    pub system_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_version_reason: Option<String>,
    pub app_version_name: Option<String>,
    pub app_version_code: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_version_reason: Option<String>,
    pub build_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_source_reason: Option<String>,
    pub screen: Option<(i32, i32)>,
    pub window_bundle: Option<String>,
    pub orientation: Option<String>,
    pub font_scale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_scale_reason: Option<String>,
    pub keyboard_visible: Option<bool>,
    pub initial_value: Option<i64>,
    pub flow_digest: String,
    pub step_range: (usize, usize),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClockWindow {
    pub capture_mode: String,
    pub start_device_ms: Option<u64>,
    pub start_rtt_ms: Option<u64>,
    pub end_device_ms: Option<u64>,
    pub end_rtt_ms: Option<u64>,
    pub query_since_ms: Option<u64>,
    pub query_until_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub version: u32,
    pub run_id: String,
    pub flow: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixture: Option<String>,
    pub verdict: Verdict,
    pub layer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precondition_met: Option<bool>,
    pub expected: Option<Value>,
    pub actual: Option<Value>,
    pub attempted_actions: usize,
    pub applied_actions: usize,
    pub retry_safe: bool,
    pub env: DiagnosticsEnv,
    pub capture: ClockWindow,
    pub evidence: Vec<EvidenceItem>,
    pub gaps: Vec<Gap>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persist_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInstance {
    pub boot_id: String,
    pub pid: u32,
    pub start_ticks: u64,
}

impl ProcessInstance {
    pub fn instance_id(&self, device_alias: &str) -> String {
        let short_boot: String = self.boot_id.chars().take(8).collect();
        format!("{device_alias}:{short_boot}:{}:{}", self.pid, self.start_ticks)
    }
}

pub fn device_alias(serial: &str) -> String {
    let salt = LeaseManager::home_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let hash = fnv1a_64(&format!("{salt}::{serial}"));
    format!("dev-{hash:08x}")
}

pub fn flow_digest(flow: &Flow) -> String {
    let canonical = serde_json::to_string(&flow.steps).unwrap_or_default();
    format!("f-{:016x}", fnv1a_64(&canonical))
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn probe_device_clock(hdc: Option<&Hdc>, target: Option<&str>) -> Option<(u64, u64)> {
    let hdc = hdc?;
    let t0 = Instant::now();
    let out = hdc.shell(target, "date +%s%3N").ok()?;
    let rtt = t0.elapsed().as_millis() as u64;
    let first = out.lines().next()?.trim();
    let ms = hilog::parse_epoch_token(first)?;
    Some((ms, rtt))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessProbe {
    Verified(Vec<ProcessInstance>),
    CandidateWithoutBootId(Vec<ProcessInstance>),
    Unverified(&'static str),
}

pub fn probe_process_instances_detailed(
    hdc: Option<&Hdc>,
    target: Option<&str>,
    bundle: &str,
) -> ProcessProbe {
    let Some(hdc) = hdc else {
        return ProcessProbe::Unverified("instance_unverified");
    };
    let boot_id = hdc
        .shell(target, "cat /proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|b| b.len() >= 8 && b.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));

    let Ok(pids_raw) = hdc.shell(target, &format!("pidof {}", shell_quote(bundle))) else {
        return ProcessProbe::Unverified("instance_unverified");
    };
    let mut found = Vec::new();
    for tok in pids_raw.split_whitespace() {
        let Some(pid) = tok.parse::<u32>().ok().filter(|&p| p > 0) else {
            return ProcessProbe::Unverified("instance_unverified");
        };
        let Ok(cmdline) = hdc.shell(target, &format!("cat /proc/{pid}/cmdline")) else {
            return ProcessProbe::Unverified("instance_unverified");
        };
        let proc_name = cmdline.split('\0').next().unwrap_or("").trim();
        if proc_name != bundle
            && !proc_name
                .strip_prefix(bundle)
                .is_some_and(|s| s.starts_with(':'))
        {
            continue;
        }
        let Ok(stat) = hdc.shell(target, &format!("cat /proc/{pid}/stat")) else {
            return ProcessProbe::Unverified("instance_unverified");
        };
        let Some(start_ticks) = parse_proc_stat_starttime(&stat) else {
            return ProcessProbe::Unverified("instance_unverified");
        };
        found.push(ProcessInstance {
            boot_id: boot_id.clone().unwrap_or_default(),
            pid,
            start_ticks,
        });
    }
    if found.is_empty() {
        return ProcessProbe::Unverified("instance_unverified");
    }
    found.sort_by_key(|p| p.pid);
    if boot_id.is_some() {
        ProcessProbe::Verified(found)
    } else {
        ProcessProbe::CandidateWithoutBootId(found)
    }
}

pub fn probe_process_instances(
    hdc: Option<&Hdc>,
    target: Option<&str>,
    bundle: &str,
) -> Result<Vec<ProcessInstance>, &'static str> {
    match probe_process_instances_detailed(hdc, target, bundle) {
        ProcessProbe::Verified(v) => Ok(v),
        ProcessProbe::CandidateWithoutBootId(_) => Err("boot_id_unreadable_candidate_only"),
        ProcessProbe::Unverified(r) => Err(r),
    }
}

fn parse_proc_stat_starttime(stat: &str) -> Option<u64> {
    let rparen = stat.rfind(')')?;
    let after = stat.get(rparen + 1..)?.trim_start();
    // comm 之后第 1 项是 state（字段 3），字段 22 starttime 对应索引 19。
    let fields: Vec<&str> = after.split_whitespace().collect();
    fields.get(19)?.parse::<u64>().ok().filter(|&t| t > 0)
}

pub(crate) fn parse_system_version_value(raw: &str) -> Option<String> {
    let val = raw.lines().next()?.trim();
    if val.is_empty() || val.len() > 128 {
        return None;
    }
    let lower = val.to_ascii_lowercase();
    if lower.starts_with("[fail]")
        || lower.starts_with("[error]")
        || lower.contains("get parameter fail")
        || lower.contains("invalid")
        || val.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(redact_text(val, &[]))
}

pub(crate) fn parse_font_scale_value(raw: &str) -> Option<String> {
    let val = raw.lines().next()?.trim();
    let num = val.parse::<f64>().ok()?;
    if !num.is_finite() || !(0.2..=5.0).contains(&num) {
        return None;
    }
    Some(val.to_string())
}

fn probe_system_version(hdc: Option<&Hdc>, target: Option<&str>) -> Option<String> {
    let raw = hdc?.shell(target, "param get const.product.software.version").ok()?;
    parse_system_version_value(&raw)
}

fn probe_font_scale(hdc: Option<&Hdc>, target: Option<&str>) -> Option<String> {
    let raw = hdc?.shell(target, "param get persist.sys.font_scale_for_user0").ok()?;
    parse_font_scale_value(&raw)
}

pub fn orientation_of(screen: Option<(i32, i32)>) -> Option<String> {
    let (w, h) = screen?;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(if w < h {
        "portrait".into()
    } else if w > h {
        "landscape".into()
    } else {
        "square".into()
    })
}

pub fn detect_keyboard_visible(layout: &Layout, target_bundle: &str) -> bool {
    layout.elements.iter().any(|e| {
        e.window_bundle.as_deref().is_some_and(|wb| {
            wb != target_bundle
                && (wb.contains("inputmethod")
                    || wb.contains("ime")
                    || wb.contains("keyboard")
                    || wb.contains(" CeliaKeyboard"))
        })
    })
}

pub fn match_watch_for_step<'a>(
    case: &'a DiagnoseCase,
    step_num: usize,
    expect: &Expect,
) -> Option<&'a WatchSpec> {
    if let Some(exact_step) = case.watch.iter().find(|w| w.step == step_num) {
        return Some(exact_step);
    }
    case.watch.iter().find(|w| {
        expect
            .element_kind
            .as_deref()
            .is_none_or(|k| k == w.element_kind)
            && expect
                .label
                .as_deref()
                .or(expect.text.as_deref())
                .is_some_and(|lbl| lbl.starts_with(&w.label_prefix))
    })
}

pub fn extract_expected_watch(w: &WatchSpec, expect: &Expect) -> Option<i64> {
    let raw = expect.label.as_deref().or(expect.text.as_deref())?;
    let rest = raw.strip_prefix(&w.label_prefix)?.trim();
    rest.parse::<i64>().ok()
}

pub fn extract_actual_watch(
    layout: Option<&Layout>,
    bundle: &str,
    w: &WatchSpec,
) -> Result<i64, &'static str> {
    let Some(layout) = layout else {
        return Err("layout_read_failed");
    };
    match layout.bundle.as_deref() {
        None => return Err("window_bundle_unverified"),
        Some(fg) if fg != bundle => return Err("foreground_bundle_changed"),
        Some(_) => {}
    }
    let matches: Vec<_> = layout
        .elements
        .iter()
        .filter(|e| {
            (e.window_bundle.is_none() || e.window_bundle.as_deref() == Some(bundle))
                && !is_editable_class(&e.class)
                && e.class == w.element_kind
                && e.text.starts_with(&w.label_prefix)
        })
        .collect();
    match matches.as_slice() {
        [] => Err("watch_element_missing"),
        [one] => one.text[w.label_prefix.len()..]
            .trim()
            .parse::<i64>()
            .map_err(|_| "watch_value_not_integer"),
        _ => Err("ambiguous_watch_element"),
    }
}

pub struct RunCollector<'a> {
    pub run_id: String,
    pub flow_id: String,
    pub case: &'a DiagnoseCase,
    pub hdc: Option<&'a Hdc>,
    pub target: Option<String>,
    pub started_mono: Instant,
    pub env: DiagnosticsEnv,
    pub capture: ClockWindow,
    pub start_instances: ProcessProbe,
    pub evidence: Vec<EvidenceItem>,
    pub gaps: Vec<Gap>,
    pub web_session: Option<crate::web_diag::ActiveWebSession>,
    pub web_unavailable: Option<crate::web_diag::WebDiagnosticsSummary>,
    pub host_web_bounds: Option<(i32, i32, i32, i32)>,
    first_action_checked: bool,
    seq: u64,
}

impl<'a> RunCollector<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        run_id: String,
        flow_id: &str,
        flow: &Flow,
        case: &'a DiagnoseCase,
        step_range: (usize, usize),
        starts_with_target_launch: bool,
        hdc: Option<&'a Hdc>,
        target: Option<&str>,
        dev: &dyn Device,
    ) -> Result<Self, HmError> {
        let serial = target.unwrap_or("default");
        let alias = device_alias(serial);

        let baseline_layout = dev.layout()?;
        let mut gaps = Vec::new();
        if !starts_with_target_launch {
            match baseline_layout.bundle.as_deref() {
                None => gaps.push(Gap {
                    source: "window".into(),
                    reason: "window_bundle_unverified".into(),
                    step: None,
                }),
                Some(fg) if fg != case.bundle => gaps.push(Gap {
                    source: "window".into(),
                    reason: "target_window_mismatch".into(),
                    step: None,
                }),
                Some(_) => {}
            }
        }

        let sys_ver = probe_system_version(hdc, target);
        let font_scale = probe_font_scale(hdc, target);
        let app_meta = hdc.and_then(|h| apps::info(h, target, &case.bundle).ok());
        let start_clock = probe_device_clock(hdc, target);
        let start_instances = probe_process_instances_detailed(hdc, target, &case.bundle);

        let initial_value = case
            .watch
            .first()
            .and_then(|w| extract_actual_watch(Some(&baseline_layout), &case.bundle, w).ok());

        let build_source = app_meta.as_ref().and_then(|a| a.hap_hash.clone());
        let env = DiagnosticsEnv {
            device_alias: alias,
            bundle: case.bundle.clone(),
            system_version_reason: sys_ver.is_none().then(|| "param_unavailable".into()),
            system_version: sys_ver,
            app_version_name: app_meta.as_ref().and_then(|a| a.version_name.clone()),
            app_version_code: app_meta.as_ref().and_then(|a| a.version_code),
            app_version_reason: app_meta.is_none().then(|| "bm_dump_unavailable".into()),
            build_source_reason: build_source
                .is_none()
                .then(|| "unverified_from_version_alone".into()),
            build_source,
            screen: baseline_layout.screen,
            window_bundle: baseline_layout.bundle.clone(),
            orientation: orientation_of(baseline_layout.screen),
            font_scale_reason: font_scale.is_none().then(|| "param_unavailable".into()),
            font_scale,
            keyboard_visible: Some(detect_keyboard_visible(&baseline_layout, &case.bundle)),
            initial_value,
            flow_digest: flow_digest(flow),
            step_range,
        };

        let capture = ClockWindow {
            capture_mode: "snapshot".into(),
            start_device_ms: start_clock.map(|c| c.0),
            start_rtt_ms: start_clock.map(|c| c.1),
            end_device_ms: None,
            end_rtt_ms: None,
            query_since_ms: start_clock.map(|(ms, rtt)| ms.saturating_sub(rtt)),
            query_until_ms: None,
        };

        let started_mono = Instant::now();
        let host_web_bounds =
            crate::web_diag::find_host_web_bounds(&baseline_layout, &case.bundle);
        let mut web_session = None;
        let mut web_unavailable = None;
        if let Some(web_spec) = &case.web {
            match crate::web_diag::check_bundle_debuggable(hdc, target, &case.bundle) {
                Err(reason) => {
                    gaps.push(Gap {
                        source: "web".into(),
                        reason: reason.into(),
                        step: None,
                    });
                    web_unavailable = Some(crate::web_diag::WebDiagnosticsSummary {
                        state: crate::web_diag::WebState::Unavailable,
                        reason: Some(reason.into()),
                        origin: web_spec.origin.clone(),
                        path: crate::web_diag::normalize_path(&web_spec.path),
                        target_id: None,
                        expected_build: web_spec.expected_build.clone(),
                        observed_build: None,
                        build_matched: None,
                        navigation_count: 0,
                        paused_reason: None,
                        domains: std::collections::BTreeMap::new(),
                        exceptions: Vec::new(),
                        console_errors: Vec::new(),
                        requests: Vec::new(),
                        layouts: Vec::new(),
                        bridge_events: Vec::new(),
                    });
                }
                Ok(()) => {
                    let pids: Vec<u32> = match &start_instances {
                        ProcessProbe::Verified(list) => list.iter().map(|i| i.pid).collect(),
                        _ => Vec::new(),
                    };
                    match crate::web_diag::ActiveWebSession::connect(
                        hdc,
                        target,
                        &pids,
                        web_spec,
                        started_mono,
                    ) {
                        Ok(mut ws) => {
                            ws.drain_pending();
                            ws.probe_geometry("baseline", host_web_bounds);
                            web_session = Some(ws);
                        }
                        Err((sum, wgaps)) => {
                            for g in wgaps {
                                if !gaps.contains(&g) {
                                    gaps.push(g);
                                }
                            }
                            web_unavailable = Some(sum);
                        }
                    }
                }
            }
        }

        Ok(Self {
            run_id,
            flow_id: flow_id.to_string(),
            case,
            hdc,
            target: target.map(str::to_string),
            started_mono,
            env,
            capture,
            start_instances,
            evidence: Vec::new(),
            gaps,
            web_session,
            web_unavailable,
            host_web_bounds,
            first_action_checked: false,
            seq: 0,
        })
    }

    pub fn before_step(&mut self, step_num: usize, mutates: bool) {
        if let Some(ws) = self.web_session.as_mut() {
            ws.drain_pending();
            if mutates && !self.first_action_checked {
                self.first_action_checked = true;
                let mono = self.started_mono.elapsed().as_millis() as u64;
                ws.check_subscription_timing(mono);
                ws.probe_geometry(&format!("before_step_{step_num}"), self.host_web_bounds);
            }
        }
    }

    pub fn after_step(&mut self, step_num: usize, mutates: bool, last_layout: Option<&Layout>) {
        if let Some(lay) = last_layout {
            if let Some(bounds) = crate::web_diag::find_host_web_bounds(lay, &self.case.bundle) {
                self.host_web_bounds = Some(bounds);
            }
        }
        if let Some(ws) = self.web_session.as_mut() {
            ws.drain_pending();
            ws.probe_build_and_bridge();
            if mutates {
                ws.probe_geometry(&format!("after_step_{step_num}"), self.host_web_bounds);
            }
        }
    }

    pub fn push_evidence(
        &mut self,
        step: Option<usize>,
        source: &str,
        action: Option<&str>,
        outcome: Option<Outcome>,
        value: Option<Value>,
        detail: Option<Value>,
    ) -> u64 {
        self.seq += 1;
        let mono = self.started_mono.elapsed().as_millis() as u64;
        self.evidence.push(EvidenceItem {
            seq: self.seq,
            step,
            source: source.to_string(),
            action: action.map(str::to_string),
            outcome,
            value,
            detail,
            host_mono_ms: mono,
            source_ts_ms: None,
            source_clock: Some("host_monotonic".into()),
            candidate: false,
            post_hoc: false,
        });
        self.seq
    }

    pub fn add_gap(&mut self, source: &str, reason: &str, step: Option<usize>) {
        let g = Gap {
            source: source.into(),
            reason: reason.into(),
            step,
        };
        if !self.gaps.contains(&g) {
            self.gaps.push(g);
        }
    }

    pub fn has_window_gap(&self) -> bool {
        self.gaps.iter().any(|g| g.source == "window")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn finish(
        mut self,
        mut verdict: Verdict,
        layer: &str,
        failed_step: Option<usize>,
        precondition_met: Option<bool>,
        expected: Option<Value>,
        actual: Option<Value>,
        attempted_actions: usize,
        applied_actions: usize,
        retry_safe: bool,
        mut web_report: Option<Value>,
        run_dir: &Path,
    ) -> DiagnosticsReport {
        let mut final_layer = layer.to_string();
        if let Some(ws) = self.web_session.take() {
            let (sum, wgaps, web_override) = ws.finish(&mut self.evidence, &mut self.seq);
            for g in wgaps {
                if !self.gaps.contains(&g) {
                    self.gaps.push(g);
                }
            }
            if verdict == Verdict::Pass {
                if let Some((ov_v, ov_layer)) = web_override {
                    verdict = ov_v;
                    final_layer = ov_layer.to_string();
                }
            }
            web_report = Some(json!(sum));
        } else if let Some(sum) = self.web_unavailable.take() {
            web_report = Some(json!(sum));
        }

        // 核对结束时刻设备是否被替换、进程实例是否仍一致，并在窗口可信时采样目标实例日志。
        if let Some(hdc) = self.hdc {
            let still_same_device = hdc
                .select_target(self.target.as_deref())
                .ok()
                .is_some_and(|cur| self.target.as_deref().is_none_or(|t| cur == t));
            if !still_same_device {
                self.add_gap("device", "device_disconnected_or_replaced", failed_step);
                self.add_gap("hilog", "device_changed", None);
            } else {
                self.collect_verified_logs(hdc);
            }
        } else {
            self.add_gap("hilog", "instance_unverified", None);
        }

        let mut report = DiagnosticsReport {
            version: 1,
            run_id: self.run_id,
            flow: self.flow_id,
            fixture: self.case.fixture.clone(),
            verdict,
            layer: final_layer,
            failed_step,
            precondition_met,
            expected,
            actual,
            attempted_actions,
            applied_actions,
            retry_safe,
            env: self.env,
            capture: self.capture,
            evidence: self.evidence,
            gaps: self.gaps,
            web: web_report,
            persist_warning: None,
        };
        if let Err(warn) = persist_diagnostics(run_dir, &report) {
            report.persist_warning = Some(warn);
        }
        report
    }

    fn collect_verified_logs(&mut self, hdc: &Hdc) {
        let end_clock = probe_device_clock(Some(hdc), self.target.as_deref());
        if let Some((end_ms, end_rtt)) = end_clock {
            self.capture.end_device_ms = Some(end_ms);
            self.capture.end_rtt_ms = Some(end_rtt);
            self.capture.query_until_ms = Some(end_ms.saturating_add(end_rtt).saturating_add(1));
        }

        let (start_insts, candidate_only) = match &self.start_instances {
            ProcessProbe::Verified(list) => (list.clone(), false),
            ProcessProbe::CandidateWithoutBootId(list) => {
                let cloned = list.clone();
                self.add_gap("process", "boot_id_unreadable_candidate_only", None);
                (cloned, true)
            }
            ProcessProbe::Unverified(reason) => {
                let r = *reason;
                self.add_gap("hilog", r, None);
                return;
            }
        };
        let end_probe = probe_process_instances_detailed(Some(hdc), self.target.as_deref(), &self.case.bundle);
        let end_insts = match end_probe {
            ProcessProbe::Verified(list) if !candidate_only => list,
            ProcessProbe::CandidateWithoutBootId(list) if candidate_only => list,
            ProcessProbe::Verified(list) if candidate_only => list
                .into_iter()
                .map(|mut i| {
                    i.boot_id.clear();
                    i
                })
                .collect(),
            ProcessProbe::Unverified(reason) => {
                self.add_gap("hilog", reason, None);
                return;
            }
            _ => {
                self.add_gap("hilog", "instance_changed_during_run", None);
                return;
            }
        };
        if start_insts != end_insts {
            self.add_gap("hilog", "instance_changed_during_run", None);
            return;
        }
        let (Some(since_ms), Some(until_ms)) = (self.capture.query_since_ms, self.capture.query_until_ms) else {
            self.add_gap("clock", "device_clock_unavailable", None);
            self.add_gap("hilog", "clock_uncalibrated", None);
            return;
        };
        if since_ms >= until_ms {
            self.add_gap("clock", "clock_went_backwards", None);
            return;
        }

        let start_exact = self.capture.start_device_ms.unwrap_or(since_ms);
        let end_exact = self.capture.end_device_ms.unwrap_or(until_ms);

        for inst in &start_insts {
            let q = LogQuery {
                pid: Some(inst.pid),
                instance_id: (!candidate_only).then(|| inst.instance_id(&self.env.device_alias)),
                expected_bundle: Some(self.case.bundle.clone()),
                since_ms: Some(since_ms),
                until_ms: Some(until_ms),
                limit: 20,
                extra_secrets: Vec::new(),
            };
            match hilog::collect_with_query(hdc, self.target.as_deref(), &q) {
                Ok(rep) => {
                    if rep.sources.hilog.state != SourceState::Ok {
                        self.add_gap(
                            "hilog",
                            rep.sources.hilog.reason.as_deref().unwrap_or("partial"),
                            None,
                        );
                    }
                    if rep.sources.faultlog.state != SourceState::Ok {
                        self.add_gap(
                            "faultlog",
                            rep.sources.faultlog.reason.as_deref().unwrap_or("partial"),
                            None,
                        );
                    }
                    // 诊断报告采用允许列表：仅保留条数、PID、时间戳与脱敏 tag，不附原始日志正文。
                    for err_line in &rep.errors {
                        let ts = err_line
                            .split_whitespace()
                            .next()
                            .and_then(hilog::parse_epoch_token);
                        let tag = err_line
                            .split_whitespace()
                            .nth(4)
                            .map(|s| s.trim_end_matches(':').to_string())
                            .unwrap_or_else(|| "<tag>".into());
                        let candidate =
                            candidate_only || ts.is_some_and(|t| t < start_exact || t > end_exact);
                        self.seq += 1;
                        self.evidence.push(EvidenceItem {
                            seq: self.seq,
                            step: None,
                            source: "hilog".into(),
                            action: None,
                            outcome: None,
                            value: None,
                            detail: Some(json!({
                                "pid": inst.pid,
                                "level": "E",
                                "tag": crate::redact::redact_tag(&tag),
                            })),
                            host_mono_ms: self.started_mono.elapsed().as_millis() as u64,
                            source_ts_ms: ts,
                            source_clock: Some("device_epoch_ms".into()),
                            candidate,
                            post_hoc: false,
                        });
                    }
                    for fault in &rep.fault_files {
                        self.seq += 1;
                        self.evidence.push(EvidenceItem {
                            seq: self.seq,
                            step: None,
                            source: "faultlog".into(),
                            action: None,
                            outcome: None,
                            value: None,
                            detail: Some(json!({ "pid": inst.pid, "kind": classify_fault_kind(fault) })),
                            host_mono_ms: self.started_mono.elapsed().as_millis() as u64,
                            source_ts_ms: None,
                            source_clock: Some("device_epoch_ms".into()),
                            candidate: false,
                            post_hoc: false,
                        });
                    }
                }
                Err(_) => self.add_gap("hilog", "collection_failed", None),
            }
        }
    }
}

fn classify_fault_kind(filename: &str) -> &'static str {
    let lower = filename.to_ascii_lowercase();
    if lower.starts_with("cppcrash") {
        "cppcrash"
    } else if lower.starts_with("jscrash") {
        "jscrash"
    } else if lower.starts_with("appfreeze") {
        "appfreeze"
    } else {
        "fault"
    }
}

pub fn persist_diagnostics(run_dir: &Path, report: &DiagnosticsReport) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(report).map_err(|e| format!("serialize_failed: {e}"))?;
    if bytes.len() > MAX_DIAGNOSTICS_BYTES {
        return Err(format!(
            "diagnostics_exceeded_budget: {} > {MAX_DIAGNOSTICS_BYTES}",
            bytes.len()
        ));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(run_dir)
        .map_err(|e| format!("temp_create_failed: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600));
    }
    tmp.write_all(&bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("write_failed: {e}"))?;
    tmp.persist(run_dir.join("diagnostics.json"))
        .map(|_| ())
        .map_err(|e| format!("persist_failed: {}", e.error))
}

pub fn load_verified_diagnostics(run_dir: &Path, expected_flow: &str) -> Option<DiagnosticsReport> {
    let path = run_dir.join("diagnostics.json");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_DIAGNOSTICS_BYTES as u64
    {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let report: DiagnosticsReport = serde_json::from_slice(&bytes).ok()?;
    if report.version != 1 || report.flow != expected_flow {
        return None;
    }
    Some(report)
}

pub fn preflight_lease_and_target(
    hdc: &Hdc,
    requested_target: Option<&str>,
    owner: &str,
) -> Result<String, HmError> {
    let serial = hdc.select_target(requested_target)?;
    let mgr = LeaseManager::new()?;
    mgr.check_free_or_owned(&serial, owner)?;
    Ok(serial)
}

pub fn tool_failure_verdict(kind: FailureKind) -> bool {
    matches!(
        kind,
        FailureKind::HdcMissing
            | FailureKind::HdcVersionUnsupported
            | FailureKind::NoDevice
            | FailureKind::DeviceOffline
            | FailureKind::DeviceAmbiguous
            | FailureKind::DeviceUnauthorized
            | FailureKind::DeviceLocked
            | FailureKind::UitestUnavailable
            | FailureKind::LeaseHeld
            | FailureKind::HdcCmdFailed
            | FailureKind::OutcomeUnknown
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spaced_system_version_and_validates_font_scale() {
        assert_eq!(
            parse_system_version_value("OpenHarmony-7.0.0.130 (SP1)\n"),
            Some("OpenHarmony-7.0.0.130 (SP1)".into())
        );
        assert_eq!(parse_system_version_value("Get parameter fail"), None);
        assert_eq!(parse_system_version_value("[Fail] invalid param"), None);
        assert_eq!(parse_font_scale_value("1.15\n"), Some("1.15".into()));
        assert_eq!(parse_font_scale_value("Get parameter fail"), None);
        assert_eq!(parse_font_scale_value("99.0"), None);
    }
}

//! 实时按序增量诊断（Batch D `hm_diagnose`）与修复前后同条件只读复测比对（`compare_to`）。

use crate::diagnose::{
    device_alias, probe_device_clock, probe_process_instances_detailed, DiagnoseCase,
    DiagnosticsReport, EvidenceItem, Gap, ProcessInstance, ProcessProbe, Verdict,
};
use crate::driver::UiDriver;
use crate::error::HmError;
use crate::hdc::Hdc;
use crate::hilog;
use crate::lease::LeaseManager;
use crate::redact::redact_tag;
use crate::web_diag::ActiveWebSession;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const MAX_LIVE_EVENTS: usize = 512;
pub const MAX_LIVE_BYTES: usize = 1024 * 1024;
pub const MAX_SINGLE_EVENT_BYTES: usize = 8 * 1024;
pub const DEFAULT_READ_LIMIT: usize = 20;
pub const MAX_READ_LIMIT: usize = 200;
const DEFAULT_IDLE_TIMEOUT_MS: u64 = 120_000;
const POLL_INTERVAL_MS: u64 = 120;

#[derive(Debug, Clone, Serialize)]
pub struct BufferedItem {
    pub item: EvidenceItem,
    #[serde(skip)]
    pub byte_len: usize,
}

pub struct LiveBuffer {
    pub run_id: String,
    pub owner: String,
    pub target: String,
    pub bundle: String,
    pub fixture: Option<String>,
    pub active: bool,
    pub stop_reason: Option<String>,
    pub capture_mode: String,
    pub sources: Value,
    pub items: VecDeque<BufferedItem>,
    pub total_bytes: usize,
    pub next_seq: u64,
    pub dropped_events: usize,
    pub dropped_bytes: usize,
    pub first_deviation: Option<EvidenceItem>,
    pub gaps: Vec<Gap>,
    pub last_activity: Instant,
    pub started_mono: Instant,
}

impl LiveBuffer {
    pub fn new(
        run_id: String,
        owner: String,
        target: String,
        case: &DiagnoseCase,
        capture_mode: String,
        sources: Value,
        started_mono: Instant,
    ) -> Self {
        Self {
            run_id,
            owner,
            target,
            bundle: case.bundle.clone(),
            fixture: case.fixture.clone(),
            active: true,
            stop_reason: None,
            capture_mode,
            sources,
            items: VecDeque::new(),
            total_bytes: 0,
            next_seq: 0,
            dropped_events: 0,
            dropped_bytes: 0,
            first_deviation: None,
            gaps: Vec::new(),
            last_activity: Instant::now(),
            started_mono,
        }
    }

    pub fn add_gap(&mut self, source: &str, reason: &str) {
        let g = Gap {
            source: source.into(),
            reason: reason.into(),
            step: None,
        };
        if !self.gaps.contains(&g) {
            self.gaps.push(g);
        }
    }

    pub fn push(&mut self, mut ev: EvidenceItem, is_deviation: bool) -> u64 {
        self.next_seq += 1;
        ev.seq = self.next_seq;
        let mut serialized_len = serde_json::to_vec(&ev).map(|b| b.len()).unwrap_or(256);
        if serialized_len > MAX_SINGLE_EVENT_BYTES {
            let original_source = ev.source.clone();
            ev.value = None;
            ev.detail = Some(json!({
                "truncated": true,
                "reason": "single_event_exceeded_budget",
                "original_bytes": serialized_len,
                "source": original_source,
            }));
            serialized_len = serde_json::to_vec(&ev).map(|b| b.len()).unwrap_or(192);
        }
        if is_deviation && self.first_deviation.is_none() {
            self.first_deviation = Some(ev.clone());
        }
        while (self.items.len() >= MAX_LIVE_EVENTS
            || self.total_bytes + serialized_len > MAX_LIVE_BYTES)
            && !self.items.is_empty()
        {
            if let Some(removed) = self.items.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                self.dropped_events += 1;
                self.dropped_bytes += removed.byte_len;
            }
        }
        self.total_bytes += serialized_len;
        self.items.push_back(BufferedItem {
            item: ev,
            byte_len: serialized_len,
        });
        self.next_seq
    }

    pub fn read_since(&mut self, after_seq: u64, limit: usize) -> Value {
        self.last_activity = Instant::now();
        let limit = limit.clamp(1, MAX_READ_LIMIT);
        let oldest_seq = self.items.front().map(|b| b.item.seq);
        let expired_range = match oldest_seq {
            Some(oldest) if oldest > after_seq.saturating_add(1) => {
                Some(json!([after_seq + 1, oldest - 1]))
            }
            None if self.next_seq > after_seq && self.dropped_events > 0 => {
                Some(json!([after_seq + 1, self.next_seq]))
            }
            _ => None,
        };

        let matching: Vec<&EvidenceItem> = self
            .items
            .iter()
            .map(|b| &b.item)
            .filter(|e| e.seq > after_seq)
            .collect();
        let total_matching = matching.len();
        let slice: Vec<EvidenceItem> = matching.into_iter().take(limit).cloned().collect();
        let has_more = total_matching > slice.len();
        let next_seq = slice.last().map(|e| e.seq).unwrap_or(after_seq);

        let mut out = json!({
            "run_id": self.run_id,
            "active": self.active,
            "capture_mode": self.capture_mode,
            "events": slice,
            "next_seq": next_seq,
            "has_more": has_more,
            "dropped": self.dropped_events,
            "dropped_bytes": self.dropped_bytes,
            "gaps": self.gaps,
            "manual_actions": Value::Null,
        });
        if let Some(exp) = expired_range {
            out["expired_range"] = exp;
        }
        if let Some(reason) = &self.stop_reason {
            out["stop_reason"] = json!(reason);
        }
        if let Some(dev) = &self.first_deviation {
            out["first_deviation_seq"] = json!(dev.seq);
        }
        out
    }

    pub fn get_by_seq(&mut self, seq: u64) -> Value {
        self.last_activity = Instant::now();
        if let Some(found) = self.items.iter().find(|b| b.item.seq == seq) {
            return json!({
                "run_id": self.run_id,
                "found": true,
                "event": found.item,
            });
        }
        if self.first_deviation.as_ref().is_some_and(|d| d.seq == seq) {
            return json!({
                "run_id": self.run_id,
                "found": true,
                "retained_as": "first_deviation",
                "event": self.first_deviation,
            });
        }
        json!({
            "run_id": self.run_id,
            "found": false,
            "expired": seq <= self.next_seq,
            "seq": seq,
        })
    }
}

struct RunningWorker {
    run_id: String,
    owner: String,
    cancel: Arc<AtomicBool>,
    buffer: Arc<Mutex<LiveBuffer>>,
    join: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct LiveDiagnoseManager {
    current: Option<RunningWorker>,
    last_stopped: Option<(String, String, Arc<Mutex<LiveBuffer>>)>,
}

impl Drop for LiveDiagnoseManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

impl LiveDiagnoseManager {
    pub fn shutdown_all(&mut self) {
        if let Some(mut worker) = self.current.take() {
            worker.cancel.store(true, Ordering::Release);
            if let Some(handle) = worker.join.take() {
                let _ = handle.join();
            }
            if let Ok(mut buf) = worker.buffer.lock() {
                buf.active = false;
                if buf.stop_reason.is_none() {
                    buf.stop_reason = Some("session_closed".into());
                }
            }
            self.last_stopped = Some((worker.run_id, worker.owner, worker.buffer));
        }
    }

    pub fn tracing(&self) -> bool {
        self.current.as_ref().is_some_and(|w| w.buffer.lock().is_ok_and(|b| b.active))
    }

    pub fn record_session_step(
        &self,
        owner: &str,
        target: Option<&str>,
        step: crate::batch::StepWindows<'_>,
    ) {
        use crate::action::Action;
        let Some(worker) = &self.current else { return };
        if worker.owner != owner {
            return;
        }
        if let Ok(mut buf) = worker.buffer.lock() {
            if !buf.active {
                return;
            }
            if target != Some(buf.target.as_str()) {
                buf.add_gap("device", "device_mismatch_step_ignored");
                return;
            }
            let requested = match step.action {
                Action::LaunchApp { app, .. } | Action::StopApp { app } => Some(app),
                Action::WaitFor { expect, .. } => expect.app.as_ref(),
                _ => None,
            };
            if requested.is_some_and(|app| app != &buf.bundle) {
                buf.add_gap("window", "target_window_mismatch");
                return;
            }
            let observed_bundle = match step.action {
                Action::LaunchApp { .. } | Action::WaitFor { .. } => step.after,
                _ => step.before,
            };
            match observed_bundle {
                Some(b) if b == buf.bundle => {}
                None => {
                    buf.add_gap("window", "window_bundle_unverified");
                    return;
                }
                Some(_) => {
                    buf.add_gap("window", "target_window_mismatch");
                    return;
                }
            }
            buf.last_activity = Instant::now();
            let mono = buf.started_mono.elapsed().as_millis() as u64;
            let is_dev = step.outcome != crate::outcome::Outcome::Applied;
            let bundle = buf.bundle.clone();
            let detail = json!({
                "window_bundle": bundle,
                "target_before": step.before.map(|v| v == bundle),
                "target_after": step.after.map(|v| v == bundle),
            });
            buf.push(
                EvidenceItem {
                    seq: 0,
                    step: Some(step.index),
                    source: "action".into(),
                    action: Some(step.action.name().to_string()),
                    outcome: Some(step.outcome),
                    value: None,
                    detail: Some(detail),
                    host_mono_ms: mono,
                    source_ts_ms: None,
                    source_clock: Some("host_monotonic".into()),
                    candidate: false,
                    post_hoc: false,
                },
                is_dev,
            );
        }
    }

    pub fn handle(
        &mut self,
        args: &Value,
        owner: &str,
        pinned_target: Option<&str>,
    ) -> Result<(Value, Option<String>), HmError> {
        let obj = args
            .as_object()
            .ok_or_else(|| HmError::invalid_action("hm_diagnose 参数必须是 JSON 对象。", ""))?;
        let op = obj
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| HmError::invalid_action("缺少 op 字段（start / read / stop）。", ""))?;

        // 回收已自行停止的后台线程
        if self
            .current
            .as_ref()
            .is_some_and(|w| w.buffer.lock().map(|b| !b.active).unwrap_or(false))
        {
            if let Some(mut finished) = self.current.take() {
                finished.cancel.store(true, Ordering::Release);
                if let Some(h) = finished.join.take() {
                    let _ = h.join();
                }
                self.last_stopped = Some((finished.run_id, finished.owner, finished.buffer));
            }
        }

        match op {
            "start" => self.op_start(obj, owner, pinned_target),
            "read" => self.op_read(obj, owner).map(|v| (v, None)),
            "stop" => self.op_stop(obj, owner).map(|v| (v, None)),
            other => Err(HmError::invalid_action(
                format!("未知 op \"{other}\"，仅支持 start / read / stop。"),
                "",
            )),
        }
    }

    fn op_start(
        &mut self,
        obj: &serde_json::Map<String, Value>,
        owner: &str,
        pinned_target: Option<&str>,
    ) -> Result<(Value, Option<String>), HmError> {
        for k in obj.keys() {
            if !matches!(k.as_str(), "op" | "diagnose" | "manual_stop") {
                return Err(HmError::invalid_action(
                    format!("start 不接受字段 \"{k}\"。"),
                    "",
                ));
            }
        }
        let manual_stop = match obj.get("manual_stop") {
            None => false,
            Some(Value::Bool(b)) => *b,
            _ => return Err(HmError::invalid_action("manual_stop 必须是布尔值。", "")),
        };
        if let Some(active) = &self.current {
            if active.buffer.lock().map(|b| b.active).unwrap_or(false) {
                return Err(HmError::invalid_action(
                    format!("已有活动的实时诊断会话 {}，请先 stop。", active.run_id),
                    "",
                ));
            }
        }
        let diag_val = obj
            .get("diagnose")
            .ok_or_else(|| HmError::invalid_action("start 缺少 diagnose 配置对象。", ""))?;
        let case = DiagnoseCase::from_value(diag_val)?;
        case.validate_standalone()?;

        let hdc = Hdc::detect()?;
        let serial = hdc.select_target(pinned_target)?;
        // 不抢占租约，但若已被其他会话持有则明确拒绝。
        LeaseManager::new()?.check_free_or_owned(&serial, owner)?;

        let started_mono = Instant::now();
        let dev = UiDriver::new(&hdc, Some(&serial));
        let baseline_layout = dev.read_layout().ok();
        let baseline_bundle = baseline_layout.as_ref().and_then(|l| l.bundle.clone());
        let window_matched = baseline_bundle.as_deref() == Some(case.bundle.as_str());
        let start_clock = probe_device_clock(Some(&hdc), Some(&serial));
        let start_probe = probe_process_instances_detailed(Some(&hdc), Some(&serial), &case.bundle);
        let verified_pids: Vec<u32> = match &start_probe {
            ProcessProbe::Verified(v) => v.iter().map(|i| i.pid).collect(),
            _ => Vec::new(),
        };

        let (web_session, web_status) = match &case.web {
            Some(wspec) => match ActiveWebSession::connect(
                Some(&hdc),
                Some(&serial),
                &verified_pids,
                wspec,
                started_mono,
            ) {
                Ok(ws) => (Some(ws), json!({"state": "ok"})),
                Err((sum, _)) => (
                    None,
                    json!({"state": "unavailable", "reason": sum.reason}),
                ),
            },
            None => (None, json!({"state": "disabled"})),
        };

        let (start_insts, candidate_only, hilog_avail, capture_mode) = match &start_probe {
            ProcessProbe::Verified(v) if start_clock.is_some() => (
                Some(v.clone()),
                false,
                json!({"state": "ok", "mode": "instance_poll"}),
                "live_poll",
            ),
            ProcessProbe::CandidateWithoutBootId(v) if start_clock.is_some() => (
                Some(v.clone()),
                true,
                json!({
                    "state": "partial",
                    "mode": "candidate_pid_poll",
                    "reason": "boot_id_unreadable_candidate_only"
                }),
                "live_candidate_poll",
            ),
            ProcessProbe::Verified(_) | ProcessProbe::CandidateWithoutBootId(_) => (
                None,
                false,
                json!({
                    "state": "partial",
                    "mode": "unverified_paused",
                    "reason": "device_clock_unavailable"
                }),
                if web_session.is_some() {
                    "live_poll"
                } else {
                    "snapshot_degraded"
                },
            ),
            ProcessProbe::Unverified(reason) => (
                None,
                false,
                json!({
                    "state": "partial",
                    "mode": "unverified_paused",
                    "reason": reason
                }),
                if web_session.is_some() {
                    "live_poll"
                } else {
                    "snapshot_degraded"
                },
            ),
        };
        let sources = json!({
            "layout": if baseline_layout.is_some() { "ok" } else { "unavailable" },
            "hilog": hilog_avail,
            "web": web_status,
        });

        let run_id = generate_run_id(owner);
        let mut buf = LiveBuffer::new(
            run_id.clone(),
            owner.to_string(),
            serial.clone(),
            &case,
            capture_mode.into(),
            sources.clone(),
            started_mono,
        );
        match baseline_bundle.as_deref() {
            None => buf.add_gap("window", "window_bundle_unverified"),
            Some(fg) if fg != case.bundle => buf.add_gap("window", "target_window_mismatch"),
            Some(_) => {}
        }
        match &start_probe {
            ProcessProbe::CandidateWithoutBootId(_) => {
                buf.add_gap("process", "boot_id_unreadable_candidate_only");
            }
            ProcessProbe::Unverified(reason) => {
                buf.add_gap("hilog", reason);
            }
            ProcessProbe::Verified(_) => {}
        }
        if start_clock.is_none() {
            buf.add_gap("clock", "device_clock_unavailable");
        }
        if let Some(wspec) = &case.web {
            let _ = wspec;
            if web_session.is_none() {
                if let Some(r) = sources["web"]["reason"].as_str() {
                    buf.add_gap("web", r);
                }
            } else if let Some(ws) = &web_session {
                for g in &ws.gaps {
                    buf.add_gap(&g.source, &g.reason);
                }
            }
        }
        if let Some(lay) = &baseline_layout {
            if let Some(w) = case.watch.first() {
                if let Ok(v) = crate::diagnose::extract_actual_watch(Some(lay), &case.bundle, w) {
                    buf.push(
                        EvidenceItem {
                            seq: 0,
                            step: None,
                            source: "layout".into(),
                            action: Some("baseline".into()),
                            outcome: None,
                            value: Some(json!(v)),
                            detail: None,
                            host_mono_ms: 0,
                            source_ts_ms: None,
                            source_clock: Some("host_monotonic".into()),
                            candidate: false,
                            post_hoc: false,
                        },
                        false,
                    );
                }
            }
        }

        let shared_buf = Arc::new(Mutex::new(buf));
        let cancel = Arc::new(AtomicBool::new(false));
        let bg_buf = Arc::clone(&shared_buf);
        let bg_cancel = Arc::clone(&cancel);
        let bg_owner = owner.to_string();
        let bg_serial = serial.clone();
        let bg_bundle = case.bundle.clone();
        let idle_ms = (!manual_stop).then(|| {
            std::env::var("HMOS_DIAG_IDLE_MS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&v| v >= 50)
                .unwrap_or(DEFAULT_IDLE_TIMEOUT_MS)
        });

        let join = std::thread::Builder::new()
            .name(format!("hm-diag-{run_id}"))
            .spawn(move || {
                collector_loop(
                    hdc,
                    bg_serial,
                    bg_owner,
                    bg_bundle,
                    start_insts,
                    candidate_only,
                    start_clock,
                    web_session,
                    bg_buf,
                    bg_cancel,
                    idle_ms.map(Duration::from_millis),
                );
            })
            .map_err(HmError::from_io)?;

        self.current = Some(RunningWorker {
            run_id: run_id.clone(),
            owner: owner.to_string(),
            cancel,
            buffer: shared_buf,
            join: Some(join),
        });

        let reply = json!({
            "run_id": run_id,
            "active": true,
            "idle_timeout_ms": idle_ms,
            "device_alias": device_alias(&serial),
            "bundle": case.bundle,
            "window_bundle": baseline_bundle,
            "window_matched": window_matched,
            "fixture": case.fixture,
            "capture_mode": capture_mode,
            "sources": sources,
            "realtime_note": "stdio MCP 串行应答：后台在本地持续收集，模型通过 read 按游标增量获取新证据。",
        });
        Ok((reply, Some(serial)))
    }

    fn op_read(&mut self, obj: &serde_json::Map<String, Value>, owner: &str) -> Result<Value, HmError> {
        for k in obj.keys() {
            if !matches!(k.as_str(), "op" | "run_id" | "after_seq" | "limit" | "evidence_seq" | "brief" | "wait_ms") {
                return Err(HmError::invalid_action(
                    format!("read 不接受字段 \"{k}\"（禁止传入本地路径或未知参数）。"),
                    "",
                ));
            }
        }
        let run_id = obj
            .get("run_id")
            .and_then(Value::as_str)
            .ok_or_else(|| HmError::invalid_action("read 缺少 run_id。", ""))?;

        let buf_arc = self.lookup_buffer(run_id, owner)?;
        let brief = obj.get("brief").map_or(Some(false), Value::as_bool)
            .ok_or_else(|| HmError::invalid_action("brief 必须是布尔值。", ""))?;
        let wait_ms = obj.get("wait_ms").map_or(Some(0), Value::as_u64).filter(|ms| *ms <= 10_000)
            .ok_or_else(|| HmError::invalid_action("wait_ms 需为 0 至 10000。", ""))?;
        if let Some(ev_seq_val) = obj.get("evidence_seq") {
            if brief || wait_ms > 0 {
                return Err(HmError::invalid_action("单条补查不可与 brief 或等待合用。", ""));
            }
            let seq = ev_seq_val
                .as_u64()
                .filter(|&n| n >= 1)
                .ok_or_else(|| HmError::invalid_action("evidence_seq 必须为正整数。", ""))?;
            return Ok(buf_arc.lock().unwrap().get_by_seq(seq));
        }
        let after_seq = match obj.get("after_seq") {
            Some(v) => v
                .as_u64()
                .ok_or_else(|| HmError::invalid_action("after_seq 必须为非负整数。", ""))?,
            None => 0,
        };
        let limit = match obj.get("limit") {
            Some(v) => {
                let n = v
                    .as_u64()
                    .filter(|&n| n >= 1 && (n as usize) <= MAX_READ_LIMIT)
                    .ok_or_else(|| {
                        HmError::invalid_action(
                            format!("limit 必须为 1 至 {MAX_READ_LIMIT} 的整数。"),
                            "",
                        )
                    })?;
                n as usize
            }
            None => DEFAULT_READ_LIMIT,
        };
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let mut buf = buf_arc.lock().unwrap();
        buf.last_activity = Instant::now();
        let initial_gaps = buf.gaps.len();
        while buf.active && buf.next_seq <= after_seq && buf.gaps.len() == initial_gaps && Instant::now() < deadline {
            drop(buf);
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(50)));
            buf = buf_arc.lock().unwrap();
        }
        let page = buf.read_since(after_seq, limit);
        drop(buf);
        Ok(if brief { crate::brief::live(&page, after_seq) } else { page })
    }

    fn op_stop(&mut self, obj: &serde_json::Map<String, Value>, owner: &str) -> Result<Value, HmError> {
        for k in obj.keys() {
            if !matches!(k.as_str(), "op" | "run_id") {
                return Err(HmError::invalid_action(format!("stop 不接受字段 \"{k}\"。"), ""));
            }
        }
        let run_id = obj
            .get("run_id")
            .and_then(Value::as_str)
            .ok_or_else(|| HmError::invalid_action("stop 缺少 run_id。", ""))?;

        if self.current.as_ref().is_some_and(|w| w.run_id == run_id) {
            let worker_owner = self.current.as_ref().unwrap().owner.clone();
            if worker_owner != owner {
                return Err(HmError::invalid_action("无权停止其他会话的诊断运行。", ""));
            }
            let mut worker = self.current.take().unwrap();
            worker.cancel.store(true, Ordering::Release);
            if let Some(handle) = worker.join.take() {
                let _ = handle.join();
            }
            let summary = {
                let mut buf = worker.buffer.lock().unwrap();
                buf.active = false;
                if buf.stop_reason.is_none() {
                    buf.stop_reason = Some("stopped_by_caller".into());
                }
                json!({
                    "run_id": buf.run_id,
                    "active": false,
                    "stopped": true,
                    "already_stopped": false,
                    "stop_reason": buf.stop_reason,
                    "total_events": buf.next_seq,
                    "dropped": buf.dropped_events,
                    "gaps": buf.gaps,
                })
            };
            self.last_stopped = Some((worker.run_id, worker.owner, worker.buffer));
            return Ok(summary);
        }

        if let Some((last_id, last_owner, buf_arc)) = &self.last_stopped {
            if last_id == run_id {
                if last_owner != owner {
                    return Err(HmError::invalid_action("无权访问其他会话的诊断运行。", ""));
                }
                let buf = buf_arc.lock().unwrap();
                return Ok(json!({
                    "run_id": buf.run_id,
                    "active": false,
                    "stopped": true,
                    "already_stopped": true,
                    "stop_reason": buf.stop_reason,
                    "total_events": buf.next_seq,
                    "dropped": buf.dropped_events,
                    "gaps": buf.gaps,
                }));
            }
        }

        Err(HmError::invalid_action(
            format!("找不到当前会话的诊断运行 \"{run_id}\"。"),
            "",
        ))
    }

    fn lookup_buffer(&self, run_id: &str, owner: &str) -> Result<Arc<Mutex<LiveBuffer>>, HmError> {
        if let Some(w) = &self.current {
            if w.run_id == run_id {
                if w.owner != owner {
                    return Err(HmError::invalid_action("禁止跨 owner 读取诊断事件。", ""));
                }
                return Ok(Arc::clone(&w.buffer));
            }
        }
        if let Some((last_id, last_owner, buf)) = &self.last_stopped {
            if last_id == run_id {
                if last_owner != owner {
                    return Err(HmError::invalid_action("禁止跨 owner 读取诊断事件。", ""));
                }
                return Ok(Arc::clone(buf));
            }
        }
        Err(HmError::invalid_action(
            format!("未知或不属于当前会话的 run_id \"{run_id}\"。"),
            "",
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn collector_loop(
    hdc: Hdc,
    serial: String,
    owner: String,
    bundle: String,
    start_insts: Option<Vec<ProcessInstance>>,
    candidate_only: bool,
    start_clock: Option<(u64, u64)>,
    mut web_session: Option<ActiveWebSession>,
    buffer: Arc<Mutex<LiveBuffer>>,
    cancel: Arc<AtomicBool>,
    idle_timeout: Option<Duration>,
) {
    let mut last_device_ms = start_clock.map(|(ms, rtt)| ms.saturating_sub(rtt));
    let start_exact_ms = start_clock.map(|c| c.0).unwrap_or(0);
    let mut seen_hilog: BTreeSet<(u64, u32, usize, String)> = BTreeSet::new();
    let mut seen_web_reqs: BTreeSet<(u32, String, String)> = BTreeSet::new();
    let mut seen_web_bridge = 0usize;
    let mut last_nav_seq = 1u32;

    while !cancel.load(Ordering::Acquire) {
        if let Some(timeout) = idle_timeout {
            let buf = buffer.lock().unwrap();
            if buf.last_activity.elapsed() >= timeout {
                drop(buf);
                stop_with_reason(&buffer, "idle_timeout", Some(("session", "idle_timeout")));
                break;
            }
        }

        if let Ok(mgr) = LeaseManager::new() {
            if let Some(lease) = mgr.read(&serial).filter(|l| !l.expired()) {
                if lease.owner != owner {
                    stop_with_reason(
                        &buffer,
                        "lease_owner_changed",
                        Some(("lease", "lease_owner_changed")),
                    );
                    break;
                }
            }
        }

        if hdc.select_target(Some(&serial)).is_err() {
            stop_with_reason(
                &buffer,
                "device_disconnected",
                Some(("device", "device_disconnected")),
            );
            break;
        }

        if let Some(expected_insts) = &start_insts {
            let still_same = match probe_process_instances_detailed(Some(&hdc), Some(&serial), &bundle) {
                ProcessProbe::Verified(cur) if !candidate_only => &cur == expected_insts,
                ProcessProbe::CandidateWithoutBootId(cur) if candidate_only => &cur == expected_insts,
                ProcessProbe::Verified(cur) if candidate_only => {
                    let norm: Vec<ProcessInstance> = cur
                        .into_iter()
                        .map(|mut i| {
                            i.boot_id.clear();
                            i
                        })
                        .collect();
                    &norm == expected_insts
                }
                _ => false,
            };
            if !still_same {
                let disconnected = hdc.select_target(Some(&serial)).is_err()
                    || hdc.shell(Some(&serial), &format!("pidof {}", crate::driver::shell_quote(&bundle))).is_err();
                let (reason, src) = if disconnected {
                    ("device_disconnected", "device")
                } else {
                    ("process_instance_ended", "process")
                };
                stop_with_reason(&buffer, reason, Some((src, reason)));
                break;
            }

            if let Some(prev_ms) = last_device_ms {
                if let Some((now_dev_ms, rtt)) = probe_device_clock(Some(&hdc), Some(&serial)) {
                    let backwards = now_dev_ms + rtt < prev_ms;
                    let query_since = prev_ms.min(now_dev_ms.saturating_sub(rtt));
                    let query_until = now_dev_ms.saturating_add(rtt).saturating_add(1);
                    if query_since < query_until {
                        // Only overlapping polling intervals can repeat the same log entry.
                        seen_hilog.retain(|(ts, ..)| *ts >= query_since);
                        for inst in expected_insts {
                            if let Ok(raw) = hdc.shell(
                                Some(&serial),
                                &format!("hilog -x -v epoch -P {}", inst.pid),
                            ) {
                                let parsed = hilog::parse_hilog(&raw);
                                let mut per_ms_idx: std::collections::BTreeMap<u64, usize> =
                                    std::collections::BTreeMap::new();
                                for ent in &parsed.entries {
                                    if !ent.level.is_error()
                                        || ent.pid != inst.pid
                                        || ent.ts_ms < query_since
                                        || ent.ts_ms >= query_until
                                    {
                                        continue;
                                    }
                                    let occ = *per_ms_idx.entry(ent.ts_ms).and_modify(|c| *c += 1).or_insert(0);
                                    let key = (ent.ts_ms, ent.pid, occ, redact_tag(&ent.tag));
                                    if !seen_hilog.insert(key) {
                                        continue;
                                    }
                                    let mut buf = buffer.lock().unwrap();
                                    let mono = buf.started_mono.elapsed().as_millis() as u64;
                                    let candidate =
                                        candidate_only || backwards || ent.ts_ms < start_exact_ms;
                                    buf.push(
                                        EvidenceItem {
                                            seq: 0,
                                            step: None,
                                            source: "hilog".into(),
                                            action: None,
                                            outcome: None,
                                            value: None,
                                            detail: Some(json!({
                                                "pid": inst.pid,
                                                "level": if ent.level == hilog::LogLevel::Fatal { "F" } else { "E" },
                                                "tag": redact_tag(&ent.tag),
                                            })),
                                            host_mono_ms: mono,
                                            source_ts_ms: Some(ent.ts_ms),
                                            source_clock: Some("device_epoch_ms".into()),
                                            candidate,
                                            post_hoc: false,
                                        },
                                        true,
                                    );
                                }
                            }
                        }
                    }
                    if seen_hilog.len() > MAX_LIVE_EVENTS {
                        while seen_hilog.len() > MAX_LIVE_EVENTS {
                            seen_hilog.pop_first();
                        }
                        buffer.lock().unwrap().add_gap("hilog", "dedup_window_exceeded");
                    }
                    if backwards {
                        buffer.lock().unwrap().add_gap("clock", "clock_went_backwards");
                    } else {
                        last_device_ms = Some(now_dev_ms);
                    }
                }
            }
        }

        if let Some(ws) = web_session.as_mut() {
            ws.drain_pending();
            ws.probe_build_and_bridge();
            let mut buf = buffer.lock().unwrap();
            let mono = buf.started_mono.elapsed().as_millis() as u64;
            for g in &ws.gaps {
                buf.add_gap(&g.source, &g.reason);
            }
            if ws.state.nav_seq > last_nav_seq {
                last_nav_seq = ws.state.nav_seq;
                let paused = ws.state.paused_reason.clone();
                buf.push(
                    EvidenceItem {
                        seq: 0,
                        step: None,
                        source: "web.page".into(),
                        action: Some("navigated".into()),
                        outcome: None,
                        value: Some(json!(last_nav_seq)),
                        detail: Some(json!({"paused_reason": paused})),
                        host_mono_ms: mono,
                        source_ts_ms: None,
                        source_clock: Some("host_monotonic".into()),
                        candidate: false,
                        post_hoc: false,
                    },
                    paused.is_some(),
                );
            }
            for exc in ws.state.exceptions.drain(..) {
                buf.push(
                    EvidenceItem {
                        seq: 0,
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
                    },
                    true,
                );
            }
            for req in ws.state.finalize_requests() {
                if req.category == "pending" {
                    continue;
                }
                let rkey = (req.nav_seq, req.request_id.clone(), req.category.clone());
                if !seen_web_reqs.insert(rkey) {
                    continue;
                }
                let is_dev = req.category != "http_ok";
                buf.push(
                    EvidenceItem {
                        seq: 0,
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
                    },
                    is_dev,
                );
            }
            while seen_web_bridge < ws.state.bridge_events.len() {
                let bev = &ws.state.bridge_events[seen_web_bridge];
                seen_web_bridge += 1;
                buf.push(
                    EvidenceItem {
                        seq: 0,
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
                    },
                    !bev.ok,
                );
            }
            if ws.state.trim_live_history(MAX_LIVE_EVENTS, &mut seen_web_reqs) {
                buf.add_gap("web", "live_history_evicted");
            }
            seen_web_bridge = ws.state.bridge_events.len();
        }

        for _ in 0..(POLL_INTERVAL_MS / 20).max(1) {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    drop(web_session);
    let mut buf = buffer.lock().unwrap();
    buf.active = false;
    if buf.stop_reason.is_none() {
        buf.stop_reason = Some("stopped_by_caller".into());
    }
}

fn stop_with_reason(
    buffer: &Arc<Mutex<LiveBuffer>>,
    reason: &str,
    gap: Option<(&str, &str)>,
) {
    if let Ok(mut buf) = buffer.lock() {
        buf.active = false;
        buf.stop_reason = Some(reason.to_string());
        if let Some((src, r)) = gap {
            buf.add_gap(src, r);
        }
    }
}

fn generate_run_id(owner: &str) -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = crate::lease::now_ms();
    let pid = u64::from(std::process::id());
    let mut mix = t ^ (pid.rotate_left(17)) ^ (seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    for b in owner.as_bytes() {
        mix = (mix ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("r-{mix:016x}")
}

// ---- D3：同条件只读复测比对 ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComparisonReport {
    pub verdict: String,
    pub summary: String,
    pub baseline_run: String,
    pub current_run: String,
    pub baseline_verdict: Verdict,
    pub current_verdict: Verdict,
    pub expected_build_changes: Vec<Value>,
    pub environment_changes: Vec<Value>,
    pub unknown_dimensions: Vec<String>,
    pub control_device_gap: &'static str,
}

pub fn compare_diagnostic_runs(
    baseline_run: &str,
    base: &DiagnosticsReport,
    current_run: &str,
    curr: &DiagnosticsReport,
) -> ComparisonReport {
    let mut env_changes = Vec::new();
    let mut build_changes = Vec::new();
    let mut unknowns = Vec::new();

    let mut check_env = |name: &str, a: Value, b: Value| {
        if a.is_null() && b.is_null() {
            unknowns.push(name.to_string());
        } else if a != b {
            env_changes.push(json!({
                "dimension": name,
                "baseline": a,
                "current": b,
            }));
        }
    };

    check_env("device_alias", json!(base.env.device_alias), json!(curr.env.device_alias));
    check_env("bundle", json!(base.env.bundle), json!(curr.env.bundle));
    check_env("system_version", json!(base.env.system_version), json!(curr.env.system_version));
    check_env("screen", json!(base.env.screen), json!(curr.env.screen));
    check_env("window_bundle", json!(base.env.window_bundle), json!(curr.env.window_bundle));
    check_env("orientation", json!(base.env.orientation), json!(curr.env.orientation));
    check_env("font_scale", json!(base.env.font_scale), json!(curr.env.font_scale));
    check_env(
        "keyboard_visible",
        json!(base.env.keyboard_visible),
        json!(curr.env.keyboard_visible),
    );
    check_env("flow_digest", json!(base.env.flow_digest), json!(curr.env.flow_digest));
    check_env("fixture", json!(base.fixture), json!(curr.fixture));
    check_env("initial_value", json!(base.env.initial_value), json!(curr.env.initial_value));
    check_env("step_range", json!(base.env.step_range), json!(curr.env.step_range));
    if !(base.expected.is_none() && curr.expected.is_none()) && base.expected != curr.expected {
        env_changes.push(json!({
            "dimension": "expected_assertion",
            "baseline": base.expected,
            "current": curr.expected,
        }));
    }

    // 构建来源核对：原生 build_source（如 HAP hash）或自有 H5 的 observed_build
    let base_web_build = base
        .web
        .as_ref()
        .and_then(|w| w.get("observed_build"))
        .filter(|v| !v.is_null())
        .cloned();
    let curr_web_build = curr
        .web
        .as_ref()
        .and_then(|w| w.get("observed_build"))
        .filter(|v| !v.is_null())
        .cloned();

    let base_build = base
        .env
        .build_source
        .as_ref()
        .map(|s| json!(s))
        .or(base_web_build);
    let curr_build = curr
        .env
        .build_source
        .as_ref()
        .map(|s| json!(s))
        .or(curr_web_build);

    match (&base_build, &curr_build) {
        (Some(a), Some(b)) => {
            if a != b {
                build_changes.push(json!({
                    "dimension": "build_source",
                    "baseline": a,
                    "current": b,
                }));
            }
        }
        _ => {
            unknowns.push("build_source".into());
        }
    }
    if base.env.app_version_name != curr.env.app_version_name
        || base.env.app_version_code != curr.env.app_version_code
    {
        build_changes.push(json!({
            "dimension": "app_version",
            "baseline": [base.env.app_version_name, base.env.app_version_code],
            "current": [curr.env.app_version_name, curr.env.app_version_code],
        }));
    }

    let critical_evidence_complete = curr.verdict == Verdict::Pass
        && (curr.expected.is_none() || (curr.actual.is_some() && curr.actual == curr.expected))
        && !curr.evidence.is_empty();

    let (verdict, summary) = if !env_changes.is_empty() {
        (
            "incomparable",
            "不可比较：两次运行的设备、系统、视口、初始状态或脚本范围发生变化。".to_string(),
        )
    } else if unknowns.iter().any(|u| u == "build_source") {
        (
            "insufficient_evidence",
            "证据不足：缺少可核实的构建来源标识，不能仅凭版本号确认构建差异。".to_string(),
        )
    } else if base.verdict != Verdict::Fail {
        (
            "insufficient_evidence",
            "证据不足：基线运行未复现确定故障。".to_string(),
        )
    } else if curr.verdict == Verdict::Fail {
        ("still_failing", "问题仍在：同条件复测仍触发故障。".to_string())
    } else if !critical_evidence_complete {
        (
            "insufficient_evidence",
            "证据不足：复测缺少完整的独立读回证据。".to_string(),
        )
    } else {
        (
            "local_case_passed",
            "本机该用例通过（缺对照设备，不能外推所有机型）。".to_string(),
        )
    };

    ComparisonReport {
        verdict: verdict.into(),
        summary,
        baseline_run: baseline_run.to_string(),
        current_run: current_run.to_string(),
        baseline_verdict: base.verdict,
        current_verdict: curr.verdict,
        expected_build_changes: build_changes,
        environment_changes: env_changes,
        unknown_dimensions: unknowns,
        control_device_gap: "missing_control_device",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnose::WatchValueKind;

    fn sample_case() -> DiagnoseCase {
        DiagnoseCase {
            version: 1,
            bundle: "com.example.app".into(),
            fixture: Some("f1".into()),
            watch: vec![crate::diagnose::WatchSpec {
                step: 1,
                element_kind: "Text".into(),
                label_prefix: "数量 ".into(),
                value: WatchValueKind::Integer,
            }],
            web: None,
        }
    }

    #[test]
    fn cursor_read_is_idempotent_non_consuming_and_reports_flood_eviction() {
        let mut buf = LiveBuffer::new(
            "r-test".into(),
            "o1".into(),
            "s1".into(),
            &sample_case(),
            "live_poll".into(),
            json!({}),
            Instant::now(),
        );
        for v in [10, 20, 30] {
            buf.push(
                EvidenceItem {
                    seq: 0,
                    step: None,
                    source: "layout".into(),
                    action: None,
                    outcome: None,
                    value: Some(json!(v)),
                    detail: None,
                    host_mono_ms: 1,
                    source_ts_ms: None,
                    source_clock: None,
                    candidate: false,
                    post_hoc: false,
                },
                v == 20,
            );
        }
        // D1: 首次 3 条，原游标重读相同，续读 0 条，新增 1 条只返回 1 条
        let first = buf.read_since(0, 20);
        assert_eq!(first["events"].as_array().unwrap().len(), 3);
        assert_eq!(first["next_seq"], 3);
        let reread = buf.read_since(0, 20);
        assert_eq!(first["events"], reread["events"]);
        let empty = buf.read_since(3, 20);
        assert_eq!(empty["events"].as_array().unwrap().len(), 0);
        assert_eq!(empty["next_seq"], 3); // 空读不推进

        buf.push(
            EvidenceItem {
                seq: 0,
                step: None,
                source: "layout".into(),
                action: None,
                outcome: None,
                value: Some(json!(40)),
                detail: None,
                host_mono_ms: 2,
                source_ts_ms: None,
                source_clock: None,
                candidate: false,
                post_hoc: false,
            },
            false,
        );
        let inc = buf.read_since(3, 20);
        assert_eq!(inc["events"].as_array().unwrap().len(), 1);
        assert_eq!(inc["next_seq"], 4);

        // 截断时游标只推进至实际返回的最后一条
        let page1 = buf.read_since(0, 2);
        assert_eq!(page1["events"].as_array().unwrap().len(), 2);
        assert_eq!(page1["next_seq"], 2);
        assert_eq!(page1["has_more"], true);

        // 事件洪峰超过 512 条：不静默丢失，报告 dropped 与 expired_range，保留首个偏差
        for i in 0..600 {
            buf.push(
                EvidenceItem {
                    seq: 0,
                    step: None,
                    source: "hilog".into(),
                    action: None,
                    outcome: None,
                    value: Some(json!(i)),
                    detail: None,
                    host_mono_ms: 3,
                    source_ts_ms: None,
                    source_clock: None,
                    candidate: false,
                    post_hoc: false,
                },
                false,
            );
        }
        assert_eq!(buf.items.len(), MAX_LIVE_EVENTS);
        assert!(buf.dropped_events > 0);
        let stale = buf.read_since(4, 5);
        assert!(stale.get("expired_range").is_some());
        assert_eq!(stale["first_deviation_seq"], 2);
        assert_eq!(buf.get_by_seq(2)["found"], true);
    }
}

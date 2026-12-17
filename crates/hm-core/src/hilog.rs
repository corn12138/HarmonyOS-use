//! hilog 与 faultlog 采集、纯解析、范围过滤与脱敏输出。

use crate::driver::shell_quote;
use crate::error::HmError;
use crate::hdc::Hdc;
use crate::redact::{redact_tag, redact_text};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_LIMIT: usize = 30;
const MAX_LIMIT: usize = 500;
const MAX_CONTINUATION_LINES: usize = 24;
const MAX_FAULT_ENUM: usize = 64;
const MAX_FAULT_INSPECT: usize = 8;
const MAX_FAULT_READ_BYTES: usize = 16_384;
const MAX_FAULT_STACK_LINES: usize = 200;
const MAX_EPOCH_MS: u64 = 9_999_999_999_999;

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Device,
    Pid,
    Instance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogScope {
    pub kind: ScopeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
    pub limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Ok,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStatus {
    pub state: SourceState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unverified_count: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped_budget: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_sample: Option<String>,
}

impl SourceStatus {
    pub fn ok() -> Self {
        Self {
            state: SourceState::Ok,
            reason: None,
            unverified_count: 0,
            skipped_budget: 0,
            format_sample: None,
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            state: SourceState::Unavailable,
            reason: Some(reason.into()),
            unverified_count: 0,
            skipped_budget: 0,
            format_sample: None,
        }
    }

    fn mark_partial(&mut self, reason: &str) {
        if self.state == SourceState::Ok {
            self.state = SourceState::Partial;
            self.reason = Some(reason.to_string());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSources {
    pub hilog: SourceStatus,
    pub faultlog: SourceStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogReport {
    pub scope: LogScope,
    pub sources: LogSources,
    pub matched_errors: usize,
    pub truncated: bool,
    pub errors: Vec<String>,
    pub fault_files: Vec<String>,
    pub fault_stack: Vec<String>,
}

impl LogReport {
    pub fn is_clean(&self) -> bool {
        self.sources.hilog.state == SourceState::Ok
            && self.sources.faultlog.state == SourceState::Ok
            && self.matched_errors == 0
            && self.fault_files.is_empty()
    }

    pub fn all_unavailable(&self) -> bool {
        self.sources.hilog.state == SourceState::Unavailable
            && self.sources.faultlog.state == SourceState::Unavailable
    }

    pub fn compact(&self) -> String {
        if self.is_clean() {
            return "已检查范围内未发现错误".to_string();
        }
        let mut lines: Vec<String> = Vec::new();
        if self.matched_errors == 0 && self.fault_files.is_empty() {
            lines.push("已检查可用范围未见错误，但部分日志来源受限：".into());
        } else {
            if self.matched_errors > 0 {
                if self.errors.is_empty() && self.truncated {
                    lines.push(format!(
                        "hilog 匹配错误 {} 条（limit={}，展示已截断）。",
                        self.matched_errors, self.scope.limit
                    ));
                } else if self.truncated {
                    lines.push(format!(
                        "hilog 匹配错误 {} 条（展示最近 {} 条，其余已截断）：",
                        self.matched_errors,
                        self.errors.len()
                    ));
                } else {
                    lines.push(format!("hilog 错误 {} 条（最近在前）：", self.errors.len()));
                }
                for e in &self.errors {
                    for sub in e.lines() {
                        lines.push(format!("  {sub}"));
                    }
                }
            }
            if !self.fault_files.is_empty() {
                lines.push(format!("发现崩溃文件：{}", self.fault_files.join(", ")));
                for l in self.fault_stack.iter().take(40) {
                    lines.push(format!("  {l}"));
                }
            }
        }
        for (name, status) in [("hilog", &self.sources.hilog), ("faultlog", &self.sources.faultlog)]
        {
            if status.state != SourceState::Ok {
                let state = match status.state {
                    SourceState::Ok => "ok",
                    SourceState::Partial => "partial",
                    SourceState::Unavailable => "unavailable",
                };
                let reason = status.reason.as_deref().unwrap_or("unknown");
                lines.push(format!("{name} 状态={state}（{reason}）"));
            }
        }
        lines.join("\n")
    }
}

#[derive(Debug, Clone)]
pub struct LogQuery {
    pub pid: Option<u32>,
    pub instance_id: Option<String>,
    pub expected_bundle: Option<String>,
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    pub limit: usize,
    pub extra_secrets: Vec<String>,
}

impl Default for LogQuery {
    fn default() -> Self {
        Self {
            pid: None,
            instance_id: None,
            expected_bundle: None,
            since_ms: None,
            until_ms: None,
            limit: DEFAULT_LIMIT,
            extra_secrets: Vec::new(),
        }
    }
}

impl LogQuery {
    pub fn with_limit(limit: usize) -> Self {
        Self {
            limit: limit.min(MAX_LIMIT),
            ..Self::default()
        }
    }

    pub fn validate(&self) -> Result<(), HmError> {
        if let Some(pid) = self.pid {
            if pid == 0 || pid > i32::MAX as u32 {
                return Err(HmError::invalid_action("pid 必须为正整数。", ""));
            }
        }
        if let Some(s) = self.since_ms {
            if s > MAX_EPOCH_MS {
                return Err(HmError::invalid_action("since_ms 超出有效 Unix 毫秒范围。", ""));
            }
        }
        if let Some(u) = self.until_ms {
            if u > MAX_EPOCH_MS {
                return Err(HmError::invalid_action("until_ms 超出有效 Unix 毫秒范围。", ""));
            }
        }
        if let (Some(s), Some(u)) = (self.since_ms, self.until_ms) {
            if s >= u {
                return Err(HmError::invalid_action(
                    "时间区间必须满足 since_ms < until_ms（左闭右开且非空）。",
                    "",
                ));
            }
        }
        if self.limit > MAX_LIMIT {
            return Err(HmError::invalid_action(
                format!("limit 不能超过 {MAX_LIMIT}。"),
                "",
            ));
        }
        Ok(())
    }

    pub fn from_cli(
        pid: Option<&str>,
        since_ms: Option<&str>,
        until_ms: Option<&str>,
        limit: Option<&str>,
    ) -> Result<Self, HmError> {
        let parse_pos_u32 = |raw: &str, name: &str| -> Result<u32, HmError> {
            let v = raw
                .parse::<i64>()
                .map_err(|_| HmError::invalid_action(format!("{name} 必须为正整数。"), ""))?;
            if v <= 0 || v > i64::from(i32::MAX) {
                return Err(HmError::invalid_action(format!("{name} 必须为正整数。"), ""));
            }
            Ok(v as u32)
        };
        let parse_u64 = |raw: &str, name: &str| -> Result<u64, HmError> {
            let v = raw
                .parse::<i128>()
                .map_err(|_| HmError::invalid_action(format!("{name} 必须为非负整数毫秒。"), ""))?;
            if v < 0 || v > i128::from(MAX_EPOCH_MS) {
                return Err(HmError::invalid_action(
                    format!("{name} 超出有效 Unix 毫秒范围。"),
                    "",
                ));
            }
            Ok(v as u64)
        };
        let limit = match limit {
            Some(raw) => {
                let v = raw
                    .parse::<i64>()
                    .map_err(|_| HmError::invalid_action("limit 必须为非负整数。", ""))?;
                if v < 0 || (v as usize) > MAX_LIMIT {
                    return Err(HmError::invalid_action(
                        format!("limit 必须为 0 至 {MAX_LIMIT} 的整数。"),
                        "",
                    ));
                }
                v as usize
            }
            None => DEFAULT_LIMIT,
        };
        let q = Self {
            pid: pid.map(|s| parse_pos_u32(s, "pid")).transpose()?,
            since_ms: since_ms.map(|s| parse_u64(s, "since_ms")).transpose()?,
            until_ms: until_ms.map(|s| parse_u64(s, "until_ms")).transpose()?,
            limit,
            ..Self::default()
        };
        q.validate()?;
        Ok(q)
    }

    pub fn from_json(args: &Value) -> Result<Self, HmError> {
        let obj = args
            .as_object()
            .ok_or_else(|| HmError::invalid_action("日志查询参数必须是 JSON 对象。", ""))?;
        for k in obj.keys() {
            if !matches!(k.as_str(), "pid" | "since_ms" | "until_ms" | "limit") {
                return Err(HmError::invalid_action(format!("未知参数 \"{k}\"。"), ""));
            }
        }
        let get_u64 = |key: &str| -> Result<Option<u64>, HmError> {
            let Some(v) = obj.get(key) else { return Ok(None) };
            if v.is_null() {
                return Ok(None);
            }
            let n = v.as_u64().ok_or_else(|| {
                HmError::invalid_action(format!("{key} 必须为非负整数。"), "")
            })?;
            Ok(Some(n))
        };
        let pid = match get_u64("pid")? {
            Some(n) if n >= 1 && n <= i32::MAX as u64 => Some(n as u32),
            Some(_) => return Err(HmError::invalid_action("pid 必须为正整数。", "")),
            None => None,
        };
        let limit = match get_u64("limit")? {
            Some(n) if (n as usize) <= MAX_LIMIT => n as usize,
            Some(_) => {
                return Err(HmError::invalid_action(
                    format!("limit 必须为 0 至 {MAX_LIMIT} 的整数。"),
                    "",
                ))
            }
            None => DEFAULT_LIMIT,
        };
        let q = Self {
            pid,
            since_ms: get_u64("since_ms")?,
            until_ms: get_u64("until_ms")?,
            limit,
            ..Self::default()
        };
        q.validate()?;
        Ok(q)
    }

    pub fn scope(&self) -> LogScope {
        let kind = if self.instance_id.is_some() && self.pid.is_some() {
            ScopeKind::Instance
        } else if self.pid.is_some() {
            ScopeKind::Pid
        } else {
            ScopeKind::Device
        };
        LogScope {
            kind,
            pid: self.pid,
            instance_id: if kind == ScopeKind::Instance {
                self.instance_id.clone()
            } else {
                None
            },
            since_ms: self.since_ms,
            until_ms: self.until_ms,
            limit: self.limit,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Verbose,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl LogLevel {
    fn parse(tok: &str) -> Option<Self> {
        match tok {
            "V" => Some(Self::Verbose),
            "D" => Some(Self::Debug),
            "I" => Some(Self::Info),
            "W" => Some(Self::Warn),
            "E" => Some(Self::Error),
            "F" => Some(Self::Fatal),
            _ => None,
        }
    }

    fn as_char(self) -> char {
        match self {
            Self::Verbose => 'V',
            Self::Debug => 'D',
            Self::Info => 'I',
            Self::Warn => 'W',
            Self::Error => 'E',
            Self::Fatal => 'F',
        }
    }

    pub fn is_error(self) -> bool {
        matches!(self, Self::Error | Self::Fatal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEntry {
    pub seq: usize,
    pub ts_ms: u64,
    pub ts_display: String,
    pub pid: u32,
    pub tid: u32,
    pub level: LogLevel,
    pub tag: String,
    pub message: String,
    pub continuations: Vec<String>,
    pub continuation_truncated: bool,
}

impl ParsedEntry {
    pub fn render_redacted(&self, extra_secrets: &[String]) -> String {
        let safe_tag = redact_tag(&self.tag);
        let safe_msg = redact_text(&self.message, extra_secrets);
        let mut out = format!(
            "{} {} {} {} {}: {}",
            self.ts_display,
            self.pid,
            self.tid,
            self.level.as_char(),
            safe_tag,
            safe_msg
        );
        for cont in &self.continuations {
            out.push('\n');
            out.push_str(&redact_text(cont, extra_secrets));
        }
        if self.continuation_truncated {
            out.push_str("\n  ...<truncated>");
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct ParsedHilog {
    pub entries: Vec<ParsedEntry>,
    pub status: SourceStatus,
}

/// 兼容旧入口：设备级默认查询。
pub fn collect(hdc: &Hdc, target: Option<&str>, errors_limit: usize) -> Result<LogReport, HmError> {
    collect_with_query(hdc, target, &LogQuery::with_limit(errors_limit))
}

/// 部署阶段尚未核实目标进程实例时，只返回范围、计数与缺口，不附带未归属的原文。
pub fn collect_for_unverified_app(hdc: &Hdc, target: Option<&str>) -> LogReport {
    let mut report = match collect_with_query(hdc, target, &LogQuery::with_limit(0)) {
        Ok(r) => r,
        Err(_) => LogReport {
            scope: LogQuery::with_limit(0).scope(),
            sources: LogSources {
                hilog: SourceStatus::unavailable("command_failed"),
                faultlog: SourceStatus::unavailable("command_failed"),
            },
            matched_errors: 0,
            truncated: false,
            errors: Vec::new(),
            fault_files: Vec::new(),
            fault_stack: Vec::new(),
        },
    };
    report.errors.clear();
    report.fault_files.clear();
    report.fault_stack.clear();
    if report.sources.hilog.state == SourceState::Ok {
        report.sources.hilog.state = SourceState::Partial;
        report.sources.hilog.reason = Some("instance_unverified".into());
    }
    if report.sources.faultlog.state == SourceState::Ok {
        report.sources.faultlog.state = SourceState::Partial;
        report.sources.faultlog.reason = Some("instance_unverified".into());
    }
    report
}

pub fn collect_with_query(
    hdc: &Hdc,
    target: Option<&str>,
    query: &LogQuery,
) -> Result<LogReport, HmError> {
    query.validate()?;
    let parsed_hilog = fetch_and_parse_hilog(hdc, target, query.pid);
    let (matched_errors, hilog_truncated, errors) = filter_hilog_entries(&parsed_hilog.entries, query);
    let (fault_status, fault_files, fault_stack, fault_truncated) =
        collect_faultlog(hdc, target, query);

    Ok(LogReport {
        scope: query.scope(),
        sources: LogSources {
            hilog: parsed_hilog.status,
            faultlog: fault_status,
        },
        matched_errors,
        truncated: hilog_truncated || fault_truncated,
        errors,
        fault_files,
        fault_stack,
    })
}

fn fetch_and_parse_hilog(hdc: &Hdc, target: Option<&str>, pid: Option<u32>) -> ParsedHilog {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(p) = pid {
        candidates.push(format!("hilog -x -v epoch -P {p}"));
    }
    candidates.push("hilog -x -v epoch".into());
    candidates.push("hilog -x".into());

    let mut last_reason = String::from("command_failed");
    for (idx, cmd) in candidates.iter().enumerate() {
        match hdc.shell(target, cmd) {
            Ok(raw) => {
                if idx + 1 < candidates.len() && is_unsupported_flag_output(&raw) {
                    continue;
                }
                return parse_hilog(&raw);
            }
            Err(e) => {
                let lower = e.detail.to_ascii_lowercase();
                if idx + 1 < candidates.len()
                    && (lower.contains("invalid option")
                        || lower.contains("unknown option")
                        || lower.contains("unrecognized option")
                        || lower.contains("usage:"))
                {
                    continue;
                }
                last_reason = classify_shell_error(&e.detail);
                break;
            }
        }
    }
    ParsedHilog {
        entries: Vec::new(),
        status: SourceStatus::unavailable(last_reason),
    }
}

fn is_unsupported_flag_output(raw: &str) -> bool {
    let first = raw.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_ascii_lowercase();
    first.contains("invalid option")
        || first.contains("unknown option")
        || first.contains("unrecognized option")
        || first.starts_with("usage:")
}

fn classify_shell_error(detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("operation not permitted")
        || lower.contains("access denied")
    {
        "permission_denied".into()
    } else if lower.contains("offline") || lower.contains("disconnected") {
        "disconnected".into()
    } else {
        "command_failed".into()
    }
}

fn is_shell_error_banner(line: &str) -> Option<&'static str> {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    let denied = lower.contains("permission denied")
        || lower.contains("operation not permitted")
        || lower.contains("access denied");
    if denied
        && (lower.starts_with("hilog")
            || lower.starts_with("ls:")
            || lower.starts_with("sh:")
            || lower.starts_with("[fail]")
            || lower.starts_with("[error]")
            || !trimmed.contains('/'))
    {
        return Some("permission_denied");
    }
    if lower.starts_with("[fail]")
        || lower.starts_with("[error]")
        || lower.starts_with("hilog: ")
        || lower.starts_with("can't connect")
        || lower.starts_with("socket failed")
    {
        return Some("command_failed");
    }
    None
}

enum ActiveState {
    None,
    Accepted(usize),
    Excluded,
}

type BlockEntry = (u64, u32, u32, char, String, String);

pub fn parse_hilog(raw: &str) -> ParsedHilog {
    let mut entries: Vec<ParsedEntry> = Vec::new();
    let mut status = SourceStatus::ok();
    let mut active = ActiveState::None;
    let mut saw_any_content = false;
    let mut banner_reason: Option<&'static str> = None;
    let mut current_block: Vec<BlockEntry> = Vec::new();
    let mut prev_blocks: Vec<Vec<BlockEntry>> = Vec::new();

    let flush_block = |entries: &mut Vec<ParsedEntry>,
                       current: &mut Vec<BlockEntry>,
                       prev: &mut Vec<Vec<BlockEntry>>| {
        if current.is_empty() {
            return;
        }
        if prev.iter().any(|b| b == current) {
            let drop_n = current.len();
            let new_len = entries.len().saturating_sub(drop_n);
            entries.truncate(new_len);
        } else {
            prev.push(current.clone());
        }
        current.clear();
    };

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if line.trim_start().starts_with("--------- beginning of ") {
            flush_block(&mut entries, &mut current_block, &mut prev_blocks);
            active = ActiveState::None;
            continue;
        }
        if let Some(reason) = is_shell_error_banner(line) {
            banner_reason = Some(reason);
            active = ActiveState::Excluded;
            continue;
        }
        saw_any_content = true;

        match parse_header_line(line) {
            HeaderMatch::Calibrated { ts_ms, ts_display, pid, tid, level, tag, message } => {
                let seq = entries.len();
                current_block.push((
                    ts_ms,
                    pid,
                    tid,
                    level.as_char(),
                    tag.clone(),
                    message.clone(),
                ));
                entries.push(ParsedEntry {
                    seq,
                    ts_ms,
                    ts_display,
                    pid,
                    tid,
                    level,
                    tag,
                    message,
                    continuations: Vec::new(),
                    continuation_truncated: false,
                });
                active = ActiveState::Accepted(seq);
            }
            HeaderMatch::Uncalibrated { sample } => {
                status.unverified_count += 1;
                if status.format_sample.is_none() {
                    status.format_sample = Some(sample.into());
                }
                status.mark_partial("uncalibrated_timestamp");
                active = ActiveState::Excluded;
            }
            HeaderMatch::NotHeader => match active {
                ActiveState::Accepted(idx) => {
                    if let Some(ent) = entries.get_mut(idx) {
                        if ent.continuations.len() < MAX_CONTINUATION_LINES {
                            ent.continuations.push(line.to_string());
                        } else {
                            ent.continuation_truncated = true;
                        }
                    }
                }
                ActiveState::Excluded => {}
                ActiveState::None => {
                    status.unverified_count += 1;
                    status.mark_partial("unattributed_line");
                }
            },
        }
    }
    flush_block(&mut entries, &mut current_block, &mut prev_blocks);

    if let Some(reason) = banner_reason {
        if entries.is_empty() && !saw_any_content {
            status = SourceStatus::unavailable(reason);
        } else {
            status.mark_partial(reason);
        }
    }
    ParsedHilog { entries, status }
}

pub fn filter_hilog_entries(
    entries: &[ParsedEntry],
    query: &LogQuery,
) -> (usize, bool, Vec<String>) {
    let mut matched: Vec<&ParsedEntry> = entries
        .iter()
        .filter(|e| {
            e.level.is_error()
                && query.pid.is_none_or(|p| e.pid == p)
                && query.since_ms.is_none_or(|s| e.ts_ms >= s)
                && query.until_ms.is_none_or(|u| e.ts_ms < u)
        })
        .collect();

    matched.sort_by(|a, b| b.ts_ms.cmp(&a.ts_ms).then_with(|| b.seq.cmp(&a.seq)));
    let total = matched.len();
    let any_cont_trunc = matched
        .iter()
        .take(query.limit)
        .any(|e| e.continuation_truncated);
    let truncated = total > query.limit || any_cont_trunc;
    let rendered = matched
        .into_iter()
        .take(query.limit)
        .map(|e| e.render_redacted(&query.extra_secrets))
        .collect();
    (total, truncated, rendered)
}

enum HeaderMatch {
    Calibrated {
        ts_ms: u64,
        ts_display: String,
        pid: u32,
        tid: u32,
        level: LogLevel,
        tag: String,
        message: String,
    },
    Uncalibrated {
        sample: &'static str,
    },
    NotHeader,
}

fn parse_header_line(line: &str) -> HeaderMatch {
    let trimmed = line.trim_start();
    if trimmed.len() < line.len() {
        // 缩进行优先归入上一条记录的堆栈或跨行正文。
        return HeaderMatch::NotHeader;
    }
    let mut parts = line.splitn(6, char::is_whitespace);
    let Some(t0) = parts.next().filter(|s| !s.is_empty()) else {
        return HeaderMatch::NotHeader;
    };

    // 格式 1：epoch（如 `1800000000.022 2222 2223 E A01/MyApp: msg`）
    if let Some(ts_ms) = parse_epoch_token(t0) {
        let toks = next_non_empty_tokens(&line[t0.len()..], 4);
        if toks.len() == 4 {
            if let (Ok(pid), Ok(tid), Some(level)) = (
                toks[0].0.parse::<u32>(),
                toks[1].0.parse::<u32>(),
                LogLevel::parse(toks[2].0),
            ) {
                if pid > 0 {
                    let rest = &line[t0.len() + toks[3].1..];
                    let (tag, message) = split_tag_and_message(rest);
                    return HeaderMatch::Calibrated {
                        ts_ms,
                        ts_display: t0.to_string(),
                        pid,
                        tid,
                        level,
                        tag,
                        message,
                    };
                }
            }
        }
    }

    // 格式 2 / 3：日期墙钟（`YYYY-MM-DD HH:MM:SS.mmm [+ZZZZ] PID TID L TAG: msg` 或 `MM-DD HH:MM:SS.mmm ...`）
    let toks = next_non_empty_tokens(line, 7);
    if toks.len() >= 5 && is_date_token(toks[0].0) && is_time_token(toks[1].0) {
        // 带显式时区：`YYYY-MM-DD HH:MM:SS.mmm +0800 PID TID L TAG...`
        if toks.len() >= 6 && toks[0].0.len() >= 10 {
            if let Some(offset_ms) = parse_tz_offset_ms(toks[2].0) {
                if let (Some(utc_naive_ms), Ok(pid), Ok(tid), Some(level)) = (
                    parse_ymd_hms_ms(toks[0].0, toks[1].0),
                    toks[3].0.parse::<u32>(),
                    toks[4].0.parse::<u32>(),
                    LogLevel::parse(toks[5].0),
                ) {
                    let ts_ms_i = utc_naive_ms - offset_ms;
                    if pid > 0 && ts_ms_i >= 0 {
                        let rest_idx = toks.get(6).map(|t| t.1).unwrap_or(line.len());
                        let (tag, message) = split_tag_and_message(&line[rest_idx..]);
                        return HeaderMatch::Calibrated {
                            ts_ms: ts_ms_i as u64,
                            ts_display: format!("{} {} {}", toks[0].0, toks[1].0, toks[2].0),
                            pid,
                            tid,
                            level,
                            tag,
                            message,
                        };
                    }
                }
            }
        }
        // 缺年份或时区的旧墙钟格式
        if let (Ok(pid), Ok(_tid), Some(_level)) = (
            toks[2].0.parse::<u32>(),
            toks[3].0.parse::<u32>(),
            LogLevel::parse(toks[4].0),
        ) {
            if pid > 0 {
                let sample = if toks[0].0.len() <= 5 {
                    "MM-DD HH:MM:SS.mmm PID TID L TAG"
                } else {
                    "YYYY-MM-DD HH:MM:SS.mmm PID TID L TAG (no_tz)"
                };
                return HeaderMatch::Uncalibrated { sample };
            }
        }
    }

    HeaderMatch::NotHeader
}

fn next_non_empty_tokens(s: &str, max: usize) -> Vec<(&str, usize)> {
    let mut out = Vec::with_capacity(max);
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && out.len() < max {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        out.push((&s[start..i], start));
    }
    out
}

fn split_tag_and_message(rest: &str) -> (String, String) {
    let rest = rest.trim_start();
    if let Some((left, right)) = rest.split_once(':') {
        if !left.is_empty() && !left.contains(char::is_whitespace) {
            return (left.to_string(), right.trim_start().to_string());
        }
    }
    let mut sp = rest.splitn(2, char::is_whitespace);
    let tag = sp.next().unwrap_or("<unknown>").trim_end_matches(':').to_string();
    let msg = sp.next().unwrap_or("").trim_start().to_string();
    (tag, msg)
}

pub fn parse_epoch_token(tok: &str) -> Option<u64> {
    if let Some((sec_s, frac_s)) = tok.split_once('.') {
        if !(9..=10).contains(&sec_s.len())
            || frac_s.is_empty()
            || frac_s.len() > 9
            || !sec_s.bytes().all(|b| b.is_ascii_digit())
            || !frac_s.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let sec = sec_s.parse::<u64>().ok()?;
        let mut ms_buf = [b'0'; 3];
        for (i, b) in frac_s.bytes().take(3).enumerate() {
            ms_buf[i] = b;
        }
        let ms = std::str::from_utf8(&ms_buf).ok()?.parse::<u64>().ok()?;
        sec.checked_mul(1000)?.checked_add(ms).filter(|&v| v <= MAX_EPOCH_MS)
    } else {
        if !tok.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        match tok.len() {
            9..=10 => tok.parse::<u64>().ok()?.checked_mul(1000),
            12..=13 => tok.parse::<u64>().ok().filter(|&v| v <= MAX_EPOCH_MS),
            _ => None,
        }
    }
}

fn is_date_token(tok: &str) -> bool {
    let parts: Vec<&str> = tok.split('-').collect();
    match parts.as_slice() {
        [m, d] => m.len() == 2 && d.len() == 2 && m.bytes().chain(d.bytes()).all(|b| b.is_ascii_digit()),
        [y, m, d] => {
            y.len() == 4
                && m.len() == 2
                && d.len() == 2
                && y.bytes().chain(m.bytes()).chain(d.bytes()).all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

fn is_time_token(tok: &str) -> bool {
    let main = tok.split('.').next().unwrap_or("");
    let parts: Vec<&str> = main.split(':').collect();
    parts.len() == 3
        && parts.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_tz_offset_ms(tok: &str) -> Option<i64> {
    if tok == "Z" || tok == "UTC" {
        return Some(0);
    }
    let sign = match tok.as_bytes().first()? {
        b'+' => 1_i64,
        b'-' => -1_i64,
        _ => return None,
    };
    let rest = &tok[1..];
    let (hh, mm) = if let Some((h, m)) = rest.split_once(':') {
        (h, m)
    } else if rest.len() == 4 {
        (&rest[..2], &rest[2..])
    } else {
        return None;
    };
    let h = hh.parse::<i64>().ok()?;
    let m = mm.parse::<i64>().ok()?;
    if h > 14 || m >= 60 {
        return None;
    }
    Some(sign * (h * 3600 + m * 60) * 1000)
}

fn parse_ymd_hms_ms(date: &str, time: &str) -> Option<i64> {
    let mut dp = date.split('-');
    let y = dp.next()?.parse::<i64>().ok()?;
    let mo = dp.next()?.parse::<u32>().ok()?;
    let d = dp.next()?.parse::<u32>().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let (hms, frac) = match time.split_once('.') {
        Some((a, b)) => (a, b),
        None => (time, "0"),
    };
    let mut tp = hms.split(':');
    let hh = tp.next()?.parse::<i64>().ok()?;
    let mi = tp.next()?.parse::<i64>().ok()?;
    let ss = tp.next()?.parse::<i64>().ok()?;
    if hh >= 24 || mi >= 60 || ss >= 60 {
        return None;
    }
    let mut ms_buf = [b'0'; 3];
    for (i, b) in frac.bytes().take(3).enumerate() {
        if !b.is_ascii_digit() {
            return None;
        }
        ms_buf[i] = b;
    }
    let ms = std::str::from_utf8(&ms_buf).ok()?.parse::<i64>().ok()?;
    let days = days_from_civil(y, mo, d);
    Some(days * 86_400_000 + (hh * 3600 + mi * 60 + ss) * 1000 + ms)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

// ---- Faultlog ----

struct ParsedFault {
    pid: Option<u32>,
    ts_ms: Option<u64>,
    process_name: Option<String>,
    valid_structure: bool,
    lines: Vec<String>,
    truncated: bool,
}

fn is_safe_fault_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn collect_faultlog(
    hdc: &Hdc,
    target: Option<&str>,
    query: &LogQuery,
) -> (SourceStatus, Vec<String>, Vec<String>, bool) {
    let ls_out = match hdc.shell(target, "ls -1t /data/log/faultlog/temp") {
        Ok(out) => out,
        Err(e) => {
            return (
                SourceStatus::unavailable(classify_shell_error(&e.detail)),
                Vec::new(),
                Vec::new(),
                false,
            )
        }
    };

    let mut status = SourceStatus::ok();
    let mut candidates: Vec<String> = Vec::new();
    let mut saw_error_banner: Option<&'static str> = None;

    for raw in ls_out.lines() {
        let line = raw.trim();
        if line.is_empty() || line == "." || line == ".." {
            continue;
        }
        if let Some(reason) = is_shell_error_banner(line) {
            saw_error_banner = Some(reason);
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.contains("no such file") || lower.contains("cannot access") || lower.starts_with("ls:") {
            saw_error_banner = Some("command_failed");
            continue;
        }
        if !is_safe_fault_filename(line) {
            status.unverified_count += 1;
            status.mark_partial("invalid_entry_name");
            continue;
        }
        if candidates.len() < MAX_FAULT_ENUM {
            candidates.push(line.to_string());
        } else {
            status.skipped_budget += 1;
            status.mark_partial("enumeration_budget_exceeded");
        }
    }

    if let Some(reason) = saw_error_banner {
        if candidates.is_empty() {
            return (SourceStatus::unavailable(reason), Vec::new(), Vec::new(), false);
        }
        status.mark_partial(reason);
    }

    if candidates.len() > MAX_FAULT_INSPECT {
        status.skipped_budget += candidates.len() - MAX_FAULT_INSPECT;
        status.mark_partial("inspection_budget_exceeded");
        candidates.truncate(MAX_FAULT_INSPECT);
    }

    let mut matched_files: Vec<String> = Vec::new();
    let mut latest_stack: Vec<String> = Vec::new();
    let mut any_truncated = false;

    for name in candidates {
        let remote = format!("/data/log/faultlog/temp/{name}");
        let cmd = format!("head -c {MAX_FAULT_READ_BYTES} {}", shell_quote(&remote));
        let raw = match hdc.shell(target, &cmd) {
            Ok(s) => s,
            Err(_) => {
                status.unverified_count += 1;
                status.mark_partial("unreadable_fault_file");
                continue;
            }
        };
        if raw.lines().next().and_then(is_shell_error_banner).is_some()
            || raw.trim_start().starts_with("head:")
        {
            status.unverified_count += 1;
            status.mark_partial("unreadable_fault_file");
            continue;
        }
        let fault = parse_fault_record(&raw);
        if !fault.valid_structure {
            status.unverified_count += 1;
            status.mark_partial("corrupt_fault_file");
            continue;
        }
        if let Some(req_pid) = query.pid {
            match fault.pid {
                Some(fp) if fp == req_pid => {}
                Some(_) => continue,
                None => {
                    status.unverified_count += 1;
                    status.mark_partial("unverified_fault_pid");
                    continue;
                }
            }
        }
        if let Some(bundle) = &query.expected_bundle {
            match fault.process_name.as_deref() {
                Some(proc_name)
                    if proc_name == bundle
                        || proc_name
                            .strip_prefix(bundle.as_str())
                            .is_some_and(|s| s.starts_with(':')) => {}
                Some(_) => continue,
                None => {
                    status.unverified_count += 1;
                    status.mark_partial("unverified_fault_process");
                    continue;
                }
            }
        }
        if query.since_ms.is_some() || query.until_ms.is_some() {
            let Some(ts) = fault.ts_ms else {
                status.unverified_count += 1;
                status.mark_partial("unverified_fault_timestamp");
                continue;
            };
            if query.since_ms.is_some_and(|s| ts < s) || query.until_ms.is_some_and(|u| ts >= u) {
                continue;
            }
        }

        matched_files.push(redact_text(&name, &query.extra_secrets));
        if latest_stack.is_empty() {
            any_truncated = fault.truncated;
            if query.limit > 0 {
                latest_stack = fault
                    .lines
                    .into_iter()
                    .map(|l| redact_text(&l, &query.extra_secrets))
                    .collect();
            } else {
                any_truncated = true;
            }
        }
    }

    (status, matched_files, latest_stack, any_truncated)
}

fn parse_fault_record(raw: &str) -> ParsedFault {
    let mut pid: Option<u32> = None;
    let mut ts_ms: Option<u64> = None;
    let mut process_name: Option<String> = None;
    let mut has_marker = false;
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = raw.len() >= MAX_FAULT_READ_BYTES;

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "pid" => {
                    pid = val.parse::<u32>().ok().filter(|&p| p > 0);
                    has_marker = true;
                }
                "timestamp" => {
                    ts_ms = parse_fault_timestamp(val);
                    has_marker = true;
                }
                "process name" | "module name" => {
                    if !val.is_empty() {
                        process_name = Some(val.to_string());
                        has_marker = true;
                    }
                }
                "reason" | "fault thread info" => {
                    has_marker = true;
                }
                _ => {}
            }
        } else if trimmed.starts_with("#00 ") || trimmed.starts_with("Generated by HiviewDFX") {
            has_marker = true;
        }
        if lines.len() < MAX_FAULT_STACK_LINES {
            lines.push(line.to_string());
        } else {
            truncated = true;
        }
    }

    ParsedFault {
        valid_structure: has_marker && (pid.is_some() || ts_ms.is_some()),
        pid,
        ts_ms,
        process_name,
        lines,
        truncated,
    }
}

fn parse_fault_timestamp(val: &str) -> Option<u64> {
    let trimmed = val.trim();
    if let Some(ep) = parse_epoch_token(trimmed) {
        return Some(ep);
    }
    // ISO 8601 如 `2026-12-15T10:04:00.022Z` 或 `2026-12-15 10:04:00.022 +0800`
    if let Some((d, rest)) = trimmed.split_once('T') {
        let tz_pos = rest.find(['Z', '+', '-'])?;
        let time = &rest[..tz_pos];
        let tz = &rest[tz_pos..];
        let offset = parse_tz_offset_ms(tz)?;
        let naive = parse_ymd_hms_ms(d, time)?;
        return u64::try_from(naive - offset).ok();
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() == 3 {
        let offset = parse_tz_offset_ms(parts[2])?;
        let naive = parse_ymd_hms_ms(parts[0], parts[1])?;
        return u64::try_from(naive - offset).ok();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_by_pid_half_open_window_and_severity_before_limit() {
        let raw = "\
1799999999.999 2222 2223 E A01/MyApp: previous-release
1800000000.022 2222 2223 E A01/MyApp: actual-app-error
1800000000.040 3333 3334 E A01/Other: unrelated-app-failure
1800000000.050 2222 2223 I A01/MyApp: errorCount=0
1800000001.000 2222 2223 F A01/MyApp: outside-end";
        let parsed = parse_hilog(raw);
        assert_eq!(parsed.status.state, SourceState::Ok);
        let q = LogQuery {
            pid: Some(2222),
            since_ms: Some(1_800_000_000_000),
            until_ms: Some(1_800_000_001_000),
            limit: 2,
            ..Default::default()
        };
        let (matched, truncated, errors) = filter_hilog_entries(&parsed.entries, &q);
        assert_eq!(matched, 1);
        assert!(!truncated);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("actual-app-error"));
    }

    #[test]
    fn preserves_same_ms_events_and_excludes_uncalibrated_or_orphan_lines() {
        let raw = "\
orphan-before-header
12-08 10:04:00.000 2222 2223 E A01/App: yearless
    at should_not_attach_to_anything
1800000000.100 2222 2223 E A01/App: first
1800000000.100 2222 2223 E A01/App: second";
        let parsed = parse_hilog(raw);
        assert_eq!(parsed.status.state, SourceState::Partial);
        assert_eq!(parsed.status.unverified_count, 2);
        let (matched, _, errors) = filter_hilog_entries(&parsed.entries, &LogQuery::default());
        assert_eq!(matched, 2);
        assert!(errors[0].contains("second") && errors[1].contains("first"));
        assert!(!errors.join("\n").contains("should_not_attach"));
    }
}

//! Flow 报告从运行事件重建，兼容只留下 events.jsonl 的旧版本。

use crate::error::{FailureKind, HmError};
use crate::flow::FlowStore;
use crate::lease::LeaseManager;
use serde_json::{json, Value};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn runs_dir(id: &str) -> Result<PathBuf, HmError> {
    let key = id.replace(['/', '\\'], "__");
    if key.is_empty() || key == "." || key == ".." {
        return Err(HmError::invalid_action("无效的 flow ID。", ""));
    }
    Ok(LeaseManager::home_dir()?.join("flow-runs").join(key))
}

impl FlowStore {
    pub fn latest_report(&self, flow: &str) -> Result<Value, HmError> {
        self.report(flow, None, None)
    }

    pub fn report(
        &self,
        flow: &str,
        run: Option<&str>,
        compare_to: Option<&str>,
    ) -> Result<Value, HmError> {
        let id = if Path::new(flow).is_file() {
            self.load(flow)?.0
        } else {
            flow.trim_end_matches(".json").into()
        };
        let base_dir = runs_dir(&id)?;
        reject_symlink_if_exists(&base_dir)?;
        let missing = || {
            HmError::new(
                FailureKind::InvalidAction,
                format!("{id} 没有运行记录。"),
                "先执行 hmos flow run。",
                "",
            )
        };
        let run_dir = match run {
            Some(run_id) => resolve_safe_run_dir(&base_dir, run_id)?,
            None => {
                let entries = match std::fs::read_dir(&base_dir) {
                    Ok(list) => list,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
                    Err(e) => return Err(HmError::from_io(e)),
                };
                entries
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink()))
                    .map(|e| e.path())
                    .filter(|p| is_regular_non_symlink(&p.join("events.jsonl")))
                    .max()
                    .ok_or_else(missing)?
            }
        };

        let (mut out, curr_complete, curr_diag) = load_single_run_report(&id, &run_dir)?;
        if (run.is_some() || compare_to.is_some()) && !curr_complete {
            return Err(HmError::invalid_action(
                "所选运行记录不完整（缺少 flow_end），拒绝用于指定查询或复测比对。",
                "",
            ));
        }

        if let Some(base_id) = compare_to {
            let base_run_dir = resolve_safe_run_dir(&base_dir, base_id)?;
            let (_base_val, base_complete, base_diag_opt) =
                load_single_run_report(&id, &base_run_dir)?;
            if !base_complete {
                return Err(HmError::invalid_action(
                    "compare_to 基线运行记录不完整（缺少 flow_end）。",
                    "",
                ));
            }
            let curr_diag = curr_diag.ok_or_else(|| {
                HmError::invalid_action(
                    "当前运行缺少已校验的 diagnostics.json，无法执行诊断比对。",
                    "使用 --diagnose 运行本轮与基线 Flow 后再比对。",
                )
            })?;
            let base_diag = base_diag_opt.ok_or_else(|| {
                HmError::invalid_action(
                    "compare_to 基线运行缺少已校验的 diagnostics.json，无法执行诊断比对。",
                    "使用 --diagnose 运行基线 Flow 后再比对。",
                )
            })?;
            let curr_name = run_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let base_name = base_run_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let cmp = crate::live_diag::compare_diagnostic_runs(
                base_name,
                &base_diag,
                curr_name,
                &curr_diag,
            );
            out["comparison"] = json!(cmp);
        }

        Ok(out)
    }

    /// 仅在显式调用 update 时联系配置的上游。普通目录只重新索引。
    pub fn update(&self) -> Result<Value, HmError> {
        let repo = std::env::var("HMOS_USE_FLOWS_REPO").ok().filter(|s| !s.is_empty());
        let action = if self.dir.join(".git").exists() {
            let status = Command::new("git")
                .current_dir(&self.dir)
                .args(["status", "--porcelain"])
                .output()
                .map_err(HmError::from_io)?;
            if !status.status.success() || !status.stdout.is_empty() {
                return Err(HmError::new(
                    FailureKind::InvalidAction,
                    "Flow 仓库有本地改动或无法读取状态。",
                    "保存本地改动后再更新。",
                    "",
                ));
            }
            git_ok(Command::new("git").current_dir(&self.dir).args(["pull", "--ff-only"]))?;
            "updated"
        } else if let Some(repo) = repo.as_deref().filter(|_| !self.dir.exists()) {
            let parent =
                self.dir.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            std::fs::create_dir_all(parent).map_err(HmError::from_io)?;
            let staging = tempfile::tempdir_in(parent).map_err(HmError::from_io)?;
            let checkout = staging.path().join("flows");
            git_ok(Command::new("git").args(["clone", "--", repo]).arg(&checkout))?;
            std::fs::rename(checkout, &self.dir).map_err(HmError::from_io)?;
            "cloned"
        } else {
            "indexed"
        };
        let flows = self.list(None, None);
        Ok(
            json!({"action":action,"count":flows.len(),"invalid":flows.iter().filter(|f| f.invalid.is_some()).count()}),
        )
    }
}

fn reject_symlink_if_exists(path: &Path) -> Result<(), HmError> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(HmError::invalid_action(
                "拒绝访问包含符号链接的运行目录或文件。",
                "",
            ));
        }
    }
    Ok(())
}

fn is_regular_non_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn resolve_safe_run_dir(base_dir: &Path, run_id: &str) -> Result<PathBuf, HmError> {
    if run_id.is_empty()
        || run_id == "."
        || run_id == ".."
        || run_id.contains('/')
        || run_id.contains('\\')
        || !run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(HmError::invalid_action(
            format!("非法的运行编号 \"{run_id}\"（禁止跨目录字符）。"),
            "",
        ));
    }
    let dir = base_dir.join(run_id);
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            HmError::invalid_action(format!("找不到运行记录 \"{run_id}\"。"), "")
        } else {
            HmError::from_io(e)
        }
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(HmError::invalid_action(
            format!("运行记录 \"{run_id}\" 不是普通目录（拒绝符号链接）。"),
            "",
        ));
    }
    let events_path = dir.join("events.jsonl");
    if !is_regular_non_symlink(&events_path) {
        return Err(HmError::invalid_action(
            format!("运行记录 \"{run_id}\" 缺少合法的 events.jsonl。"),
            "",
        ));
    }
    let diag_path = dir.join("diagnostics.json");
    reject_symlink_if_exists(&diag_path)?;
    Ok(dir)
}

fn load_single_run_report(
    id: &str,
    run: &Path,
) -> Result<(Value, bool, Option<crate::diagnose::DiagnosticsReport>), HmError> {
    let events_path = run.join("events.jsonl");
    reject_symlink_if_exists(&events_path)?;
    let file = std::fs::File::open(&events_path).map_err(HmError::from_io)?;
    let mut last_step = Value::Null;
    let mut end = Value::Null;
    let mut failed = vec![];
    let mut events = std::io::BufReader::new(file).lines().peekable();
    while let Some(line) = events.next() {
        let line = line.map_err(HmError::from_io)?;
        let event: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) if events.peek().is_none() => break,
            Err(e) => return Err(HmError::from_json(e)),
        };
        match event["event"].as_str() {
            Some("step_end") => {
                last_step = event["step"].clone();
                if event["ok"] == false {
                    failed.push(event);
                }
            }
            Some("flow_end") => end = event,
            _ => {}
        }
    }
    let complete = !end.is_null();
    let diag_path = run.join("diagnostics.json");
    reject_symlink_if_exists(&diag_path)?;
    let (diagnostics_val, parsed_diag, diagnostics_error) = if !complete {
        (Value::Null, None, diag_path.exists().then(|| json!("incomplete_run")))
    } else if diag_path.exists() {
        match crate::diagnose::load_verified_diagnostics(run, id) {
            Some(d) => (json!(d), Some(d), None),
            None => (Value::Null, None, Some(json!("corrupt_or_mismatched_diagnostics"))),
        }
    } else {
        (Value::Null, None, None)
    };
    let mut out = json!({
        "flow": id,
        "run_dir": run,
        "complete": complete,
        "ok": end["ok"],
        "last_step": last_step,
        "failed_step": end["failed_step"],
        "retry_safe": end["retry_safe"],
        "attempted_actions": end.get("attempted_actions").cloned().unwrap_or(Value::Null),
        "applied_actions": end["applied_actions"],
        "elapsed_ms": end["t_ms"],
        "failed_events": failed,
    });
    if !diagnostics_val.is_null() {
        out["diagnostics"] = diagnostics_val;
    }
    if let Some(err) = diagnostics_error {
        out["diagnostics_error"] = err;
    }
    Ok((out, complete, parsed_diag))
}

fn git_ok(cmd: &mut Command) -> Result<(), HmError> {
    let result = cmd.env("GIT_TERMINAL_PROMPT", "0").output().map_err(HmError::from_io)?;
    if result.status.success() {
        return Ok(());
    }
    Err(HmError::new(
        FailureKind::Io,
        "Flow 仓库同步失败。",
        "检查 Git 上游、网络与快进条件后重试。",
        result.status.to_string(),
    ))
}

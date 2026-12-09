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
        let id = if Path::new(flow).is_file() {
            self.load(flow)?.0
        } else {
            flow.trim_end_matches(".json").into()
        };
        let missing = || {
            HmError::new(
                FailureKind::InvalidAction,
                format!("{id} 没有运行记录。"),
                "先执行 hmos flow run。",
                "",
            )
        };
        let entries = match std::fs::read_dir(runs_dir(&id)?) {
            Ok(list) => list,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing()),
            Err(e) => return Err(HmError::from_io(e)),
        };
        let run = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.join("events.jsonl").is_file())
            .max()
            .ok_or_else(missing)?;
        let file = std::fs::File::open(run.join("events.jsonl")).map_err(HmError::from_io)?;
        let mut last_step = Value::Null;
        let mut end = Value::Null;
        let mut failed = vec![];
        let mut events = std::io::BufReader::new(file).lines().peekable();
        while let Some(line) = events.next() {
            let line = line.map_err(HmError::from_io)?;
            let event: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) if events.peek().is_none() => break, // 运行中可能只写出了末行的一部分。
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
        Ok(json!({"flow":id, "run_dir":run, "complete":!end.is_null(), "ok":end["ok"],
            "last_step":last_step, "failed_step":end["failed_step"], "retry_safe":end["retry_safe"],
            "applied_actions":end["applied_actions"], "elapsed_ms":end["t_ms"], "failed_events":failed}))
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

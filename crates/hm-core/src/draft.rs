//! Flow 草稿录制：把某个 owner 成功执行的步骤记下来，导出为可直接校验的 v1 flow。
//!
//! 录制默认关闭，只有 `flow draft --reset` 建出草稿文件后才开始记录：草稿里存着录制时输入的原文，
//! 不应该在用户没要求时就落盘。

use crate::batch::Replay;
use crate::error::HmError;
use crate::flow::{utc_iso, validate, Flow, InputSpec, Risk};
use crate::lease::{now_ms, LeaseManager};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// 超过上限时丢弃最早的步骤，避免忘了停的录制无限增长。
pub const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftEntry {
    pub ts_ms: u64,
    pub step: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftLog {
    pub owner: String,
    pub started_ms: u64,
    pub entries: Vec<DraftEntry>,
    /// 因超过上限被丢弃的步骤数。
    #[serde(default)]
    pub dropped: usize,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub name: String,
    /// true：录制时输入的文本原样写进 type 步；false：改成 input 引用，回放时再传值。
    pub keep_text: bool,
}

fn safe(owner: &str) -> String {
    owner.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

impl DraftLog {
    fn path(owner: &str) -> Result<PathBuf, HmError> {
        let dir = LeaseManager::home_dir()?.join("drafts");
        std::fs::create_dir_all(&dir).map_err(HmError::from_io)?;
        Ok(dir.join(format!("{}.json", safe(owner))))
    }

    pub fn new(owner: &str) -> DraftLog {
        DraftLog { owner: owner.into(), started_ms: now_ms(), entries: vec![], dropped: 0 }
    }

    /// 正在录制时返回草稿；没开始录制返回 None。
    pub fn active(owner: &str) -> Option<DraftLog> {
        let raw = std::fs::read(Self::path(owner).ok()?).ok()?;
        serde_json::from_slice::<DraftLog>(&raw).ok().filter(|d| d.owner == owner)
    }

    /// 清空并（重新）开始录制。
    pub fn start(owner: &str) -> Result<DraftLog, HmError> {
        let d = DraftLog::new(owner);
        d.save()?;
        Ok(d)
    }

    /// 停止录制并删除草稿文件。
    pub fn stop(owner: &str) -> Result<bool, HmError> {
        let p = Self::path(owner)?;
        if !p.exists() {
            return Ok(false);
        }
        std::fs::remove_file(p).map_err(HmError::from_io)?;
        Ok(true)
    }

    pub fn save(&self) -> Result<(), HmError> {
        let p = Self::path(&self.owner)?;
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self).map_err(HmError::from_json)?).map_err(HmError::from_io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // 草稿可能含录制时输入的原文。
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &p).map_err(HmError::from_io)
    }

    pub fn record<'a>(&mut self, replays: impl IntoIterator<Item = &'a Replay>) {
        let ts = now_ms();
        for r in replays {
            self.entries.push(DraftEntry {
                ts_ms: ts,
                step: r.step.clone(),
                typed: r.typed.clone(),
                fragile: r.fragile.map(str::to_string),
                app: r.app.clone(),
            });
        }
        if self.entries.len() > MAX_ENTRIES {
            let excess = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..excess);
            self.dropped += excess;
        }
    }

    /// 正在录制时追加并落盘；没在录制则什么都不做。录制失败不影响动作本身。
    pub fn record_if_active<'a>(owner: &str, replays: impl IntoIterator<Item = &'a Replay>) {
        if let Some(mut d) = Self::active(owner) {
            d.record(replays);
            let _ = d.save();
        }
    }

    /// 导出为 v1 flow，并附上需要人工复查的提示。导出结果一定能通过 `validate`。
    pub fn to_flow(&self, opts: &ExportOptions) -> Result<(Flow, Vec<String>), HmError> {
        if self.entries.is_empty() {
            return Err(HmError::new(
                crate::error::FailureKind::InvalidAction,
                "草稿为空：录制开始后还没有成功执行过步骤。",
                format!("用 `hmos --owner {} act ...`（或 tap/text/key）执行步骤后再导出。", self.owner),
                String::new(),
            ));
        }
        let mut warnings = Vec::new();
        if self.dropped > 0 {
            warnings.push(format!("录制超过 {MAX_ENTRIES} 步，最早的 {} 步已丢弃", self.dropped));
        }
        let mut inputs = BTreeMap::new();
        let mut steps = Vec::with_capacity(self.entries.len());
        let total = self.entries.len();
        for (i, e) in self.entries.iter().enumerate() {
            let n = i + 1;
            let mut step = e.step.clone();
            let kind = step.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
            if kind == "type" {
                let text = e.typed.clone().unwrap_or_default();
                if opts.keep_text {
                    step.insert("text".into(), text.into());
                } else {
                    let name = format!("text{}", inputs.len() + 1);
                    inputs.insert(
                        name.clone(),
                        InputSpec { description: format!("第 {n} 步输入的文本（录制时 {} 个字符）", text.chars().count()), secret: false },
                    );
                    step.insert("input".into(), name.into());
                }
            }
            if let Some(why) = &e.fragile {
                step.insert("note".into(), format!("复查：{why}").into());
                warnings.push(format!("第 {n} 步（{kind}）：{why}"));
            }
            // 会切换界面的动作后面紧跟另一个定位动作，回放时很可能还没加载完。
            let next_kind = self.entries.get(i + 1).and_then(|x| x.step.get("kind")).and_then(Value::as_str);
            if matches!(kind.as_str(), "tap" | "launch_app" | "back") && n < total && next_kind != Some("wait_for") {
                warnings.push(format!("第 {n} 步（{kind}）后没有 wait_for，回放时下一步可能在界面切换前执行"));
            }
            steps.push(Value::Object(step));
        }
        let app = self
            .entries
            .iter()
            .find_map(|e| (e.step.get("kind").and_then(Value::as_str) == Some("launch_app")).then(|| e.app.clone()).flatten())
            .or_else(|| self.entries.iter().find_map(|e| e.app.clone()));
        let flow = Flow {
            version: 1,
            name: opts.name.clone(),
            description: format!("由 {} 于 {} 开始录制", self.owner, utc_iso(self.started_ms)),
            app,
            category: None,
            risk: Risk::Navigation,
            locale: None,
            tags: vec![],
            inputs,
            example_inputs: BTreeMap::new(),
            verified_on: vec![],
            steps,
        };
        validate(&flow).map_err(|e| {
            HmError::invalid_action(format!("导出的草稿未通过校验（录制逻辑缺陷）：{}", e.headline), e.detail)
        })?;
        Ok((flow, warnings))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn replay(step: Value, typed: Option<&str>, fragile: Option<&'static str>, app: Option<&str>) -> Replay {
        Replay {
            step: step.as_object().unwrap().clone(),
            typed: typed.map(str::to_string),
            fragile,
            app: app.map(str::to_string),
        }
    }

    fn sample() -> DraftLog {
        let mut d = DraftLog::new("rec");
        d.record(&[
            replay(json!({"kind":"launch_app","app":"com.ex","ability":"EntryAbility"}), None, None, Some("com.ex")),
            replay(json!({"kind":"wait_for","expect":{"app":"com.ex"},"timeout_ms":5000}), None, None, Some("com.ex")),
            replay(json!({"kind":"type","label":"请输入用户名","element_kind":"TextInput"}), Some("ann"), None, Some("com.ex")),
            replay(json!({"kind":"tap","x":0.5,"y":0.9}), None, Some("元素没有唯一 label，已转为坐标"), Some("com.ex")),
            replay(json!({"kind":"back"}), None, None, None),
        ]);
        d
    }

    #[test]
    fn export_uses_inputs_by_default_and_validates() {
        let (flow, warnings) = sample().to_flow(&ExportOptions { name: "登录".into(), keep_text: false }).unwrap();
        assert_eq!(flow.app.as_deref(), Some("com.ex"));
        assert_eq!(flow.steps[2]["input"], "text1");
        assert!(flow.steps[2].get("text").is_none());
        assert!(!serde_json::to_string(&flow).unwrap().contains("ann"), "默认不导出输入原文");
        assert!(flow.steps[3]["note"].as_str().unwrap().contains("坐标"));
        assert!(warnings.iter().any(|w| w.contains("第 4 步") && w.contains("wait_for")));
        assert!(warnings.iter().any(|w| w.contains("第 4 步") && w.contains("坐标")));
        assert!(!warnings.iter().any(|w| w.starts_with("第 1 步")), "launch_app 后已有 wait_for");
    }

    #[test]
    fn keep_text_inlines_and_declares_no_inputs() {
        let (flow, _) = sample().to_flow(&ExportOptions { name: "x".into(), keep_text: true }).unwrap();
        assert_eq!(flow.steps[2]["text"], "ann");
        assert!(flow.inputs.is_empty());
    }

    #[test]
    fn empty_draft_explains_how_to_start() {
        let e = DraftLog::new("rec").to_flow(&ExportOptions { name: "x".into(), keep_text: false }).unwrap_err();
        assert!(e.next_step.contains("--owner rec"));
    }

    #[test]
    fn caps_entries_and_counts_dropped() {
        let mut d = DraftLog::new("rec");
        let r = replay(json!({"kind":"back"}), None, None, None);
        d.record(std::iter::repeat(&r).take(MAX_ENTRIES + 3));
        assert_eq!(d.entries.len(), MAX_ENTRIES);
        assert_eq!(d.dropped, 3);
    }
}

//! 会话状态：快照登记 + poka-yoke（tap 必须绑定快照，漂移即拒绝）+ 租约守卫。

use crate::driver::UiDriver;
use crate::error::{FailureKind, HmError};
use crate::hdc::Hdc;
use crate::lease::LeaseManager;
use crate::outcome::{ActionResult, Observation};
use crate::uitest::Element;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub id: String,
    pub elements: Vec<Element>,
}

pub struct Session {
    pub owner: String,
    pub target: Option<String>,
    /// 每个会话最多保留的快照数（旧的自动过期）。
    pub max_snapshots: usize,
    snapshots: BTreeMap<String, Snapshot>,
    seq: u64,
}

impl Session {
    pub fn new(owner: &str, target: Option<&str>) -> Session {
        Session {
            owner: owner.to_string(),
            target: target.map(str::to_string),
            max_snapshots: 5,
            snapshots: BTreeMap::new(),
            seq: 0,
        }
    }

    /// 读屏并登记快照，返回快照 ID。
    pub fn snapshot(&mut self, hdc: &Hdc) -> Result<String, HmError> {
        let els = UiDriver::new(hdc, self.target.as_deref()).elements()?;
        Ok(self.register(els))
    }

    pub fn get(&self, id: &str) -> Option<&Snapshot> {
        self.snapshots.get(id)
    }

    /// 供外部（MCP/CLI）在无前置快照时做增量观测。
    pub fn observe_public(&mut self, hdc: &Hdc, old: &[Element]) -> Observation {
        self.observe(hdc, old)
    }

    /// 紧凑元素清单（省上下文 Token）。
    pub fn compact(snapshot: &Snapshot) -> String {
        snapshot
            .elements
            .iter()
            .map(Element::compact_line)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn register(&mut self, els: Vec<Element>) -> String {
        self.seq += 1;
        let id = format!("s{}", self.seq);
        self.snapshots.insert(id.clone(), Snapshot { id: id.clone(), elements: els });
        while self.snapshots.len() > self.max_snapshots {
            match self.snapshots.keys().next().cloned() {
                Some(k) => {
                    self.snapshots.remove(&k);
                }
                None => break,
            }
        }
        id
    }

    /// 活跃租约被他人持有时拒绝（LeaseHeld）；过期租约与本会话不受影响。
    fn guard_lease(&self, hdc: &Hdc) -> Result<(), HmError> {
        let target = self.target.clone().unwrap_or_else(|| "default".to_string());
        let Ok(mgr) = LeaseManager::new() else {
            return Ok(());
        };
        if let Some(lease) = mgr.read(&target) {
            if !lease.expired() && lease.owner != self.owner {
                let remaining = lease.expires_at_ms.saturating_sub(now_ms());
                return Err(HmError::lease_held(&lease.owner, remaining));
            }
        }
        Ok(())
    }

    /// 防呆 tap：必须绑定快照 ID；漂移即拒绝，不做任何注入。
    pub fn tap(&mut self, hdc: &Hdc, snapshot_id: &str, element_id: &str) -> ActionResult {
        // 先取出 owned 数据，避免借用跨入后续可变操作。
        let el = {
            let Some(snap) = self.snapshots.get(snapshot_id) else {
                return ActionResult::rejected(
                    "tap",
                    "引用的快照不存在或已过期，动作未执行。",
                    serde_json::json!({
                        "error": "snapshot_unknown",
                        "snapshot": snapshot_id,
                        "next_step": "执行 `hmos elements` 获取最新快照。"
                    }),
                );
            };
            let Some(el) = snap.elements.iter().find(|e| e.id == element_id) else {
                return ActionResult::rejected(
                    "tap",
                    format!("快照 {snapshot_id} 中不存在元素 {element_id}，动作未执行。"),
                    serde_json::json!({
                        "error": "element_missing",
                        "next_step": "重新 `hmos elements` 获取最新快照后重试。"
                    }),
                );
            };
            el.clone()
        };
        if let Err(e) = self.guard_lease(hdc) {
            return ActionResult::rejected("tap", e.headline.clone(), e.to_json());
        }

        // 漂移检测：重新读屏，确认锚点元素仍存在才执行。
        let driver = UiDriver::new(hdc, self.target.as_deref());
        let fresh = match driver.elements() {
            Ok(els) => els,
            Err(e) => return ActionResult::unknown("tap", &e),
        };
        let Some(anchor) = find_anchor(&fresh, &el) else {
            return ActionResult::rejected(
                "tap",
                "界面已漂移：目标元素在最新布局中不存在，动作未执行。",
                serde_json::json!({
                    "error": "ui_drifted",
                    "snapshot_used": snapshot_id,
                    "next_step": "重新执行 `hmos elements` 获取新快照与元素 ID。"
                }),
            );
        };
        let (x, y) = anchor.center();
        if let Err(e) = driver.click(x, y) {
            // 注入发起后失败：结果不确定，绝不重放。
            return ActionResult::unknown("tap", &HmError::outcome_unknown(e.detail));
        }
        let observation = self.observe(hdc, &fresh);
        ActionResult::applied(
            "tap",
            format!("已点击 {} [{}]，界面已更新。", el.id, el.class),
            observation,
        )
    }

    /// 输入文本：同样绑定快照与元素。
    pub fn type_text(
        &mut self,
        hdc: &Hdc,
        snapshot_id: &str,
        element_id: &str,
        text: &str,
    ) -> ActionResult {
        let (old_elements, el) = {
            let Some(snap) = self.snapshots.get(snapshot_id) else {
                return ActionResult::rejected(
                    "text",
                    "引用的快照不存在或已过期，动作未执行。",
                    serde_json::json!({ "error": "snapshot_unknown" }),
                );
            };
            let Some(el) = snap.elements.iter().find(|e| e.id == element_id) else {
                return ActionResult::rejected(
                    "text",
                    format!("快照 {snapshot_id} 中不存在元素 {element_id}。"),
                    serde_json::json!({ "error": "element_missing" }),
                );
            };
            (snap.elements.clone(), el.clone())
        };
        if let Err(e) = self.guard_lease(hdc) {
            return ActionResult::rejected("text", e.headline.clone(), e.to_json());
        }
        let driver = UiDriver::new(hdc, self.target.as_deref());
        let fresh = match driver.elements() {
            Ok(els) => els,
            Err(e) => return ActionResult::unknown("text", &e),
        };
        let Some(anchor) = find_anchor(&fresh, &el) else {
            return ActionResult::rejected(
                "text",
                "界面已漂移：目标输入框在最新布局中不存在，未注入文本。",
                serde_json::json!({ "error": "ui_drifted" }),
            );
        };
        let (x, y) = anchor.center();
        if let Err(e) = driver.input_text(x, y, text) {
            return ActionResult::unknown("text", &HmError::outcome_unknown(e.detail));
        }
        let observation = self.observe(hdc, &old_elements);
        ActionResult::applied("text", "文本已注入。", observation)
    }

    /// 动作后增量观测：记录新增/消失的元素（按 class+text 语义键）并登记新快照。
    fn observe(&mut self, hdc: &Hdc, old: &[Element]) -> Observation {
        let driver = UiDriver::new(hdc, self.target.as_deref());
        let Ok(els) = driver.elements() else {
            return Observation {
                snapshot: String::new(),
                element_count: 0,
                added: vec![],
                removed: vec![],
                elements: vec![],
            };
        };
        let new_keys: Vec<String> = els.iter().map(anchor_key).collect();
        let old_keys: Vec<String> = old.iter().map(anchor_key).collect();
        let added: Vec<String> = new_keys
            .iter()
            .filter(|k| !old_keys.contains(k))
            .cloned()
            .collect();
        let removed: Vec<String> = old_keys
            .iter()
            .filter(|k| !new_keys.contains(k))
            .cloned()
            .collect();
        let snapshot = self.register(els.clone());
        Observation {
            snapshot,
            element_count: els.len(),
            added,
            removed,
            elements: els,
        }
    }
}

fn anchor_key(e: &Element) -> String {
    format!("{}|{}", e.class, e.text)
}

/// 在最新布局中寻找与目标元素同锚点（class+text）的元素。
fn find_anchor<'a>(els: &'a [Element], target: &Element) -> Option<&'a Element> {
    els.iter()
        .find(|e| e.class == target.class && e.text == target.text)
}

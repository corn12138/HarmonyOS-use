//! 会话状态：快照登记 + 增量观测 + 租约守卫。
//!
//! CLI 每条命令是独立进程，快照必须落盘，否则 `hmos tap e3` 只能对「当下」重新读屏取 ID，
//! Agent 看到的 e3 和实际点到的 e3 可能根本不是同一个元素。

use crate::device::Device;
use crate::error::HmError;
use crate::lease::{now_ms, LeaseManager};
use crate::outcome::Observation;
use crate::uitest::{Element, Layout};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    #[serde(default)]
    pub bundle: Option<String>,
    pub elements: Vec<Element>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Session {
    pub owner: String,
    pub target: Option<String>,
    /// 每个会话最多保留的快照数（旧的自动过期）。
    pub max_snapshots: usize,
    snapshots: BTreeMap<u64, Snapshot>,
    seq: u64,
    /// 单测里关掉，避免读到宿主机上真实的租约文件。
    #[serde(skip, default = "yes")]
    pub lease_guard: bool,
}

fn yes() -> bool {
    true
}

impl Session {
    pub fn new(owner: &str, target: Option<&str>) -> Session {
        Session {
            owner: owner.to_string(),
            target: target.map(str::to_string),
            max_snapshots: 5,
            snapshots: BTreeMap::new(),
            seq: 0,
            lease_guard: true,
        }
    }

    fn state_path(owner: &str, target: Option<&str>) -> Option<PathBuf> {
        let dir = LeaseManager::home_dir().ok()?;
        let safe = |s: &str| -> String {
            s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
        };
        Some(dir.join(format!("session-{}-{}.json", safe(owner), safe(target.unwrap_or("default")))))
    }

    /// 读取该 owner+target 上次落盘的会话；没有或损坏时新建。
    pub fn load(owner: &str, target: Option<&str>) -> Session {
        Self::state_path(owner, target)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Session>(&b).ok())
            .filter(|s| s.owner == owner && s.target.as_deref() == target)
            .unwrap_or_else(|| Session::new(owner, target))
    }

    pub fn save(&self) -> Result<(), HmError> {
        let Some(p) = Self::state_path(&self.owner, self.target.as_deref()) else {
            return Ok(());
        };
        let tmp = p.with_extension("json.tmp");
        let body = serde_json::to_vec(self).map_err(HmError::from_json)?;
        std::fs::write(&tmp, body).map_err(HmError::from_io)?;
        std::fs::rename(&tmp, &p).map_err(HmError::from_io)
    }

    /// 读屏并登记快照，返回快照 ID。
    pub fn snapshot(&mut self, dev: &dyn Device) -> Result<String, HmError> {
        let layout = dev.layout()?;
        Ok(self.register(layout))
    }

    pub fn get(&self, id: &str) -> Option<&Snapshot> {
        let n: u64 = id.strip_prefix('s')?.parse().ok()?;
        self.snapshots.get(&n)
    }

    pub fn latest(&self) -> Option<&Snapshot> {
        self.snapshots.values().next_back()
    }

    /// 紧凑元素清单（省上下文 Token）。
    pub fn compact(snapshot: &Snapshot) -> String {
        let mut lines = Vec::with_capacity(snapshot.elements.len() + 1);
        if let Some(b) = &snapshot.bundle {
            lines.push(format!("app={b}"));
        }
        lines.extend(snapshot.elements.iter().map(Element::compact_line));
        lines.join("\n")
    }

    pub fn register(&mut self, layout: Layout) -> String {
        self.seq += 1;
        let id = format!("s{}", self.seq);
        self.snapshots.insert(
            self.seq,
            Snapshot { id: id.clone(), bundle: layout.bundle, elements: layout.elements },
        );
        while self.snapshots.len() > self.max_snapshots {
            let Some(k) = self.snapshots.keys().next().copied() else { break };
            self.snapshots.remove(&k);
        }
        id
    }

    /// 活跃租约被他人持有时拒绝（LeaseHeld）；过期租约与本会话不受影响。
    pub fn guard_lease(&self) -> Result<(), HmError> {
        if !self.lease_guard {
            return Ok(());
        }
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

    /// 动作后增量观测：与 `old` 比较新增/消失的元素（按 class+text 语义键）并登记新快照。
    /// 读屏失败返回 None：动作本身的结果不受影响，只是没有观测。
    pub fn observe(&mut self, dev: &dyn Device, old: &[Element]) -> Option<Observation> {
        let layout = dev.layout().ok()?;
        let new_keys: Vec<String> = layout.elements.iter().map(anchor_key).collect();
        let old_keys: Vec<String> = old.iter().map(anchor_key).collect();
        let added = new_keys.iter().filter(|k| !old_keys.contains(k)).cloned().collect();
        let removed = old_keys.iter().filter(|k| !new_keys.contains(k)).cloned().collect();
        let bundle = layout.bundle.clone();
        let element_count = layout.elements.len();
        let elements = layout.elements.clone();
        let snapshot = self.register(layout);
        Some(Observation { snapshot, bundle, element_count, added, removed, elements })
    }
}

pub fn anchor_key(e: &Element) -> String {
    format!("{}|{}", e.class, e.text)
}

/// 在最新布局中寻找与目标元素同锚点（class+text）的元素。
pub fn find_anchor<'a>(els: &'a [Element], target: &Element) -> Option<&'a Element> {
    els.iter().find(|e| e.class == target.class && e.text == target.text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::fake::{el, layout};

    #[test]
    fn snapshots_expire_oldest_first() {
        let mut s = Session::new("t", None);
        s.max_snapshots = 2;
        for _ in 0..3 {
            s.register(layout("a", vec![]));
        }
        assert!(s.get("s1").is_none());
        assert!(s.get("s3").is_some());
        assert_eq!(s.latest().unwrap().id, "s3");
    }

    #[test]
    fn survives_json_roundtrip() {
        let mut s = Session::new("t", Some("dev1"));
        s.register(layout("com.a", vec![el("e1", "Button", "OK", (0, 0, 2, 2))]));
        let back: Session = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back.get("s1").unwrap().elements[0].text, "OK");
        assert_eq!(back.get("s1").unwrap().bundle.as_deref(), Some("com.a"));
        assert!(back.lease_guard, "反序列化后默认开启租约守卫");
    }
}

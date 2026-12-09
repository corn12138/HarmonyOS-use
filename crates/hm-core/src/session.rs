//! 会话状态：快照登记 + 增量观测 + 租约守卫。
//!
//! CLI 每条命令是独立进程，快照必须落盘，否则 `hmos tap e3` 只能对「当下」重新读屏取 ID，
//! Agent 看到的 e3 和实际点到的 e3 可能根本不是同一个元素。

use crate::device::Device;
use crate::error::HmError;
use crate::lease::LeaseManager;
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
    #[serde(default)]
    pub screen: Option<(i32, i32)>,
    pub elements: Vec<Element>,
}

#[derive(Debug, Serialize)]
pub struct ScreenRead {
    pub snapshot: String,
    pub bundle: Option<String>,
    pub screen: Option<(i32, i32)>,
    pub element_count: usize,
    pub baseline: Option<String>,
    pub elements: Vec<Element>,
    pub removed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
}

impl ScreenRead {
    pub fn compact(&self) -> String {
        let mut lines = vec![format!("snapshot={}", self.snapshot)];
        if let Some(app) = &self.bundle {
            lines.push(format!("app={app}"));
        }
        if let Some(base) = &self.baseline {
            lines.push(format!(
                "since={base} changed={} removed={}",
                self.elements.len(),
                self.removed.len()
            ));
            lines.extend(self.removed.iter().map(|id| format!("-{id}")));
        }
        lines.extend(self.elements.iter().map(Element::compact_line));
        if let Some(hint) = self.hint {
            lines.push(hint.to_string());
        }
        lines.join("\n")
    }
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

    pub fn lock_state(owner: &str, target: Option<&str>) -> Result<std::fs::File, HmError> {
        let p = Self::state_path(owner, target)
            .ok_or_else(|| HmError::invalid_action("无法打开会话目录。", ""))?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(p.with_extension("lock"))
            .map_err(HmError::from_io)?;
        lock.lock().map_err(HmError::from_io)?;
        Ok(lock)
    }

    pub fn save(&self) -> Result<(), HmError> {
        let Some(p) = Self::state_path(&self.owner, self.target.as_deref()) else {
            return Ok(());
        };
        let tmp = p.with_extension("json.tmp");
        let body = serde_json::to_vec(self).map_err(HmError::from_json)?;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp).map_err(HmError::from_io)?;
        std::io::Write::write_all(&mut file, &body).map_err(HmError::from_io)?;
        drop(file);
        std::fs::rename(&tmp, &p).map_err(HmError::from_io)
    }

    /// 读屏并登记快照，返回快照 ID。
    pub fn snapshot(&mut self, dev: &dyn Device) -> Result<String, HmError> {
        let layout = dev.layout()?;
        Ok(self.register(layout))
    }

    /// 增量使用当前快照的元素 ID。旧基线过期、应用或屏幕尺寸改变时返回完整视图。
    pub fn read_since(
        &mut self,
        dev: &dyn Device,
        since: Option<&str>,
    ) -> Result<ScreenRead, HmError> {
        let layout = dev.layout()?;
        let base = since
            .and_then(|id| self.get(id))
            .filter(|s| s.bundle == layout.bundle && s.screen == layout.screen);
        let element_count = layout.elements.len();
        let (elements, removed) = match base {
            None => (layout.elements.clone(), vec![]),
            Some(old) => {
                let before: BTreeMap<_, _> = old.elements.iter().map(|e| (&e.id, e)).collect();
                let after: std::collections::BTreeSet<_> =
                    layout.elements.iter().map(|e| &e.id).collect();
                let changed = layout
                    .elements
                    .iter()
                    .filter(|e| before.get(&e.id).copied() != Some(e))
                    .cloned()
                    .collect();
                let removed = old
                    .elements
                    .iter()
                    .filter(|e| !after.contains(&e.id))
                    .map(|e| e.id.clone())
                    .collect();
                (changed, removed)
            }
        };
        let mut read = ScreenRead {
            snapshot: String::new(),
            bundle: layout.bundle.clone(),
            screen: layout.screen,
            element_count,
            baseline: base.map(|s| s.id.clone()),
            elements,
            removed,
            hint: layout
                .screen
                .filter(|&(_, h)| {
                    h > 0
                        && layout
                            .elements
                            .iter()
                            .filter(|e| {
                                let y = e.center().1;
                                !e.label().is_empty() && y > h / 12 && y < h - h / 12
                            })
                            .take(2)
                            .count()
                            < 2
                })
                .map(|_| "页面可读标签较少，可用 hmos screenshot 查看。"),
        };
        read.snapshot = self.register(layout);
        Ok(read)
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
        if let Some(last) = self.latest().filter(|s| {
            s.bundle == layout.bundle && s.screen == layout.screen && s.elements == layout.elements
        }) {
            return last.id.clone();
        }
        self.seq += 1;
        let id = format!("s{}", self.seq);
        self.snapshots.insert(
            self.seq,
            Snapshot {
                id: id.clone(),
                bundle: layout.bundle,
                screen: layout.screen,
                elements: layout.elements,
            },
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
        LeaseManager::new()?.claim(self.target.as_deref().unwrap_or("default"), &self.owner)
    }

    /// 动作后增量观测：与 `old` 比较新增/消失的元素（按 class+text 语义键）并登记新快照。
    /// 读屏失败返回 None：动作本身的结果不受影响，只是没有观测。
    pub fn observe(&mut self, dev: &dyn Device, old: &[Element]) -> Option<Observation> {
        Some(self.observe_layout(dev.layout().ok()?, old))
    }

    pub fn observe_layout(&mut self, layout: Layout, old: &[Element]) -> Observation {
        let new_keys: Vec<String> = layout.elements.iter().map(anchor_key).collect();
        let old_keys: Vec<String> = old.iter().map(anchor_key).collect();
        let added = new_keys.iter().filter(|k| !old_keys.contains(k)).cloned().collect();
        let removed = old_keys.iter().filter(|k| !new_keys.contains(k)).cloned().collect();
        let bundle = layout.bundle.clone();
        let element_count = layout.elements.len();
        let elements = layout.elements.clone();
        let snapshot = self.register(layout);
        Observation { snapshot, bundle, element_count, added, removed, elements }
    }
}

pub fn anchor_key(e: &Element) -> String {
    format!("{}|{}", e.class, e.label())
}

/// 匿名控件在树变化后没有可复核的身份；同名候选也不能按遍历顺序选择。
pub fn find_anchor<'a>(els: &'a [Element], target: &Element) -> Option<&'a Element> {
    if target.label().is_empty() {
        return None;
    }
    let mut matches = els.iter().filter(|e| {
        e.class == target.class
            && e.text == target.text
            && e.hint == target.hint
            && (target.description.is_empty() || e.description == target.description)
            && (target.identifier.is_empty() || e.identifier == target.identifier)
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::fake::{el, layout};

    #[test]
    fn since_reports_changed_and_removed_rows_and_resets_on_app_switch() {
        use crate::device::fake::FakeDevice;
        let first = layout(
            "a",
            vec![el("e1", "Button", "找", (0, 0, 10, 10)), el("e2", "Text", "二", (0, 10, 10, 20))],
        );
        let next = layout("a", vec![el("e1", "Button", "找", (2, 0, 12, 10))]);
        let other = layout("b", next.elements.clone());
        let dev = FakeDevice::new(vec![first.clone(), first, next, other]);
        let mut sess = Session::new("fixture", None);
        let first = sess.read_since(&dev, None).unwrap();
        let unchanged = sess.read_since(&dev, Some(&first.snapshot)).unwrap();
        assert_eq!(first.snapshot, unchanged.snapshot);
        assert!(unchanged.elements.is_empty());
        let delta = sess.read_since(&dev, Some(&first.snapshot)).unwrap();
        assert_eq!(delta.baseline, Some(first.snapshot));
        assert_eq!(delta.elements[0].bounds, (2, 0, 12, 10));
        assert_eq!(delta.removed, ["e2"]);
        let full = sess.read_since(&dev, Some(&delta.snapshot)).unwrap();
        assert!(full.baseline.is_none());
        assert_eq!(full.elements.len(), 1);
    }

    #[test]
    fn snapshots_expire_oldest_first() {
        let mut s = Session::new("t", None);
        s.max_snapshots = 2;
        for i in 0..3 {
            s.register(layout(&format!("app{i}"), vec![]));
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

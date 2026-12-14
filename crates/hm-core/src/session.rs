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
    fn project(
        bundle: &Option<String>,
        screen: Option<(i32, i32)>,
        rows: &[Element],
        base: Option<&Snapshot>,
        query: Option<&str>,
    ) -> Self {
        let query = query.map(|q| q.trim().to_lowercase());
        let matches = |e: &Element| {
            query.as_ref().is_none_or(|q| {
                [&e.text, &e.hint, &e.description, &e.identifier, &e.class]
                    .iter()
                    .any(|field| field.to_lowercase().contains(q))
            })
        };
        let base = base.filter(|s| s.bundle == *bundle && s.screen == screen);
        let element_count = rows.len();
        let (elements, removed) = match base {
            None => (
                rows.iter().filter(|e| matches(e)).cloned().collect(),
                vec![],
            ),
            Some(old) if old.elements == rows => (vec![], vec![]),
            Some(old) => {
                // 两帧应用相同筛选条件。行还在屏上但不再匹配时，也要从调用方的视图移除。
                let before: BTreeMap<_, _> = old
                    .elements
                    .iter()
                    .filter(|e| matches(e))
                    .map(|e| (&e.id, e))
                    .collect();
                let after: std::collections::BTreeSet<_> =
                    rows.iter().filter(|e| matches(e)).map(|e| &e.id).collect();
                let changed = rows
                    .iter()
                    .filter(|e| matches(e) && before.get(&e.id).copied() != Some(e))
                    .cloned()
                    .collect();
                let removed = old
                    .elements
                    .iter()
                    .filter(|e| before.contains_key(&e.id) && !after.contains(&e.id))
                    .map(|e| e.id.clone())
                    .collect();
                (changed, removed)
            }
        };
        ScreenRead {
            snapshot: String::new(),
            bundle: bundle.clone(),
            screen,
            element_count,
            baseline: base.map(|s| s.id.clone()),
            elements,
            removed,
            hint: screen
                .filter(|&(_, h)| {
                    h > 0
                        && rows
                            .iter()
                            .filter(|e| {
                                let y = e.center().1;
                                e.window_bundle.is_none()
                                    && (!e.text.is_empty()
                                        || !e.hint.is_empty()
                                        || !e.description.is_empty())
                                    && y > h / 12
                                    && y < h - h / 12
                            })
                            .take(2)
                            .count()
                            < 2
                })
                .map(|_| "可读标签较少，可用 hmos read-text --crop x,y,w,h 读取画面文字。"),
        }
    }

    /// 引用仍指向完整快照；精简输出只省略几何和重复的辅助属性。
    pub fn brief(&self) -> serde_json::Value {
        let rows: Vec<_> = self
            .elements
            .iter()
            .map(|e| {
                let mut row = vec![e.id.as_str(), e.class.as_str(), e.label()];
                if let Some(window) = &e.window_bundle {
                    row.push(window);
                }
                row
            })
            .collect();
        let mut data = serde_json::json!({
            "snapshot": self.snapshot, "bundle": self.bundle,
            "element_count": self.element_count, "rows": rows,
        });
        if let Some(base) = &self.baseline {
            data["baseline"] = serde_json::json!(base);
            data["removed"] = serde_json::json!(self.removed);
        }
        if let Some(hint) = self.hint {
            data["hint"] = serde_json::json!(hint);
        }
        data
    }

    pub fn brief_text(&self) -> String {
        if self.baseline.as_ref() == Some(&self.snapshot) {
            return format!("{} unchanged", self.snapshot);
        }
        let mut header = format!(
            "{} {} rows={}/{}",
            self.snapshot,
            self.bundle.as_deref().unwrap_or("?"),
            self.elements.len(),
            self.element_count
        );
        if let Some(base) = &self.baseline {
            header.push_str(&format!(" since={base}"));
        }
        let mut lines = vec![header];
        for e in &self.elements {
            let label = serde_json::Value::String(e.label().to_owned());
            let mut line = format!("{} {} {label}", e.id, e.class);
            if let Some(window) = &e.window_bundle {
                line.push_str(&format!(" @{window}"));
            }
            lines.push(line);
        }
        if !self.removed.is_empty() {
            lines.push(format!("removed {}", self.removed.join(" ")));
        }
        if let Some(hint) = self.hint {
            lines.push(hint.into());
        }
        lines.join("\n")
    }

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
        self.read_matching(dev, since, None)
    }

    pub fn read_matching(
        &mut self,
        dev: &dyn Device,
        since: Option<&str>,
        query: Option<&str>,
    ) -> Result<ScreenRead, HmError> {
        if query.is_some_and(|q| q.trim().is_empty()) {
            return Err(HmError::invalid_action(
                "query 不能为空。",
                "省略 query 可读取全部控件。",
            ));
        }
        let layout = dev.layout()?;
        let mut read = ScreenRead::project(
            &layout.bundle,
            layout.screen,
            &layout.elements,
            since.and_then(|id| self.get(id)),
            query,
        );
        read.snapshot = self.register(layout);
        Ok(read)
    }

    pub fn observation_since(&self, id: &str, since: Option<&str>) -> Option<ScreenRead> {
        let now = self.get(id)?;
        let mut read = ScreenRead::project(
            &now.bundle,
            now.screen,
            &now.elements,
            since.and_then(|id| self.get(id)),
            None,
        );
        read.snapshot = now.id.clone();
        Some(read)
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
        let before: std::collections::HashSet<_> = old_keys.iter().collect();
        let after: std::collections::HashSet<_> = new_keys.iter().collect();
        let added = new_keys
            .iter()
            .filter(|k| !before.contains(*k))
            .cloned()
            .collect();
        let removed = old_keys
            .iter()
            .filter(|k| !after.contains(*k))
            .cloned()
            .collect();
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
            && e.window_bundle == target.window_bundle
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
    fn filtered_deltas_keep_screen_ids_and_remove_rows_that_stop_matching() {
        use crate::device::fake::FakeDevice;
        let mut name = el("e2", "Text", "诛仙 最终季", (0, 20, 50, 40));
        let first = layout(
            "video",
            vec![el("e1", "Text", "首页", (0, 0, 50, 20)), name.clone()],
        );
        name.text = "其他节目".into();
        let second = layout("video", vec![first.elements[0].clone(), name]);
        let dev = FakeDevice::new(vec![first, second]);
        let mut sess = Session::new("fixture", None);
        let full = sess.read_matching(&dev, None, Some("诛仙")).unwrap();
        assert_eq!(
            full.brief()["rows"],
            serde_json::json!([["e2", "Text", "诛仙 最终季"]])
        );
        assert_eq!(sess.get(&full.snapshot).unwrap().elements.len(), 2);
        let delta = sess
            .read_matching(&dev, Some(&full.snapshot), Some("诛仙"))
            .unwrap();
        assert_eq!(delta.removed, ["e2"]);
        assert!(delta.elements.is_empty());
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

//! 设备租约锁：多 Agent 并发隔离，过期租约可回收，绝不抢占活跃会话。
//!
//! Phase 1 落在宿主机文件锁（~/.hmos-use/lease-<target>.json）；
//! Phase 2 迁移为设备进程锁，语义不变：owner / 过期时间 / 显式释放。

use crate::error::{FailureKind, HmError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lease {
    pub owner: String,
    pub target: String,
    pub acquired_at_ms: u64,
    pub expires_at_ms: u64,
}

impl Lease {
    pub fn remaining_ms(&self) -> i64 {
        self.expires_at_ms as i64 - now_ms() as i64
    }

    pub fn expired(&self) -> bool {
        now_ms() >= self.expires_at_ms
    }
}

/// 文件租约管理器：一个 target 一把锁。
pub struct LeaseManager {
    dir: PathBuf,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl LeaseManager {
    pub fn new() -> Result<LeaseManager, HmError> {
        Ok(LeaseManager { dir: Self::home_dir()? })
    }

    /// 本工具的宿主机状态目录（HMOS_USE_HOME 或 ~/.hmos-use），不存在则创建。
    pub fn home_dir() -> Result<PathBuf, HmError> {
        let dir = std::env::var("HMOS_USE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
                Path::new(&home).join(".hmos-use")
            });
        std::fs::create_dir_all(&dir).map_err(HmError::from_io)?;
        Ok(dir)
    }

    fn lease_path(&self, target: &str) -> PathBuf {
        let safe: String = target
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        self.dir.join(format!("lease-{safe}.json"))
    }

    pub fn read(&self, target: &str) -> Option<Lease> {
        let raw = std::fs::read_to_string(self.lease_path(target)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// 获取租约；活跃租约被他人持有时拒绝（LeaseHeld），过期租约直接回收。
    pub fn acquire(
        &self,
        target: &str,
        owner: &str,
        ttl_ms: u64,
    ) -> Result<Lease, HmError> {
        if let Some(existing) = self.read(target) {
            if !existing.expired() && existing.owner != owner {
                let remaining = existing.expires_at_ms.saturating_sub(now_ms());
                return Err(HmError::lease_held(&existing.owner, remaining));
            }
        }
        let now = now_ms();
        let lease = Lease {
            owner: owner.to_string(),
            target: target.to_string(),
            acquired_at_ms: now,
            expires_at_ms: now + ttl_ms,
        };
        let json = serde_json::to_string_pretty(&lease).map_err(HmError::from_json)?;
        std::fs::write(self.lease_path(target), json).map_err(HmError::from_io)?;
        Ok(lease)
    }

    pub fn renew(&self, target: &str, owner: &str, ttl_ms: u64) -> Result<Lease, HmError> {
        let lease = self
            .read(target)
            .ok_or_else(|| HmError::new(FailureKind::LeaseNotHeld, "当前没有持有租约。", "先执行 `hmos lease acquire --owner <name>`。", String::new()))?;
        if lease.owner != owner {
            return Err(HmError::lease_held(&lease.owner, lease.expires_at_ms.saturating_sub(now_ms())));
        }
        self.acquire(target, owner, ttl_ms)
    }

    pub fn release(&self, target: &str, owner: &str) -> Result<(), HmError> {
        match self.read(target) {
            Some(lease) if lease.owner == owner || lease.expired() => {
                let _ = std::fs::remove_file(self.lease_path(target));
                Ok(())
            }
            Some(lease) => Err(HmError::lease_held(&lease.owner, lease.expires_at_ms.saturating_sub(now_ms()))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_mgr(tag: &str) -> LeaseManager {
        let dir = std::env::temp_dir().join(format!("hmos-lease-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        LeaseManager { dir }
    }

    #[test]
    fn acquire_then_reject_foreign() {
        let mgr = test_mgr("a");
        mgr.acquire("dev1", "alice", 60_000).unwrap();
        let err = mgr.acquire("dev1", "bob", 60_000).unwrap_err();
        assert_eq!(err.kind, FailureKind::LeaseHeld);
        // 同一 owner 可续租
        mgr.renew("dev1", "alice", 60_000).unwrap();
    }

    #[test]
    fn expired_lease_is_recyclable() {
        let mgr = test_mgr("b");
        // 手工写入一条已过期租约
        let expired = Lease {
            owner: "ghost".into(),
            target: "dev2".into(),
            acquired_at_ms: now_ms() - 10_000,
            expires_at_ms: now_ms() - 5_000,
        };
        std::fs::write(
            mgr.lease_path("dev2"),
            serde_json::to_string(&expired).unwrap(),
        )
        .unwrap();
        // 他人可回收过期租约
        mgr.acquire("dev2", "bob", 60_000).unwrap();
        assert_eq!(mgr.read("dev2").unwrap().owner, "bob");
    }

    #[test]
    fn release_requires_ownership() {
        let mgr = test_mgr("c");
        mgr.acquire("dev3", "alice", 60_000).unwrap();
        assert!(mgr.release("dev3", "mallory").is_err());
        mgr.release("dev3", "alice").unwrap();
        assert!(mgr.read("dev3").is_none());
    }
}

//! 设备租约锁：多 Agent 并发隔离，过期租约可回收，绝不抢占活跃会话。
//!
//! Phase 1 落在宿主机文件锁（~/.hmos-use/lease-<target>.json）；
//! Phase 2 迁移为设备进程锁，语义不变：owner / 过期时间 / 显式释放。

use crate::error::{FailureKind, HmError};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::fs::{File, OpenOptions};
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
        i64::try_from(self.expires_at_ms.saturating_sub(now_ms())).unwrap_or(i64::MAX)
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
        let dir = std::env::var_os("HMOS_USE_HOME").map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".hmos-use")))
            .ok_or_else(|| HmError::invalid_action("找不到用户主目录。", "设置 HMOS_USE_HOME 指定状态目录。"))?;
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

    // 锁文件不随租约 JSON 被替换，进程退出时内核自动解锁。
    fn lock(&self) -> Result<File, HmError> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.dir.join("leases.lock"))
            .map_err(HmError::from_io)?;
        lock.lock().map_err(HmError::from_io)?;
        Ok(lock)
    }

    fn read_checked(&self, target: &str) -> Result<Option<Lease>, HmError> {
        match std::fs::read(self.lease_path(target)) {
            Ok(raw) => serde_json::from_slice(&raw).map(Some).map_err(HmError::from_json),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(HmError::from_io(e)),
        }
    }

    pub fn read(&self, target: &str) -> Option<Lease> {
        self.read_checked(target).ok().flatten()
    }

    pub fn check_free_or_owned(&self, target: &str, owner: &str) -> Result<(), HmError> {
        let _lock = self.lock()?;
        if target != "default" {
            self.check_owner("default", owner)?;
        }
        self.check_owner(target, owner).map(|_| ())
    }

    fn check_owner(&self, target: &str, owner: &str) -> Result<Option<Lease>, HmError> {
        let active = self.read_checked(target)?.filter(|lease| !lease.expired());
        if let Some(other) = active.as_ref().filter(|lease| lease.owner != owner) {
            return Err(HmError::lease_held(
                &other.owner,
                other.expires_at_ms.saturating_sub(now_ms()),
            ));
        }
        Ok(active)
    }

    fn write(
        &self,
        target: &str,
        owner: &str,
        ttl_ms: u64,
        previous: Option<&Lease>,
    ) -> Result<Lease, HmError> {
        if ttl_ms == 0 {
            return Err(HmError::invalid_action("租约时长必须大于零。", ""));
        }
        let now = now_ms();
        let lease = Lease {
            owner: owner.into(),
            target: target.into(),
            acquired_at_ms: previous.map_or(now, |l| l.acquired_at_ms),
            expires_at_ms: now.saturating_add(ttl_ms),
        };
        let dest = self.lease_path(target);
        let tmp = dest.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&lease).map_err(HmError::from_json)?)
            .map_err(HmError::from_io)?;
        std::fs::rename(tmp, dest).map_err(HmError::from_io)?;
        Ok(lease)
    }

    pub fn acquire(&self, target: &str, owner: &str, ttl_ms: u64) -> Result<Lease, HmError> {
        let _lock = self.lock()?;
        if target != "default" {
            self.check_owner("default", owner)?; // 旧版 CLI 的默认设备租约仍可能有效。
        }
        let existing = self.check_owner(target, owner)?;
        self.write(target, owner, ttl_ms, existing.as_ref())
    }

    /// 变更动作自动占用设备，保留持有方已申请的较长时长。
    pub fn claim(&self, target: &str, owner: &str) -> Result<(), HmError> {
        let _lock = self.lock()?;
        if target != "default" {
            self.check_owner("default", owner)?;
        }
        let existing = self.check_owner(target, owner)?;
        let ttl =
            300_000.max(existing.as_ref().map_or(0, |l| l.expires_at_ms.saturating_sub(now_ms())));
        self.write(target, owner, ttl, existing.as_ref()).map(|_| ())
    }

    pub fn renew(&self, target: &str, owner: &str, ttl_ms: u64) -> Result<Lease, HmError> {
        let _lock = self.lock()?;
        let existing = self.check_owner(target, owner)?.ok_or_else(|| {
            HmError::new(
                FailureKind::LeaseNotHeld,
                "当前没有持有租约。",
                "先执行 hmos lease acquire。",
                "",
            )
        })?;
        self.write(target, owner, ttl_ms, Some(&existing))
    }

    pub fn release(&self, target: &str, owner: &str) -> Result<(), HmError> {
        let _lock = self.lock()?;
        self.check_owner(target, owner)?;
        match std::fs::remove_file(self.lease_path(target)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(HmError::from_io(e)),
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
    fn concurrent_first_claims_have_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = LeaseManager { dir: dir.path().to_owned() };
        let barrier = std::sync::Barrier::new(8);
        let winners = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|i| {
                    let (mgr, barrier) = (&mgr, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        mgr.claim("device", &i.to_string()).is_ok()
                    })
                })
                .collect();
            threads.into_iter().map(|h| h.join().unwrap()).filter(|ok| *ok).count()
        });
        assert_eq!(winners, 1);
        assert!(mgr.read("device").is_some());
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

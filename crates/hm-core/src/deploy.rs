//! dev_deploy 一键闭环：hvigorw 构建 → hdc 安装 → aa 启动 → 等待首屏 → 聚合报错。
//!
//! 这是「开发调试一体化」的核心：AI 改完代码后一条命令拿到
//! 构建/安装/启动/首屏/报错 的完整结论，失败自动附上日志与崩溃栈。

use crate::driver::UiDriver;
use crate::error::{FailureKind, HmError};
use crate::hdc::Hdc;
use crate::hilog;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct StepReport {
    pub step: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeployReport {
    pub ok: bool,
    pub steps: Vec<StepReport>,
    /// 首屏就绪时读到的元素数（None 表示超时未读到首屏）。
    pub first_screen: Option<usize>,
    /// 构建产物 .hap 路径。
    pub hap_path: Option<String>,
    pub logs: Option<hilog::LogReport>,
}

impl DeployReport {
    pub fn headline(&self) -> String {
        if self.ok {
            return "部署完成：构建、安装、启动、首屏全部通过。".to_string();
        }
        let failed = self
            .steps
            .iter()
            .find(|s| !s.ok)
            .map(|s| format!("{} 失败：{}", s.step, s.detail))
            .unwrap_or_else(|| "部署失败。".to_string());
        format!("部署未完成。{failed} 下一步：`hmos logs` 查看聚合日志。",)
    }
}

/// 执行完整部署闭环。
pub fn deploy(
    project_root: &Path,
    hdc: &Hdc,
    target: Option<&str>,
    bundle: &str,
    ability: &str,
    timeout_ms: u64,
) -> Result<DeployReport, HmError> {
    let mut steps: Vec<StepReport> = Vec::new();

    // 1. 构建
    let hap = match build(project_root) {
        Ok(p) => {
            steps.push(StepReport {
                step: "build".into(),
                ok: true,
                detail: p.display().to_string(),
            });
            p
        }
        Err(e) => {
            steps.push(StepReport {
                step: "build".into(),
                ok: false,
                detail: e.detail.clone(),
            });
            return Ok(DeployReport {
                ok: false,
                steps,
                first_screen: None,
                hap_path: None,
                logs: hilog::collect(hdc, target, 50).ok(),
            });
        }
    };

    // 2. 安装
    let mut install_args: Vec<String> = Vec::new();
    if let Some(t) = target {
        install_args.push("-t".to_string());
        install_args.push(t.to_string());
    }
    install_args.push("install".to_string());
    install_args.push("-r".to_string());
    install_args.push(hap.display().to_string());
    let install_refs: Vec<&str> = install_args.iter().map(String::as_str).collect();
    match hdc.run(&install_refs) {
        Ok(_) => steps.push(StepReport { step: "install".into(), ok: true, detail: hap.display().to_string() }),
        Err(e) => {
            steps.push(StepReport { step: "install".into(), ok: false, detail: e.detail.clone() });
            return Ok(DeployReport {
                steps,
                ok: false,
                first_screen: None,
                hap_path: Some(hap.display().to_string()),
                logs: hilog::collect(hdc, target, 50).ok(),
            });
        }
    }

    // 3. 启动
    let start_cmd = format!("aa start -b {bundle} -a {ability}");
    match hdc.shell(target, &start_cmd) {
        Ok(_) => steps.push(StepReport { step: "start".into(), ok: true, detail: start_cmd }),
        Err(e) => {
            steps.push(StepReport { step: "start".into(), ok: false, detail: e.detail.clone() });
            return Ok(DeployReport {
                steps,
                ok: false,
                first_screen: None,
                hap_path: Some(hap.display().to_string()),
                logs: hilog::collect(hdc, target, 50).ok(),
            });
        }
    }

    // 4. 等待首屏（读屏成功即视为首屏就绪）。
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut first_screen = None;
    loop {
        if let Ok(els) = crate::driver::UiDriver::new(hdc, target).elements() {
            first_screen = Some(els.len());
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    // 5. 聚合日志与崩溃栈。
    let logs = hilog::collect(hdc, target, 50).ok();
    if first_screen.is_none() {
        steps.push(StepReport {
            step: "first_screen".into(),
            ok: false,
            detail: "超时未读到首屏".into(),
        });
    }

    let ok = first_screen.is_some();
    Ok(DeployReport {
        steps,
        ok,
        first_screen,
        hap_path: Some(hap.display().to_string()),
        logs,
    })
}

/// hvigorw 构建，返回 .hap 产物路径。
fn build(root: &Path) -> Result<PathBuf, HmError> {
    let hvigorw = root.join("hvigorw");
    if !hvigorw.exists() {
        return Err(HmError::new(
            FailureKind::BuildFailed,
            "未找到 hvigorw 构建脚本（不在 HarmonyOS 工程根目录）。",
            "在工程根目录执行，或传入 --project 指向含 hvigorw 的目录。",
            format!("已尝试：{}", root.display()),
        ));
    }
    let out = Command::new("sh")
        .arg(&hvigorw)
        .arg("assembleHap")
        .arg("--no-daemon")
        .current_dir(root)
        .output()
        .map_err(HmError::from_io)?;
    if !out.status.success() {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let first_error = text
            .lines()
            .find(|l| l.contains("ERROR") || l.to_lowercase().contains("error"))
            .unwrap_or("（未捕获到具体错误行，查看完整构建输出）")
            .trim()
            .to_string();
        return Err(HmError::new(
            FailureKind::BuildFailed,
            "hvigorw 构建失败。",
            "修复首个编译错误后重新执行 `hmos deploy`。",
            first_error,
        ));
    }
    find_hap(&root.join("build"))
        .or_else(|| find_hap(&root.join("entry/build")))
        .ok_or_else(|| {
            HmError::new(
                FailureKind::BuildFailed,
                "构建成功但未找到 .hap 产物。",
                "检查 build-profile.json5 的产物目录后重试。",
                format!("搜索根：{}", root.display()),
            )
        })
}

/// 递归查找第一个 .hap 产物。
fn find_hap(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            dirs.push(p);
        } else if p.extension().map(|e| e == "hap").unwrap_or(false) {
            return Some(p);
        }
    }
    for d in dirs {
        if let Some(found) = find_hap(&d) {
            return Some(found);
        }
    }
    None
}

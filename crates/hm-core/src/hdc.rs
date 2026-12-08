//! hdc 探测与封装：自动探测 PATH 与 DevEco Studio 内置 hdc，统一 shell 执行与设备列表。

use crate::error::{FailureKind, HmError};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct TargetInfo {
    pub serial: String,
    pub state: TargetState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetState {
    Connected,
    Offline,
    Unauthorized,
}

/// 已探测到的 hdc 可执行文件。
#[derive(Debug, Clone)]
pub struct Hdc {
    pub path: PathBuf,
    pub version: String,
}

impl Hdc {
    /// 探测顺序：HM_HDC_PATH 环境变量 → PATH → DevEco Studio 内置路径。
    pub fn detect() -> Result<Hdc, HmError> {
        let mut searched: Vec<String> = Vec::new();

        if let Ok(p) = std::env::var("HM_HDC_PATH") {
            searched.push(format!("env:HM_HDC_PATH={p}"));
            let p = PathBuf::from(p);
            if is_executable_hdc(&p) {
                return Ok(Hdc::from_path(p));
            }
        }

        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join(if cfg!(windows) { "hdc.exe" } else { "hdc" });
                searched.push(cand.display().to_string());
                if is_executable_hdc(&cand) {
                    return Ok(Hdc::from_path(cand));
                }
            }
        }

        for cand in deveco_default_paths() {
            searched.push(cand.display().to_string());
            if is_executable_hdc(&cand) {
                return Ok(Hdc::from_path(cand));
            }
        }

        Err(HmError::hdc_missing(&searched))
    }

    pub fn from_path(path: PathBuf) -> Hdc {
        let version = Command::new(&path)
            .arg("version")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        Hdc { path, version }
    }

    /// 执行 hdc 子命令，返回合并后的 stdout+stderr（hdc 部分输出走 stderr）。
    pub fn run(&self, args: &[&str]) -> Result<String, HmError> {
        let out = Command::new(&self.path)
            .args(args)
            .output()
            .map_err(HmError::from_io)?;
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        if !out.status.success() {
            return Err(HmError::new(
                FailureKind::HdcCmdFailed,
                format!("`hdc {}` 执行失败。", args.join(" ")),
                "运行 `hmos doctor` 查看工具链与设备状态。",
                stderr.trim().to_string(),
            ));
        }
        Ok(format!("{stdout}{stderr}"))
    }

    /// 从设备拉取文件到本地。
    pub fn file_recv(
        &self,
        target: Option<&str>,
        remote: &str,
        local: &str,
    ) -> Result<(), HmError> {
        let mut args: Vec<String> = Vec::new();
        if let Some(t) = target {
            args.push("-t".into());
            args.push(t.into());
        }
        args.push("file".into());
        args.push("recv".into());
        args.push(remote.into());
        args.push(local.into());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args).map(|_| ())
    }

    /// 在目标设备上执行 shell 命令；target 为 None 时使用默认设备。
    pub fn shell(&self, target: Option<&str>, cmd: &str) -> Result<String, HmError> {
        let mut args: Vec<String> = Vec::new();
        if let Some(t) = target {
            args.push("-t".into());
            args.push(t.to_string());
        }
        args.push("shell".into());
        args.push(cmd.to_string());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&args)
    }

    /// 列出目标设备；无法判别状态时按 Connected 处理（由后续命令失败兜底）。
    pub fn list_targets(&self) -> Result<Vec<TargetInfo>, HmError> {
        let out = self.run(&["list", "targets"])?;
        let mut targets = Vec::new();
        for line in out.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('[', ) {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            let state = if lower_contains(&lower, &["unauthorized", "not authorized"]) {
                TargetState::Unauthorized
            } else if lower_contains(&lower, &["offline"]) {
                TargetState::Offline
            } else {
                TargetState::Connected
            };
            let serial = line.split_whitespace().next().unwrap_or(line).to_string();
            targets.push(TargetInfo { serial, state });
        }
        Ok(targets)
    }

    /// 要求至少一台可用设备，返回其序列号（供 `-t` 使用）。
    pub fn require_device(&self) -> Result<String, HmError> {
        let targets = self.list_targets()?;
        if let Some(t) = targets.iter().find(|t| t.state == TargetState::Connected) {
            return Ok(t.serial.clone());
        }
        if let Some(t) = targets.iter().find(|t| t.state == TargetState::Unauthorized) {
            return Err(HmError::device_unauthorized(&t.serial));
        }
        if !targets.is_empty() {
            return Err(HmError::new(
                FailureKind::DeviceOffline,
                "设备处于离线状态。",
                "重新插拔 USB，或 `hdc kill` 后 `hdc start`，再跑 `hmos doctor`。",
                targets.iter().map(|t| t.serial.clone()).collect::<Vec<_>>().join(","),
            ));
        }
        Err(HmError::no_device())
    }
}

fn lower_contains(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| hay.contains(n))
}

fn is_executable_hdc(p: &Path) -> bool {
    Command::new(p)
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// DevEco Studio 内置 hdc 的常见安装路径（macOS / Linux / Windows）。
pub fn deveco_default_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        for sdk in ["openharmony", "harmoneyos", "HarmonyOS"] {
            out.push(PathBuf::from(format!(
                "/Applications/DevEco-Studio.app/Contents/sdk/default/{sdk}/toolchains/hdc"
            )));
        }
        out.push(PathBuf::from(
            "/Applications/DevEco-Studio.app/Contents/tools/hdc",
        ));
    } else if cfg!(target_os = "linux") {
        if let Ok(home) = std::env::var("HOME") {
            out.push(PathBuf::from(format!(
                "{home}/DevEco-Studio/sdk/default/openharmony/toolchains/hdc"
            )));
        }
    } else if cfg!(target_os = "windows") {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            out.push(PathBuf::from(format!(
                "{local}\\Huawei\\Sdk\\default\\openharmony\\toolchains\\hdc.exe"
            )));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deveco_paths_nonempty_on_supported_platform() {
        if cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")) {
            assert!(!deveco_default_paths().is_empty());
        }
    }
}

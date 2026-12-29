//! hdc 探测与封装：自动探测 PATH 与 DevEco Studio 内置 hdc，统一 shell 执行与设备列表。

use crate::error::{FailureKind, HmError};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::io::{self, Read, Seek};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct TargetInfo {
    pub serial: String,
    pub state: TargetState,
    pub transport: Transport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Usb,
    Tcp,
    Other,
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
            return probe(Path::new(&p)).ok_or_else(|| HmError::hdc_missing(&searched));
        }

        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let cand = dir.join(if cfg!(windows) { "hdc.exe" } else { "hdc" });
                searched.push(cand.display().to_string());
                if let Some(hdc) = probe(&cand) {
                    return Ok(hdc);
                }
            }
        }

        for cand in deveco_default_paths() {
            searched.push(cand.display().to_string());
            if let Some(hdc) = probe(&cand) {
                return Ok(hdc);
            }
        }

        Err(HmError::hdc_missing(&searched))
    }

    pub fn from_path(path: PathBuf) -> Hdc {
        probe(&path).unwrap_or(Hdc { path, version: String::new() })
    }

    /// 执行 hdc 子命令，返回合并后的 stdout+stderr（hdc 部分输出走 stderr）。
    pub fn run(&self, args: &[&str]) -> Result<String, HmError> {
        if let ["-t", target, ..] = args {
            if let Some(pair) = crate::transport::Pair::for_target(Some(target))? {
                return pair.execute(self, args);
            }
        }
        self.direct(args)
    }

    pub(crate) fn direct(&self, args: &[&str]) -> Result<String, HmError> {
        let subcommand = if args.first() == Some(&"-t") { args.get(2) } else { args.first() };
        let seconds = match subcommand {
            Some(&"file") | Some(&"install") => 90,
            Some(&"tconn") => 4,
            _ => 15,
        };
        crate::preview::foreground(args, || self.direct_for(args, seconds))
    }

    pub(crate) fn direct_for(&self, args: &[&str], seconds: u64) -> Result<String, HmError> {
        let subcommand = if args.first() == Some(&"-t") { args.get(2) } else { args.first() };
        let out = bounded_output(Command::new(&self.path).args(args), Duration::from_secs(seconds))
            .map_err(|e| {
                if e.kind() == io::ErrorKind::TimedOut {
                    HmError::new(
                        FailureKind::HdcCmdFailed,
                        format!("hdc {} 超时。", subcommand.copied().unwrap_or("")),
                        "重新读屏核实设备状态。",
                        format!("等待 {seconds}s 后结束本次调用。"),
                    )
                } else {
                    HmError::from_io(e)
                }
            })?;
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        let diagnostic = format!("{stdout}{stderr}");
        let failure = diagnostic.trim_start();
        if !out.status.success() || failure.starts_with("[Fail]") || failure.starts_with("[Error]")
        {
            // shell 命令可能含输入框原文，错误报告只引用子命令名。
            let sensitive = args.last().is_some_and(|s| {
                s.starts_with("uitest uiInput inputText ") || s.starts_with("uitest uiInput text ")
            });
            return Err(HmError::new(
                FailureKind::HdcCmdFailed,
                format!("hdc {} 执行失败。", subcommand.copied().unwrap_or("")),
                "运行 `hmos doctor` 查看工具链与设备状态。",
                if sensitive {
                    "输入命令的结果未确认。".into()
                } else {
                    crate::redact::redact_text(&failure.chars().take(500).collect::<String>(), &[])
                },
            ));
        }
        Ok(diagnostic)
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

    /// 详细列表包含 USB 授权状态；普通列表在部分版本只输出序列号。
    pub fn list_targets(&self) -> Result<Vec<TargetInfo>, HmError> {
        let raw = self.run(&["list", "targets", "-v"])?;
        parse_targets(&raw)
    }

    pub fn select_target(&self, serial: Option<&str>) -> Result<String, HmError> {
        Ok(self.select_route(serial, &self.list_targets()?)?.0)
    }

    pub(crate) fn select_route(&self, serial: Option<&str>, targets: &[TargetInfo]) -> Result<(String, Transport), HmError> {
        if let Some(pair) = crate::transport::Pair::for_target(serial)? {
            return Ok((pair.usb.clone(), pair.route(self, targets)?));
        }
        let id = select_target(targets, serial)?;
        let route = targets.iter().find(|t| t.serial == id).map_or(Transport::Other, |t| t.transport);
        Ok((id, route))
    }

    pub fn require_device(&self) -> Result<String, HmError> {
        self.select_target(None)
    }
}

fn parse_targets(raw: &str) -> Result<Vec<TargetInfo>, HmError> {
    let mut targets = Vec::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if line.starts_with("[Fail]") || line.starts_with("[Error]") {
            return Err(HmError::new(
                FailureKind::HdcCmdFailed,
                "hdc 未能列出设备。",
                "运行 hmos doctor 检查连接。",
                line,
            ));
        }
        if line.starts_with('[') {
            continue;
        }
        let fields: Vec<_> = line.split_whitespace().collect();
        let lower = line.to_ascii_lowercase();
        let state = if lower.contains("unauthor") || lower.contains("not authorized") {
            TargetState::Unauthorized
        } else if fields.len() == 1
            || fields.get(2).is_some_and(|v| v.eq_ignore_ascii_case("connected"))
        {
            TargetState::Connected
        } else if fields
            .get(1)
            .is_some_and(|v| ["usb", "tcp", "uart", "bt"].iter().any(|t| v.eq_ignore_ascii_case(t)))
        {
            TargetState::Offline
        } else {
            continue;
        };
        let transport = match fields.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("usb") => Transport::Usb,
            Some("tcp") => Transport::Tcp,
            _ => Transport::Other,
        };
        targets.push(TargetInfo { serial: fields[0].into(), state, transport });
    }
    Ok(targets)
}

pub(crate) fn select_target(all: &[TargetInfo], serial: Option<&str>) -> Result<String, HmError> {
    let eligible: Vec<_> = all.iter().filter(|t| serial.is_none_or(|s| s == t.serial)).collect();
    let mut connected = eligible.iter().filter(|t| t.state == TargetState::Connected);
    if let Some(first) = connected.next() {
        if connected.next().is_some() {
            return Err(HmError::new(
                FailureKind::DeviceAmbiguous,
                "有多台设备在线。",
                "从 hmos doctor 选择序列号，然后传 --target 或设置 HMOS_TARGET。",
                eligible.iter().map(|t| t.serial.as_str()).collect::<Vec<_>>().join(", "),
            ));
        }
        return Ok(first.serial.clone());
    }
    if let Some(t) = eligible.iter().find(|t| t.state == TargetState::Unauthorized) {
        return Err(HmError::device_unauthorized(&t.serial));
    }
    if let Some(t) = eligible.first() {
        return Err(HmError::new(
            FailureKind::DeviceOffline,
            "设备处于离线状态。",
            "重新插拔 USB 后运行 hmos doctor。",
            &t.serial,
        ));
    }
    Err(HmError::no_device())
}

fn probe(path: &Path) -> Option<Hdc> {
    // 只复用已验证的宿主机程序版本。设备列表和 UI 仍在每次请求时读取。
    static LAST: std::sync::Mutex<Option<(Hdc, std::time::SystemTime, u64)>> =
        std::sync::Mutex::new(None);
    let stamp = if path.is_absolute() {
        let meta = path.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        meta.modified().ok().map(|mtime| (mtime, meta.len()))
    } else {
        if path.components().count() > 1 && !path.is_file() {
            return None;
        }
        None
    };
    if let Some((mtime, len)) = stamp {
        if let Some((last, _, _)) = LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|(h, time, size)| h.path == path && *time == mtime && *size == len)
        {
            return Some(last.clone());
        }
    }
    let out = bounded_output(Command::new(path).arg("version"), Duration::from_secs(3)).ok()?;
    let hdc = out.status.success().then(|| Hdc {
        path: path.to_owned(),
        version: String::from_utf8_lossy(&out.stdout).trim().to_owned(),
    })?;
    if let Some((mtime, len)) = stamp {
        *LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((hdc.clone(), mtime, len));
    }
    Some(hdc)
}

pub(crate) fn bounded_output(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    // 完整布局可能超过管道容量。匿名文件允许子进程持续输出，也便于断线时结束等待。
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "child process deadline exceeded",
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    };
    let mut output = Output { status, stdout: Vec::new(), stderr: Vec::new() };
    stdout.rewind()?;
    stderr.rewind()?;
    stdout.read_to_end(&mut output.stdout)?;
    stderr.read_to_end(&mut output.stderr)?;
    Ok(output)
}

/// DevEco Studio 内置 hdc 的常见安装路径（macOS / Linux / Windows）。
pub fn deveco_default_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let exe = if cfg!(windows) { "hdc.exe" } else { "hdc" };
    if let Some(sdk) = std::env::var_os("DEVECO_SDK_HOME") {
        out.push(PathBuf::from(sdk).join("default/openharmony/toolchains").join(exe));
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME") {
            out.push(
                PathBuf::from(home).join(
                    "Library/Huawei/command-line-tools/sdk/default/openharmony/toolchains/hdc",
                ),
            );
        }
        for sdk in ["openharmony", "harmonyos", "HarmonyOS", "harmoneyos"] {
            out.push(PathBuf::from(format!(
                "/Applications/DevEco-Studio.app/Contents/sdk/default/{sdk}/toolchains/hdc"
            )));
        }
        out.push(PathBuf::from("/Applications/DevEco-Studio.app/Contents/tools/hdc"));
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
    fn verbose_selection_never_picks_an_arbitrary_device() {
        let raw = "one USB Connected usb hdc\ntwo USB Connected usb hdc\nthree USB Unauthorized usb\nfour USB Offline usb";
        let targets = parse_targets(raw).unwrap();
        assert_eq!(select_target(&targets, None).unwrap_err().kind, FailureKind::DeviceAmbiguous);
        assert_eq!(select_target(&targets, Some("two")).unwrap(), "two");
        assert_eq!(
            select_target(&targets, Some("three")).unwrap_err().kind,
            FailureKind::DeviceUnauthorized
        );
        assert_eq!(
            select_target(&targets, Some("four")).unwrap_err().kind,
            FailureKind::DeviceOffline
        );
        assert_eq!(
            select_target(&targets, Some("absent")).unwrap_err().kind,
            FailureKind::NoDevice
        );
        assert_eq!(select_target(&parse_targets("one").unwrap(), None).unwrap(), "one");
        assert!(parse_targets("[Empty]").unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn blocked_command_expires_and_large_dumps_are_complete() {
        let err =
            bounded_output(Command::new("sleep").arg("5"), Duration::from_millis(40)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let out = bounded_output(
            Command::new("head").args(["-c", "150000", "/dev/zero"]),
            Duration::from_secs(3),
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 150000);
    }

    #[test]
    fn deveco_paths_nonempty_on_supported_platform() {
        if cfg!(any(target_os = "macos", target_os = "windows", target_os = "linux")) {
            assert!(!deveco_default_paths().is_empty());
        }
    }
}

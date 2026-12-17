//! dev_deploy 一键闭环：hvigorw 构建 → hdc 安装 → aa 启动 → 等待首屏 → 聚合报错。
//!
//! 这是「开发调试一体化」的核心：AI 改完代码后一条命令拿到
//! 构建/安装/启动/首屏/报错 的完整结论，失败自动附上日志与崩溃栈。

use crate::error::{FailureKind, HmError};
use crate::device::Device;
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
pub fn deploy<'a>(
    project_root: &Path,
    hdc: &Hdc,
    target: Option<&str>,
    bundle: &str,
    ability: impl Into<Option<&'a str>>,
    timeout_ms: u64,
) -> Result<DeployReport, HmError> {
    deploy_project(project_root, hdc, target, DeployOptions { bundle, ability: ability.into(),
        timeout_ms, hap: None }, &|| Ok(()))
}

pub struct DeployOptions<'a> {
    pub bundle: &'a str,
    pub ability: Option<&'a str>,
    pub timeout_ms: u64,
    pub hap: Option<&'a Path>,
}

pub fn deploy_project(project_root: &Path, hdc: &Hdc, target: Option<&str>, options: DeployOptions<'_>,
                      guard: &dyn Fn() -> Result<(), HmError>) -> Result<DeployReport, HmError> {
    let DeployOptions { bundle, ability, timeout_ms, hap } = options;
    if bundle.trim().is_empty() {
        return Err(HmError::invalid_action("需要调试应用的 bundleName。", "查看工程的 AppScope/app.json5。"));
    }
    guard()?;
    let mut steps: Vec<StepReport> = Vec::new();

    // 1. 构建
    let hap = match build(project_root, hap) {
        Ok(p) => {
            steps.push(StepReport {
                step: "build".into(),
                ok: true,
                detail: p.display().to_string(),
            });
            p
        }
        Err(e) => {
            steps.push(StepReport { step: "build".into(), ok: false, detail: e.detail.clone() });
            return Ok(DeployReport {
                ok: false,
                steps,
                first_screen: None,
                hap_path: None,
                logs: None,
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
    guard()?;
    match hdc.run(&install_refs).and_then(|output| {
        if output.to_ascii_lowercase().contains("install bundle successfully") { Ok(()) }
        else { Err(HmError::new(FailureKind::InstallFailed, "设备没有确认 HAP 安装成功。",
            "检查设备授权、调试签名和 SDK 版本，再核实已安装应用。", output.trim())) }
    }) {
        Ok(_) => steps.push(StepReport {
            step: "install".into(),
            ok: true,
            detail: hap.display().to_string(),
        }),
        Err(e) => {
            steps.push(StepReport { step: "install".into(), ok: false, detail: e.detail.clone() });
            return Ok(DeployReport {
                steps,
                ok: false,
                first_screen: None,
                hap_path: Some(hap.display().to_string()),
                logs: Some(hilog::collect_for_unverified_app(hdc, target)),
            });
        }
    }

    // 3. 启动
    let driver = crate::driver::UiDriver::new(hdc, target);
    let entry = match ability {
        Some(name) => Ok(name.to_owned()),
        None => driver.main_ability(bundle),
    };
    match entry.and_then(|name| { guard()?; driver.launch(bundle, &name).map(|_| name) }) {
        Ok(name) => steps.push(StepReport {
            step: "start".into(),
            ok: true,
            detail: format!("{bundle}/{name}"),
        }),
        Err(e) => {
            steps.push(StepReport { step: "start".into(), ok: false, detail: e.detail.clone() });
            return Ok(DeployReport {
                steps,
                ok: false,
                first_screen: None,
                hap_path: Some(hap.display().to_string()),
                logs: Some(hilog::collect_for_unverified_app(hdc, target)),
            });
        }
    }

    // 桌面和跳转前的旧页面也能读屏；只有目标包的布局可作启动凭据。
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut first_screen = None;
    loop {
        if let Ok(layout) = driver.read_layout() {
            if layout.bundle.as_deref() == Some(bundle) {
                first_screen = Some(layout.elements.len());
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    // 5. 聚合日志与崩溃栈（未核实具体进程实例时仅报告范围、计数和缺口）。
    let logs = Some(hilog::collect_for_unverified_app(hdc, target));
    if first_screen.is_none() {
        steps.push(StepReport {
            step: "first_screen".into(),
            ok: false,
            detail: "超时未读到首屏".into(),
        });
    }

    let ok = first_screen.is_some();
    Ok(DeployReport { steps, ok, first_screen, hap_path: Some(hap.display().to_string()), logs })
}

/// hvigorw 构建，返回 .hap 产物路径。
fn build(root: &Path, requested: Option<&Path>) -> Result<PathBuf, HmError> {
    let mut command = if cfg!(windows) && root.join("hvigorw.bat").is_file() {
        Command::new(root.join("hvigorw.bat").canonicalize().map_err(HmError::from_io)?)
    } else if !cfg!(windows) && root.join("hvigorw").is_file() {
        let mut wrapper = Command::new("sh");
        wrapper.arg("./hvigorw");
        wrapper
    } else if root.join("build-profile.json5").is_file() {
        let exe = if cfg!(windows) { "hvigorw.bat" } else { "hvigorw" };
        // GUI 客户端启动的 MCP 常常没有交互式 shell 的 PATH。
        let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p)
            .map(|dir| dir.join(exe)).find(|p| p.is_file()));
        let sdk_tool = std::env::var_os("DEVECO_SDK_HOME").map(PathBuf::from)
            .and_then(|p| p.parent().map(|p| p.join("bin").join(exe))).filter(|p| p.is_file());
        let mac_tool = std::env::home_dir().map(|p| p.join("Library/Huawei/command-line-tools/bin").join(exe))
            .filter(|p| cfg!(target_os="macos") && p.is_file());
        Command::new(on_path.or(sdk_tool).or(mac_tool).unwrap_or_else(|| PathBuf::from(exe)))
    } else {
        return Err(HmError::new(
            FailureKind::BuildFailed,
            "未找到 HarmonyOS 工程入口。",
            "让 --project 指向含 hvigorw 或 build-profile.json5 的目录。",
            format!("已尝试：{}", root.display()),
        ));
    };
    let out =
        command.arg("assembleHap").arg("--no-daemon").current_dir(root).output().map_err(|e| {
            HmError::new(
                FailureKind::BuildFailed,
                "无法运行 hvigorw。",
                "检查工程根目录，使用独立命令行工具时将其 bin 目录加入 PATH。",
                e.to_string(),
            )
        })?;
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
    if let Some(path) = requested {
        let path = root.join(path);
        if path.is_file() && path.extension().is_some_and(|e| e == "hap") { return Ok(path); }
        return Err(HmError::new(FailureKind::BuildFailed, "指定的 HAP 不存在。",
            "传入相对工程根目录或绝对的 .hap 路径。", path.display().to_string()));
    }
    let mut candidates = Vec::new();
    collect_haps(&root.join("build"), &mut candidates);
    for entry in std::fs::read_dir(root).map_err(HmError::from_io)?.flatten() {
        let module = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) && module.file_name().is_some_and(|n| n != "build" && n != "oh_modules") {
            collect_haps(&module.join("build"), &mut candidates);
        }
    }
    candidates.sort();
    let signed = |p: &Path| p.file_stem().is_some_and(|n| n.to_string_lossy().ends_with("-signed"));
    if candidates.iter().any(|p| signed(p)) { candidates.retain(|p| signed(p)); }
    if candidates.len() == 1 { return Ok(candidates.remove(0)); }
    let detail = candidates.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
    Err(HmError::new(FailureKind::BuildFailed, "构建完成，无法唯一确定待安装的 HAP。",
        "确认签名产物，使用 --hap 或 MCP 的 hap 字段指定文件。", format!("工程 {}\n{detail}",root.display())))
}

/// 递归查找第一个 .hap 产物。
fn collect_haps(dir: &Path, result: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(ty) = entry.file_type() else { continue };
        if ty.is_dir() { collect_haps(&p, result); }
        else if ty.is_file() && p.extension().is_some_and(|e| e == "hap") {
            result.push(p);
        }
    }
}

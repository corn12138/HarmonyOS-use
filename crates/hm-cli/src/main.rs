//! hmos CLI：doctor / elements / tap / text / key / screenshot / logs / deploy / lease。

use clap::{Parser, Subcommand};
use hm_core::error::HmError;
use hm_core::hdc::Hdc;
use hm_core::lease::LeaseManager;
use hm_core::session::Session;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "hmos", version, about = "HarmonyOS-use：鸿蒙 AI 开发调试一体化工具")]
struct Cli {
    /// 输出 JSON（结构化）而非紧凑文本。
    #[arg(long, global = true)]
    json: bool,
    /// 目标设备序列号（默认设备）。
    #[arg(long, global = true)]
    target: Option<String>,
    /// 设备租约 owner 标识。
    #[arg(long, global = true, default_value = "cli")]
    owner: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 检测 hdc / 设备 / 授权 / uitest，输出可复制的修复命令。
    Doctor,
    /// 读屏并输出紧凑元素清单。
    Elements,
    /// 点击元素（ID 来自最近一次 elements）。
    Tap { element_id: String },
    /// 向输入框注入文本。
    Text { element_id: String, text: String },
    /// 系统按键：back / home。
    Key { name: String },
    /// 按需截图到本地。
    Screenshot { path: Option<String> },
    /// 聚合 hilog 错误与 faultlog 崩溃栈。
    Logs {
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// 一键构建 → 安装 → 启动 → 等首屏 → 聚合报错。
    Deploy {
        /// HarmonyOS 工程根目录（含 hvigorw）。
        #[arg(long)]
        project: String,
        #[arg(long)]
        bundle: String,
        #[arg(long, default_value = "EntryAbility")]
        ability: String,
        #[arg(long, default_value_t = 180_000)]
        timeout_ms: u64,
    },
    /// 设备租约：acquire / release。
    Lease {
        #[command(subcommand)]
        action: LeaseAction,
    },
}

#[derive(clap::Subcommand)]
enum LeaseAction {
    Acquire {
        #[arg(long, default_value_t = 300_000)]
        ttl_ms: u64,
    },
    Release,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            if cli.json {
                println!("{}", e.to_json());
            } else {
                eprintln!("{} 下一步：{}", e.headline, e.next_step);
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<String, HmError> {
    match &cli.cmd {
        Cmd::Doctor => {
            let report = hm_core::doctor::run(None);
            if cli.json {
                serde_json::to_string_pretty(&report).map_err(HmError::from_json)
            } else {
                Ok(report.render())
            }
        }
        Cmd::Elements => with_session(cli, |sess, hdc| {
            let id = sess.snapshot(&hdc)?;
            let snap = sess.get(&id).ok_or_else(|| HmError::snapshot_unknown(&id))?;
            Ok(format!("snapshot={id}\n{}", Session::compact(snap)))
        }),
        Cmd::Tap { element_id } => with_session(cli, |sess, hdc| {
            // CLI 一次性会话：以当前布局为准，ID 即 fresh 快照内的元素。
            let snap_id = sess.snapshot(&hdc)?;
            let res = sess.tap(&hdc, &snap_id, element_id);
            Ok(action_text(&res))
        }),
        Cmd::Text { element_id, text } => with_session(cli, |sess, hdc| {
            let snap_id = sess.snapshot(&hdc)?;
            let res = sess.type_text(&hdc, &snap_id, element_id, text);
            Ok(action_text(&res))
        }),
        Cmd::Key { name } => with_session(cli, |sess, hdc| {
            let driver = hm_core::driver::UiDriver::new(&hdc, sess.target.as_deref());
            match name.as_str() {
                "back" => driver.key_back()?,
                "home" => driver.key_home()?,
                other => {
                    return Err(HmError::new(
                        hm_core::error::FailureKind::Json,
                        format!("未知按键 {other}。"),
                        "支持 back / home。",
                        String::new(),
                    ))
                }
            }
            let obs = sess.observe_public(&hdc, &[]);
            Ok(format!("按键已注入。snapshot={} elements={}", obs.snapshot, obs.element_count))
        }),
        Cmd::Screenshot { path } => {
            let hdc = Hdc::detect()?;
            let target = cli.target.clone();
            let path = path
                .clone()
                .unwrap_or_else(|| format!("hmos-{}.png", now_ms()));
            hm_core::driver::UiDriver::new(&hdc, target.as_deref()).screen_cap(&path)?;
            Ok(format!("截图已保存：{path}"))
        }
        Cmd::Logs { limit } => {
            let hdc = Hdc::detect()?;
            let report = hm_core::hilog::collect(&hdc, cli.target.as_deref(), *limit)?;
            if report.is_clean() {
                return Ok("日志干净：无错误级输出，无崩溃文件。".to_string());
            }
            Ok(report.compact())
        }
        Cmd::Deploy { project, bundle, ability, timeout_ms } => {
            let hdc = Hdc::detect()?;
            let report = hm_core::deploy::deploy(
                std::path::Path::new(project),
                &hdc,
                cli.target.as_deref(),
                bundle,
                ability,
                *timeout_ms,
            )?;
            if report.ok {
                Ok(report.headline())
            } else {
                Err(HmError::new(
                    hm_core::error::FailureKind::BuildFailed,
                    report.headline(),
                    "查看步骤详情与聚合日志后修复。",
                    serde_json::to_string(&report.steps).unwrap_or_default(),
                ))
            }
        }
        Cmd::Lease { action } => {
            let mgr = LeaseManager::new()?;
            let target = cli.target.clone().unwrap_or_else(|| "default".into());
            match action {
                LeaseAction::Acquire { ttl_ms } => {
                    let lease = mgr.acquire(&target, &cli.owner, *ttl_ms)?;
                    Ok(format!(
                        "租约已获取：owner={} target={} 剩余 {}ms",
                        lease.owner,
                        lease.target,
                        lease.remaining_ms()
                    ))
                }
                LeaseAction::Release => {
                    mgr.release(&target, &cli.owner)?;
                    Ok("租约已释放。".to_string())
                }
            }
        }
    }
}

fn with_session<F>(cli: &Cli, f: F) -> Result<String, HmError>
where
    F: FnOnce(&mut Session, &Hdc) -> Result<String, HmError>,
{
    let hdc = Hdc::detect()?;
    let mut sess = Session::new(&cli.owner, cli.target.as_deref());
    f(&mut sess, &hdc)
}

fn action_text(res: &hm_core::outcome::ActionResult) -> String {
    let mut lines = vec![format!(
        "{} -> {:?} (retry_safe={})",
        res.action, res.outcome_dbg(), res.retry_safe
    )];
    lines.push(res.headline.clone());
    if let Some(obs) = &res.observation {
        lines.push(format!(
            "snapshot={} elements={} added={} removed={}",
            obs.snapshot,
            obs.element_count,
            obs.added.len(),
            obs.removed.len()
        ));
    }
    lines.join("\n")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

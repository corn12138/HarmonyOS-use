//! hmos CLI：doctor / elements / act / tap / text / key / capabilities / flow / screenshot / logs / deploy / lease。

use clap::{Parser, Subcommand};
use hm_core::error::HmError;
use hm_core::hdc::Hdc;
use hm_core::lease::LeaseManager;
use hm_core::action::{self, Action, Target};
use hm_core::batch::run_batch;
use hm_core::driver::UiDriver;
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
    /// 读屏并输出紧凑元素清单（快照按 owner 落盘，供后续 tap/act 引用）。
    Elements,
    /// 执行一个或一批动作：JSON 对象 / 数组 / {"steps":[...]}；传 `-` 从 stdin 读。
    Act { steps: String },
    /// 列出全部动作与字段（action_schema）。
    Capabilities,
    /// 点击最近一次 elements 快照里的元素；界面漂移即拒绝。
    Tap { element_id: String },
    /// 向最近一次 elements 快照里的输入框注入文本。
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
    /// 保存的动作序列：list / info / validate / run。
    Flow {
        #[command(subcommand)]
        action: FlowAction,
    },
}

#[derive(clap::Subcommand)]
enum FlowAction {
    /// 列出 flow 仓库（HMOS_USE_FLOWS_DIR 或 ~/.hmos-use/flows）。
    List {
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        category: Option<String>,
    },
    /// 查看 flow 元信息与步骤清单。
    Info { flow: String },
    /// 离线校验 flow 文件，打印步骤计划。
    Validate { flow: String },
    /// 运行 flow；事件以 JSON 行输出到 stderr，并写入运行目录的 events.jsonl。
    Run {
        /// `<category>/<slug>` 或 JSON 文件路径。
        flow: String,
        /// 输入值，可重复：--input nick=Ann
        #[arg(long = "input", value_parser = parse_kv)]
        inputs: Vec<(String, String)>,
        /// 从第 N 步开始（含）。
        #[arg(long, default_value_t = 1)]
        from: usize,
        /// 到第 M 步结束（含）。
        #[arg(long)]
        to: Option<usize>,
        /// 只打印计划，不连接设备。
        #[arg(long)]
        dry_run: bool,
        /// risk=side_effect 的 flow 必须显式确认。
        #[arg(long)]
        confirm: bool,
        /// 同时放大 wait_for 超时、pause 与 settle_ms；真机建议 2。
        #[arg(long, default_value_t = 1.0)]
        timeout_scale: f64,
        /// 跳过开跑前的读屏检查。
        #[arg(long)]
        no_preflight: bool,
        /// 每步结束后截图到运行目录。
        #[arg(long)]
        screenshot_each: bool,
    },
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| format!("期望 name=value，收到 \"{s}\""))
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
        Cmd::Elements => with_session(cli, |sess, dev| {
            let id = sess.snapshot(dev)?;
            let snap = sess.get(&id).ok_or_else(|| HmError::snapshot_unknown(&id))?;
            Ok(format!("snapshot={id}\n{}", Session::compact(snap)))
        }),
        Cmd::Capabilities => {
            let caps = serde_json::json!({ "action_schema": action::action_schema() });
            serde_json::to_string_pretty(&caps).map_err(HmError::from_json)
        }
        Cmd::Act { steps: input } => {
            let raw = if input == "-" {
                let mut buf = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf).map_err(HmError::from_io)?;
                buf
            } else {
                input.clone()
            };
            let v: serde_json::Value = serde_json::from_str(&raw).map_err(HmError::from_json)?;
            let steps = action::parse_steps(&v)?;
            run_steps(cli, &steps)
        }
        Cmd::Tap { element_id } => {
            let snapshot = latest_snapshot(cli)?;
            run_steps(cli, &[Action::Tap(Target::Ref { snapshot, element: element_id.clone() })])
        }
        Cmd::Text { element_id, text } => {
            let snapshot = latest_snapshot(cli)?;
            let target = Some(Target::Ref { snapshot, element: element_id.clone() });
            run_steps(cli, &[Action::Type { text: text.clone(), target }])
        }
        Cmd::Key { name } => {
            let a = match name.as_str() {
                "back" => Action::Back,
                "home" => Action::Home,
                other => {
                    return Err(HmError::invalid_action(format!("未知按键 {other}，支持 back / home。"), ""))
                }
            };
            run_steps(cli, &[a])
        }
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
        Cmd::Flow { action } => run_flow_cmd(cli, action),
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

fn run_flow_cmd(cli: &Cli, action: &FlowAction) -> Result<String, HmError> {
    use hm_core::flow::{plan_text, run_flow, validate, FlowStore, RunOptions};
    let store = FlowStore::open()?;
    match action {
        FlowAction::List { app, category } => {
            let entries = store.list(app.as_deref(), category.as_deref());
            if cli.json {
                return serde_json::to_string_pretty(&entries).map_err(HmError::from_json);
            }
            if entries.is_empty() {
                return Ok(format!("没有 flow（目录：{}）", store.dir.display()));
            }
            Ok(entries
                .iter()
                .map(|e| match &e.invalid {
                    Some(why) => format!("{}  INVALID: {why}", e.id),
                    None => format!(
                        "{}  \"{}\"  app={} risk={} steps={}",
                        e.id,
                        e.name,
                        e.app.as_deref().unwrap_or("-"),
                        e.risk.as_str(),
                        e.steps
                    ),
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        FlowAction::Info { flow } | FlowAction::Validate { flow } => {
            let (id, f) = store.load(flow)?;
            let steps = validate(&f)?;
            let mut out = vec![format!("{id}: \"{}\" — {} 步，校验通过", f.name, steps.len())];
            if matches!(action, FlowAction::Info { .. }) {
                if !f.description.is_empty() {
                    out.push(f.description.clone());
                }
                out.push(format!("app={} risk={}", f.app.as_deref().unwrap_or("-"), f.risk.as_str()));
                for (k, v) in &f.inputs {
                    out.push(format!("input {k}: {}", v.description));
                }
            }
            out.push(plan_text(&steps, 1, steps.len()));
            Ok(out.join("\n"))
        }
        FlowAction::Run { flow, inputs, from, to, dry_run, confirm, timeout_scale, no_preflight, screenshot_each } => {
            let (id, f) = store.load(flow)?;
            let steps = validate(&f)?;
            if *dry_run {
                return Ok(format!("dry-run {id}（不连接设备）\n{}", plan_text(&steps, *from, to.unwrap_or(steps.len()))));
            }
            let opts = RunOptions {
                from: *from,
                to: *to,
                confirm: *confirm,
                timeout_scale: *timeout_scale,
                preflight: !no_preflight,
                screenshot_each: *screenshot_each,
                inputs: inputs.iter().cloned().collect(),
            };
            let run_dir = FlowStore::new_run_dir(&id)?;
            let mut ok = true;
            let text = with_session(cli, |sess, dev| {
                let report = run_flow(&id, &f, &steps, &opts, sess, dev, &sleep_ms, &run_dir, &mut |ev| {
                    eprintln!("{ev}");
                })?;
                ok = report.ok;
                if cli.json {
                    serde_json::to_string_pretty(&report).map_err(HmError::from_json)
                } else {
                    Ok(report.compact())
                }
            })?;
            if !ok {
                println!("{text}");
                std::process::exit(2);
            }
            Ok(text)
        }
    }
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

/// 加载该 owner 落盘的会话，执行后写回，保证跨进程的快照引用有效。
fn with_session<F>(cli: &Cli, f: F) -> Result<String, HmError>
where
    F: FnOnce(&mut Session, &UiDriver) -> Result<String, HmError>,
{
    let hdc = Hdc::detect()?;
    let dev = UiDriver::new(&hdc, cli.target.as_deref());
    let mut sess = Session::load(&cli.owner, cli.target.as_deref());
    let out = f(&mut sess, &dev);
    sess.save()?;
    out
}

fn latest_snapshot(cli: &Cli) -> Result<String, HmError> {
    Session::load(&cli.owner, cli.target.as_deref())
        .latest()
        .map(|s| s.id.clone())
        .ok_or_else(|| HmError::snapshot_unknown("(无)"))
}

fn run_steps(cli: &Cli, steps: &[Action]) -> Result<String, HmError> {
    let mut failed = false;
    let text = with_session(cli, |sess, dev| {
        let report = run_batch(sess, dev, steps, &|ms| std::thread::sleep(std::time::Duration::from_millis(ms)));
        failed = !report.ok;
        if cli.json {
            serde_json::to_string_pretty(&report).map_err(HmError::from_json)
        } else {
            Ok(report.compact())
        }
    })?;
    if failed {
        // 失败的批次仍要把报告打到 stdout（含续跑提示），退出码由 main 置为非零。
        println!("{text}");
        std::process::exit(2);
    }
    Ok(text)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

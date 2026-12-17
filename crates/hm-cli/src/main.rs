//! hmos CLI：doctor / elements / act / tap / text / key / capabilities / flow / screenshot / logs / deploy / lease。

mod setup;

use clap::{Parser, Subcommand};
use hm_core::error::HmError;
use hm_core::hdc::Hdc;
use hm_core::lease::LeaseManager;
use hm_core::action::{self, Action, Target};
use hm_core::batch::{run_configured, BatchOptions};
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
    /// 为选定的 AI 客户端注册本机 MCP 服务。
    Setup {
        #[arg(value_enum)]
        client: setup::Client,
        /// 仅输出配置片段。
        #[arg(long)]
        print: bool,
        /// 客户端配置文件路径，默认使用该客户端的用户级配置。
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    },
    /// 检测 hdc / 设备 / 授权 / uitest，输出可复制的修复命令。
    Doctor,
    /// 同一台手机优先 USB，拔线后通过已核验的 Wi-Fi 继续连接。
    Link {
        #[command(subcommand)]
        action: LinkAction,
    },
    /// 控制本机正在运行的 Mirror Lab 预览，不启动投屏或读取图像。
    Mirror {
        #[arg(value_parser = ["status", "reset-stats", "stop"])]
        op: String,
    },
    /// 读屏并输出紧凑元素清单（快照按 owner 落盘，供后续 tap/act 引用）。
    Elements {
        /// 只返回与这个快照相比有变动的行；快照过期时返回完整结果。
        #[arg(long)]
        since: Option<String>,
        /// 按文字、提示、标识或控件类型筛选。元素 ID 保留在原快照中。
        #[arg(long)]
        query: Option<String>,
        /// 只返回快照、控件 ID、类型和标签等摘要。
        #[arg(long)]
        brief: bool,
    },
    /// 从当前手机画面读取文字及位置。传 --image 可离线识别 PNG。
    ReadText {
        /// 识别区域相对原屏的左、上、宽、高比例，例如 0.1,0.05,0.6,0.08。
        #[arg(long, value_parser = parse_crop)]
        crop: Option<[f64; 4]>,
        /// 仅返回含此文本的行。省略时返回区域内所有识别行。
        #[arg(long)]
        query: Option<String>,
        /// 要求整行与 query 一致。
        #[arg(long)]
        exact: bool,
        /// 返回结果所需的最低 OCR 置信度，取值为 0 到 1。
        #[arg(long, default_value_t = 0.0)]
        min_confidence: f64,
        /// 在此毫秒数内继续采样，直到匹配 query。上限 30000。
        #[arg(long, default_value_t = 0)]
        wait_ms: u64,
        /// 从本机 PNG 读取一次，手机可以保持断开。
        #[arg(long)]
        image: Option<std::path::PathBuf>,
    },
    /// 查询已安装的应用包名。
    Apps {
        #[arg(long)]
        filter: Option<String>,
    },
    /// 查询安装版本、入口模块和 Ability，省略包名时查询前台应用。
    AppInfo { bundle: Option<String> },
    /// 依次停止、启动、核对前台。若中途失败，报告保留已生效的步数。
    Restart {
        bundle: String,
        #[arg(long)]
        ability: Option<String>,
    },
    /// 执行一个或一批动作：JSON 对象 / 数组 / {"steps":[...]}；传 `-` 从 stdin 读。
    Act { steps: String },
    /// 列出全部动作与字段（action_schema）。
    Capabilities,
    /// 点击最近一次 elements 快照里的元素；界面漂移即拒绝。
    Tap { element_id: String },
    /// 向最近一次 elements 快照里的输入框注入文本。
    Text { element_id: String, text: String },
    /// 系统按键：back / home / enter / recents。
    Key { name: String },
    /// 按需截图到本地。
    Screenshot {
        path: Option<String>,
        #[arg(long)]
        max_width: Option<u32>,
        /// x,y,w,h，相对原图的比例。
        #[arg(long, value_parser = parse_crop)]
        crop: Option<[f64; 4]>,
    },
    /// 聚合 hilog 错误与 faultlog 崩溃栈。
    Logs {
        #[arg(long, allow_hyphen_values = true)]
        pid: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        since_ms: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        until_ms: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        limit: Option<String>,
    },
    /// 一键构建 → 安装 → 启动 → 等首屏 → 聚合报错。
    Deploy {
        /// HarmonyOS 工程根目录（含 hvigorw）。
        #[arg(long)]
        project: String,
        /// 多模块工程的签名 HAP 路径，相对工程根目录或绝对路径。
        #[arg(long)]
        hap: Option<std::path::PathBuf>,
        #[arg(long)]
        bundle: String,
        #[arg(long)]
        ability: Option<String>,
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
    /// 从最近一次或指定的运行读取失败步骤、耗时、续跑状态及只读复测比对。
    Report {
        flow: String,
        /// 指定运行编号（省略时取最近一次运行）。
        #[arg(long)]
        run: Option<String>,
        /// 与指定基线运行编号做只读同条件比对。
        #[arg(long)]
        compare_to: Option<String>,
        /// 返回带证据编号的精简诊断。
        #[arg(long)]
        brief: bool,
        /// 补查已核实运行中的一条证据。
        #[arg(long, requires = "run", conflicts_with_all = ["brief", "compare_to"])]
        evidence_seq: Option<u64>,
    },
    /// 快进已配置的 Git 仓库，普通本地目录重新索引。
    Update,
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
        /// 把本次运行的步骤也录进该 owner 的草稿（默认不录）。
        #[arg(long)]
        record_trail: bool,
        /// 独立诊断配置文件路径（JSON）。
        #[arg(long)]
        diagnose: Option<std::path::PathBuf>,
        /// 只返回精简诊断，完整报告仍留在本地。
        #[arg(long, requires = "diagnose", conflicts_with = "dry_run")]
        brief: bool,
    },
    /// 草稿录制：--reset 开始/清空，之后该 owner 成功的 act/tap/text/key 都会被记录；--out 导出。
    Draft {
        /// 清空并开始录制。
        #[arg(long)]
        reset: bool,
        /// 停止录制并删除草稿。
        #[arg(long, conflicts_with_all = ["reset", "out"])]
        stop: bool,
        /// 导出到文件；不给则打印到 stdout。
        #[arg(long)]
        out: Option<String>,
        /// flow 名称。
        #[arg(long, default_value = "draft")]
        name: String,
        /// 把录制时输入的原文写进 type 步（默认改为 input 引用，不导出原文）。
        #[arg(long)]
        keep_text: bool,
    },
    /// 校验后把 flow 文件发布到仓库。
    Publish {
        /// 草稿或 flow 的 JSON 文件路径。
        file: String,
        /// 目标 ID：<category>/<slug>。
        #[arg(long = "as")]
        id: String,
        /// 同名 flow 已存在时覆盖。
        #[arg(long)]
        overwrite: bool,
    },
}

fn parse_crop(value: &str) -> Result<[f64; 4], String> {
    value
        .split(',')
        .map(|n| n.trim().parse::<f64>().map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?
        .try_into()
        .map_err(|_| "crop 需要 x,y,w,h 四个数".into())
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .ok_or_else(|| format!("期望 name=value，收到 \"{s}\""))
}

#[derive(clap::Subcommand)]
enum LinkAction {
    /// 用 USB 绑定当前手机并开启无线调试，已有绑定时重新检测地址。
    Enable,
    /// 检查当前传输路径，必要时重连已配对的无线目标。
    Status,
    /// 关闭为这台手机开启的无线调试并清理绑定。
    Disable,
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
    let mut cli = Cli::parse();
    match run(&mut cli) {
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

fn run(cli: &mut Cli) -> Result<String, HmError> {
    cli.target = cli.target.take().or_else(|| std::env::var("HMOS_TARGET").ok());
    let needs_target = match &cli.cmd {
        Cmd::Doctor | Cmd::Link { .. } | Cmd::Mirror { .. } | Cmd::Capabilities | Cmd::Setup { .. } => false,
        Cmd::ReadText { image, .. } => image.is_none(),
        Cmd::Flow { action } => {
            if let FlowAction::Run {
                flow,
                inputs,
                from,
                to,
                dry_run,
                confirm,
                timeout_scale,
                no_preflight,
                screenshot_each,
                record_trail,
                diagnose: Some(diag_path),
                ..
            } = action
            {
                let store = hm_core::flow::FlowStore::open()?;
                let (_id, f) = store.load(flow)?;
                let steps = hm_core::flow::validate(&f)?;
                let opts = hm_core::flow::RunOptions {
                    from: *from,
                    to: *to,
                    confirm: *confirm,
                    timeout_scale: *timeout_scale,
                    preflight: !no_preflight,
                    screenshot_each: *screenshot_each,
                    inputs: inputs.iter().cloned().collect(),
                };
                let case = hm_core::diagnose::DiagnoseCase::from_file(diag_path)?;
                case.validate_for_flow(&f, &steps, &opts, *record_trail, &cli.owner)?;
                let _ = dry_run;
            }
            matches!(action, FlowAction::Run { dry_run: false, .. })
        }
        Cmd::Lease { .. } => cli.target.is_none(),
        _ => true,
    };
    if let Cmd::Logs { pid, since_ms, until_ms, limit } = &cli.cmd {
        hm_core::hilog::LogQuery::from_cli(
            pid.as_deref(),
            since_ms.as_deref(),
            until_ms.as_deref(),
            limit.as_deref(),
        )?;
    }
    if needs_target {
        cli.target = Some(Hdc::detect()?.select_target(cli.target.as_deref())?);
    } else if matches!(cli.cmd, Cmd::Lease { .. }) {
        cli.target = cli.target.as_deref().map(hm_core::transport::canonical_target).transpose()?;
    }
    match &cli.cmd {
        Cmd::Mirror { op } => Ok(hm_core::mirror::control(op)?.to_string()),
        Cmd::Link { action } => {
            let hdc = Hdc::detect()?;
            let target = cli.target.as_deref();
            let report = match action {
                LinkAction::Enable => hm_core::transport::enable(&hdc, target, &cli.owner)?,
                LinkAction::Status => hm_core::transport::status(&hdc, target)?,
                LinkAction::Disable => hm_core::transport::disable(&hdc, target, &cli.owner)?,
            };
            if cli.json {
                serde_json::to_string_pretty(&report).map_err(HmError::from_json)
            } else {
                let route = match report.transport {
                    Some(hm_core::hdc::Transport::Usb) => "USB",
                    Some(hm_core::hdc::Transport::Tcp) => "TCP",
                    Some(_) => "其他",
                    None => "未检测",
                };
                Ok(format!("自动切换{}，当前路径 {route}{}",
                    if report.enabled { "已启用" } else { "已关闭" },
                    if report.wifi_verified { "，Wi-Fi 已核验" } else { "" }))
            }
        }
        Cmd::Setup { client, print, config } => setup::configure(*client, *print, config.as_deref()),
        Cmd::Doctor => {
            let report = hm_core::doctor::run(cli.target.as_deref());
            if cli.json {
                serde_json::to_string_pretty(&report).map_err(HmError::from_json)
            } else {
                Ok(report.render())
            }
        }
        Cmd::Elements {
            since,
            query,
            brief,
        } => with_session(cli, |sess, dev| {
            let read = sess.read_matching(dev, since.as_deref(), query.as_deref())?;
            if *brief {
                Ok(if cli.json {
                    read.brief().to_string()
                } else {
                    read.brief_text()
                })
            } else if cli.json {
                serde_json::to_string(&read).map_err(HmError::from_json)
            } else {
                Ok(read.compact())
            }
        }),
        Cmd::ReadText {
            crop,
            query,
            exact,
            min_confidence,
            wait_ms,
            image,
        } => {
            let opts = hm_core::read_text::TextOptions {
                crop: *crop,
                query: query.clone(),
                exact: *exact,
                min_confidence: *min_confidence,
                wait_ms: *wait_ms,
            };
            opts.validate()?;
            let result = if let Some(path) = image {
                if *wait_ms != 0 {
                    return Err(HmError::invalid_action(
                        "--image 只识别静态图片。",
                        "移除 --wait-ms。",
                    ));
                }
                hm_core::read_text::read(&opts, || std::fs::read(path).map_err(HmError::from_io))?
            } else {
                let hdc = Hdc::detect()?;
                let dev = UiDriver::new(&hdc, cli.target.as_deref());
                hm_core::read_text::read(&opts, || dev.capture_png())?
            };
            serde_json::to_string(&result).map_err(HmError::from_json)
        }
        Cmd::Restart { bundle, ability } => run_steps(
            cli,
            &[
                Action::StopApp { app: bundle.clone() },
                Action::LaunchApp { app: bundle.clone(), ability: ability.clone() },
                Action::WaitFor {
                    expect: action::Expect { app: Some(bundle.clone()), ..Default::default() },
                    timeout_ms: action::WAIT_DEFAULT_MS,
                    poll_ms: 300,
                },
            ],
        ),
        Cmd::Apps { filter } => {
            let names =
                hm_core::apps::list(&Hdc::detect()?, cli.target.as_deref(), filter.as_deref())?;
            if cli.json {
                serde_json::to_string(&names).map_err(HmError::from_json)
            } else {
                Ok(names.join("\n"))
            }
        }
        Cmd::AppInfo { bundle } => {
            let hdc = Hdc::detect()?;
            let info = UiDriver::new(&hdc, cli.target.as_deref()).app_info(bundle.as_deref())?;
            if cli.json {
                serde_json::to_string(&info).map_err(HmError::from_json)
            } else {
                Ok(info.compact())
            }
        }
        Cmd::Capabilities => {
            let caps = action::capabilities();
            serde_json::to_string_pretty(&caps).map_err(HmError::from_json)
        }
        Cmd::Act { steps: input } => {
            let raw = if input == "-" {
                let mut buf = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)
                    .map_err(HmError::from_io)?;
                buf
            } else {
                input.clone()
            };
            let v: serde_json::Value = serde_json::from_str(&raw).map_err(HmError::from_json)?;
            let steps = action::parse_steps(&v)?;
            run_steps_configured(cli, &steps, BatchOptions::parse(&v)?)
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
                "enter" => Action::Enter,
                "recents" => Action::Recents,
                other => {
                    return Err(HmError::invalid_action(
                        format!("未知按键 {other}，支持 back / home / enter / recents。"),
                        "",
                    ))
                }
            };
            run_steps(cli, &[a])
        }
        Cmd::Screenshot { path, max_width, crop } => {
            let hdc = Hdc::detect()?;
            let target = cli.target.clone();
            let options =
                hm_core::screenshot::ScreenshotOptions { crop: *crop, max_width: *max_width };
            let bytes = UiDriver::new(&hdc, target.as_deref()).screenshot_png(options)?;
            let saved = match path {
                Some(path) => {
                    let path = std::path::Path::new(path);
                    hm_core::screenshot::save(path, &bytes)?;
                    path.to_owned()
                }
                None => hm_core::screenshot::save_new_in(std::path::Path::new("."), &bytes)?,
            };
            Ok(format!("截图已保存：{}", saved.display()))
        }
        Cmd::Logs { pid, since_ms, until_ms, limit } => {
            let query = hm_core::hilog::LogQuery::from_cli(
                pid.as_deref(),
                since_ms.as_deref(),
                until_ms.as_deref(),
                limit.as_deref(),
            )?;
            let hdc = Hdc::detect()?;
            let report = hm_core::hilog::collect_with_query(&hdc, cli.target.as_deref(), &query)?;
            let out = if cli.json {
                serde_json::to_string_pretty(&report).map_err(HmError::from_json)?
            } else {
                report.compact()
            };
            if report.all_unavailable() {
                println!("{out}");
                std::process::exit(2);
            }
            Ok(out)
        }
        Cmd::Deploy { project, bundle, ability, timeout_ms, hap } => {
            let hdc = Hdc::detect()?;
            let session = Session::new(&cli.owner, cli.target.as_deref());
            let options = hm_core::deploy::DeployOptions { bundle, ability: ability.as_deref(), timeout_ms:*timeout_ms, hap:hap.as_deref() };
            let report = hm_core::deploy::deploy_project(std::path::Path::new(project), &hdc, cli.target.as_deref(),
                options, &|| session.guard_lease())?;
            if cli.json {
                let data = serde_json::to_string_pretty(&report).map_err(HmError::from_json)?;
                if !report.ok { println!("{data}"); std::process::exit(2) }
                return Ok(data);
            }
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
    use hm_core::draft::{DraftLog, ExportOptions};
    use hm_core::flow::{parse_flow, plan_text, run_flow, validate, FlowStore, RunOptions};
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
        FlowAction::Report {
            flow,
            run,
            compare_to,
            brief,
            evidence_seq,
        } => {
            let report = store.report(flow, run.as_deref(), compare_to.as_deref())?;
            if *brief {
                Ok(hm_core::brief::report(&report).to_string())
            } else if let Some(seq) = evidence_seq {
                Ok(hm_core::brief::evidence(&report, *seq)?.to_string())
            } else {
                serde_json::to_string_pretty(&report).map_err(HmError::from_json)
            }
        }
        FlowAction::Update => {
            serde_json::to_string_pretty(&store.update()?).map_err(HmError::from_json)
        }
        FlowAction::Info { flow } | FlowAction::Validate { flow } => {
            let (id, f) = store.load(flow)?;
            let steps = validate(&f)?;
            let mut out = vec![format!("{id}: \"{}\" — {} 步，校验通过", f.name, steps.len())];
            if matches!(action, FlowAction::Info { .. }) {
                if !f.description.is_empty() {
                    out.push(f.description.clone());
                }
                out.push(format!(
                    "app={} risk={}",
                    f.app.as_deref().unwrap_or("-"),
                    f.risk.as_str()
                ));
                for (k, v) in &f.inputs {
                    out.push(format!("input {k}: {}", v.description));
                }
            }
            out.push(plan_text(&steps, 1, steps.len()));
            Ok(out.join("\n"))
        }
        FlowAction::Draft { reset, stop, out, name, keep_text } => {
            if *stop {
                return Ok(if DraftLog::stop(&cli.owner)? {
                    format!("已停止录制并删除 {} 的草稿。", cli.owner)
                } else {
                    format!("{} 没有在录制。", cli.owner)
                });
            }
            if *reset {
                DraftLog::start(&cli.owner)?;
                return Ok(format!(
                    "已开始为 owner={} 录制：之后用同一 --owner 执行的成功步骤都会记下；导出：hmos --owner {} flow draft --out draft.json",
                    cli.owner, cli.owner
                ));
            }
            let draft = DraftLog::active(&cli.owner).ok_or_else(|| {
                HmError::new(
                    hm_core::error::FailureKind::InvalidAction,
                    format!("owner={} 没有在录制。", cli.owner),
                    format!("先 `hmos --owner {} flow draft --reset` 开始录制。", cli.owner),
                    String::new(),
                )
            })?;
            let (flow, warnings) =
                draft.to_flow(&ExportOptions { name: name.clone(), keep_text: *keep_text })?;
            let body = serde_json::to_string_pretty(&flow).map_err(HmError::from_json)?;
            for w in &warnings {
                eprintln!("复查：{w}");
            }
            match out {
                Some(path) => {
                    std::fs::write(path, &body).map_err(HmError::from_io)?;
                    let steps = validate(&flow)?;
                    Ok(format!(
                        "草稿已导出：{path}（{} 步，{} 条需复查；risk 默认 navigation，会下单/发消息请改为 side_effect）\n{}",
                        steps.len(),
                        warnings.len(),
                        plan_text(&steps, 1, steps.len())
                    ))
                }
                None => Ok(body),
            }
        }
        FlowAction::Publish { file, id, overwrite } => {
            let raw = std::fs::read_to_string(file).map_err(HmError::from_io)?;
            let f = parse_flow(&raw)?;
            let path = store.publish(&f, id, *overwrite)?;
            Ok(format!("已发布 {id} → {}", path.display()))
        }
        FlowAction::Run {
            flow,
            inputs,
            from,
            to,
            dry_run,
            confirm,
            timeout_scale,
            no_preflight,
            screenshot_each,
            record_trail,
            diagnose,
            brief,
        } => {
            let (id, f) = store.load(flow)?;
            let steps = validate(&f)?;
            let opts = RunOptions {
                from: *from,
                to: *to,
                confirm: *confirm,
                timeout_scale: *timeout_scale,
                preflight: !no_preflight,
                screenshot_each: *screenshot_each,
                inputs: inputs.iter().cloned().collect(),
            };
            let diag_case = diagnose
                .as_deref()
                .map(hm_core::diagnose::DiagnoseCase::from_file)
                .transpose()?;
            if let Some(case) = &diag_case {
                case.validate_for_flow(&f, &steps, &opts, *record_trail, &cli.owner)?;
            }
            if *dry_run {
                return Ok(format!(
                    "dry-run {id}（不连接设备）\n{}",
                    plan_text(&steps, *from, to.unwrap_or(steps.len()))
                ));
            }
            let mut ok = true;
            let text = if let Some(case) = &diag_case {
                let hdc = Hdc::detect()?;
                let serial = hm_core::diagnose::preflight_lease_and_target(
                    &hdc,
                    cli.target.as_deref(),
                    &cli.owner,
                )?;
                let dev = UiDriver::new(&hdc, Some(&serial));
                let mut sess = Session::new(&cli.owner, Some(&serial));
                let run_dir = FlowStore::new_run_dir(&id)?;
                let ctx = hm_core::flow::DiagnoseRunCtx {
                    case,
                    hdc: Some(&hdc),
                    target: Some(&serial),
                };
                let report = hm_core::flow::run_flow_diagnosed(
                    &id,
                    &f,
                    &steps,
                    &opts,
                    Some(ctx),
                    None,
                    None,
                    &mut sess,
                    &dev,
                    &sleep_ms,
                    &run_dir,
                    &mut |ev| {
                        if !brief { eprintln!("{ev}"); }
                    },
                )?;
                ok = report.ok;
                if *brief {
                    hm_core::brief::report(&serde_json::json!(report)).to_string()
                } else if cli.json {
                    serde_json::to_string_pretty(&report).map_err(HmError::from_json)?
                } else {
                    report.compact()
                }
            } else {
                let run_dir = FlowStore::new_run_dir(&id)?;
                with_session(cli, |sess, dev| {
                    let report =
                        run_flow(&id, &f, &steps, &opts, sess, dev, &sleep_ms, &run_dir, &mut |ev| {
                            eprintln!("{ev}");
                        })?;
                    ok = report.ok;
                    if *record_trail {
                        DraftLog::record_if_active(&cli.owner, &report.replays);
                    }
                    if cli.json {
                        serde_json::to_string_pretty(&report).map_err(HmError::from_json)
                    } else {
                        Ok(report.compact())
                    }
                })?
            };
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
    let _lock = Session::lock_state(&cli.owner, cli.target.as_deref())?;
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
    run_steps_configured(cli, steps, BatchOptions::default())
}

fn run_steps_configured(
    cli: &Cli,
    steps: &[Action],
    options: BatchOptions,
) -> Result<String, HmError> {
    let mut failed = false;
    let brief = options.brief;
    let text = with_session(cli, |sess, dev| {
        let report = run_configured(sess, dev, steps, &sleep_ms, options);
        hm_core::draft::DraftLog::record_if_active(
            &cli.owner,
            report.steps.iter().filter_map(|s| s.replay.as_ref()),
        );
        failed = !report.ok;
        if brief {
            Ok(if cli.json {
                report.brief(sess).to_string()
            } else {
                report.brief_text(sess)
            })
        } else if cli.json {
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

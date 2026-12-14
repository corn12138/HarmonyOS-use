# HarmonyOS-use

鸿蒙 AI 开发调试一体化工具：让 AI Agent 用最少的 Token 驱动 HarmonyOS NEXT / OpenHarmony（API 12+）真机与模拟器，并把「写代码 → 部署 → 看报错」闭环成一条命令。

CLI 与 MCP 共用 Rust 控制内核，通过鸿蒙的 `hdc`、`bm`、`aa` 和 `uitest` 完成应用发现、快照读屏、批量动作和语义等待。控件定位、执行结果和恢复策略参考了 [android-use](https://github.com/leeguooooo/android-use/tree/3e05c7f64d032a0bc32e2db0357c084d5fdde344)。

## 安装

首次使用请看[使用规范](docs/使用规范.md)，包括 SDK、调试签名、USB 文件传输、手机授权、AI 客户端注册和部署排错。

macOS 和 Linux 可以一条命令安装预编译版本并注册 Codex。其他客户端可将末尾参数换成 `claude-code`、`claude-desktop`、`deepseek-harness` 或 `antigravity`。

~~~sh
curl -fsSL https://raw.githubusercontent.com/corn12138/HarmonyOS-use/v0.2.0-preview.3/install.sh | sh -s -- --client codex
~~~

Windows x64 使用 PowerShell。

~~~powershell
& ([scriptblock]::Create((Invoke-RestMethod 'https://raw.githubusercontent.com/corn12138/HarmonyOS-use/v0.2.0-preview.3/install.ps1'))) -Client codex
~~~

已安装 Rust 1.89 或更高版本的开发者，也可以从 Git 标签安装相同版本的 CLI 和 MCP。

```bash
cargo install --locked --git https://github.com/corn12138/HarmonyOS-use --tag v0.2.0-preview.3 hm-cli hm-mcp
hmos --version
hmos setup codex
```

连接手机时还需要 `hdc`，可通过华为命令行工具或 DevEco Studio 安装。连接并授权后运行 `hmos doctor` 检查。`hmos setup` 使用本次安装的 `hm-mcp` 绝对路径。macOS 和 Linux 预编译包默认安装在 `~/.local/bin`，Cargo 安装默认使用 `~/.cargo/bin`。[华为开发工具下载中心](https://developer.huawei.com/consumer/cn/download/)

## 快速开始

下面的示例从源码仓库根目录运行，使用上面安装的版本时可直接调用 `hmos` 和 `hm-mcp`。

```bash
cargo build --release --workspace --locked

# 1. 环境体检：自动探测 hdc（含 DevEco Studio 内置路径），直接输出可复制的修复命令
./target/release/hmos doctor

# 2. 读屏（紧凑文本，省上下文 Token）
./target/release/hmos elements
./target/release/hmos --json elements --since s1

# 查已安装的应用和实际启动入口
./target/release/hmos apps --filter tencent
./target/release/hmos app-info com.tencent.videohm

# 3. 防呆点击：引用上一次 elements 落盘的快照，界面漂移直接拒绝
./target/release/hmos tap e3

# 4. 注入文本
./target/release/hmos text e5 "hello"

# 4b. 批量动作 + 语义等待（字段见 `hmos capabilities`）
./target/release/hmos act '[{"type":"launch_app","app":"com.huawei.hmos.settings"},
  {"type":"wait_for","expect":{"app":"com.huawei.hmos.settings"},"timeout_ms":5000},
  {"type":"tap","label":"蓝牙"}]'

# 4c. Flow：保存的步骤序列，离线校验、按步回放、失败给出续跑步号
./target/release/hmos flow list
./target/release/hmos flow validate ./draft.json
./target/release/hmos flow run settings/bluetooth --timeout-scale 2
./target/release/hmos flow run demo/login --input user=ann --from 4
./target/release/hmos flow report demo/login

# 4d. 录制草稿：先开始录制，再正常操作，最后导出并发布
./target/release/hmos --owner rec flow draft --reset
./target/release/hmos --owner rec act '{"type":"tap","label":"设置"}'
./target/release/hmos --owner rec flow draft --out draft.json --name 打开设置
./target/release/hmos flow publish draft.json --as settings/open

# 5. 一键开发闭环：构建 → 安装 → 启动 → 等首屏 → 聚合 hilog 报错与 faultlog 崩溃栈
./target/release/hmos deploy --project /path/to/harmonyos-app --bundle com.example.app

# 6. 聚合日志
./target/release/hmos logs

# 7. MCP Server（供 AI 客户端接入）
./target/release/hm-mcp
```

从源码构建需要 Rust 1.89 或更高。macOS 上支持独立安装在 `~/Library/Huawei/command-line-tools` 的工具链。也可用 `HM_HDC_PATH` 指定 hdc。多台设备在线时用 `--target <序列号>` 或 `HMOS_TARGET` 选定目标。

### 在腾讯视频搜索《诛仙》

仓库带有可离线预览的搜索流程。它读取已安装应用的入口，等待首页的「搜索框」，定位当前可见的唯一 `TextInput`，输入片名后核对该控件的实际文本，再发送回车。输入框缺失、出现多个候选或读回的文字不符时，流程停在对应步骤。[搜索流程](examples/tencent-video/zhuxian.json)

```bash
./target/release/hmos flow run examples/tencent-video/zhuxian.json --dry-run
# 手机可供操作时运行
./target/release/hmos --owner video flow run examples/tencent-video/zhuxian.json
./target/release/hmos --owner video --json elements
```

腾讯视频真机使用预览版 1 搜索过《诛仙》。电视剧筛选返回《青云志》（又名《诛仙》）和《青云志2》，动漫筛选返回《诛仙 最终季》等条目。该机的搜索页使用自绘输入框，内置 Flow 在等待 `TextInput` 时停止。实际搜索通过预览版截图定位，点选输入法候选词，核对输入栏文字后提交。

## MCP 接入

`hm-mcp` 通过 stdio JSON-RPC 提供本地工具。当前预览版 `v0.2.0-preview.3` 提供 19 个工具，支持精简读屏、区域 OCR 和自绘界面的连续点击。

| 工具 | 用途 |
| --- | --- |
| `hm_status` | hdc/设备/租约状态 + 修复命令 |
| `hm_capabilities` | 全部动作类型与字段（action_schema） |
| `hm_apps`、`hm_app_info` | 过滤已安装包名，查看指定应用或前台应用的版本和启动入口 |
| `hm_elements` | 读屏并登记快照，`since` 返回变化行和已移除的 ID。开发版可用 `query` 筛选，`brief:true` 只发送一份可定位的文字行 |
| `hm_read_text` | 开发版对自绘界面按区域做本地 OCR，返回文字、置信度和原图像素框，可按关键词等待 |
| `hm_visual` | 取 JPEG 预览，在同一画面选多个目标。电脑按顺序点击，每步用新图核对，最后回传一张图和逐步耗时 |
| `hm_run_steps` | 批量执行点击、输入、滑动、导航、应用启停和条件等待，返回逐步结果与末尾观测 |
| `hm_screenshot` | 返回 PNG 图片，默认同时保存文件。支持 `save:false`、`max_width` 和相对原图的 `crop:[x,y,w,h]` |
| `hm_debug_logs` | hilog 错误 + faultlog 崩溃栈聚合 |
| `hm_dev_deploy` | 构建→安装→启动→等首屏→聚合报错 |
| `hm_flow_list` | 列出已保存的 flow |
| `hm_flow_info`、`hm_flow_report`、`hm_flow_update` | 查看步骤和输入、查最近运行结果、按需同步并索引流程库 |
| `hm_flow_run` | 运行 flow（inputs / from / to / confirm / dry_run） |
| `hm_flow_draft` | 草稿录制：reset 开始，不带参数导出 |
| `hm_flow_publish` | 校验后发布 flow 到仓库 |
| `hm_release` | 释放设备租约 |

按实际使用的客户端注册。下面两条命令分别显示 Codex 的 TOML 和 Claude Code 的 JSON 配置片段，去掉 `--print` 即可写入。

```sh
hmos setup codex --print
hmos setup claude-code --print
```

## 安全模型

- **快照绑定** 按元素 ID 操作时关联设备、owner 和快照。执行前重新读取界面，遇到应用切换、元素消失或身份有歧义时返回 `ui_drifted`。连续读取相同的布局会复用快照 ID。
- **控件定位** 依次尝试精确文本、提示、无障碍描述、组件标识和部分文字。多个同级候选返回 `ambiguous_element`。无标签输入框可单独按唯一的 `element_kind` 定位。精确核对输入值用 `expect.text`。
- **观测** 批次对象支持 `{"steps":[...],"observe":true,"settle_ms":1200}`。指定稳定等待后，连续两次布局一致才返回 `settled:true`。动作结果和观测错误分别报告。增量读屏基线过期、包名或屏幕尺寸变化时自动返回全量。
- **批次语义**：整批先校验，不合法则一条输入都不发；首个失败即停，区分 `completed` 与 `applied_actions`；已有变更生效时 `retry_safe=false` 并给出续跑步号。
- **绝不盲目重放**：断线、超时等不确定结果一律返回 `outcome: unknown` + `retry_safe: false`，由 Agent 先读屏再决策。
- **设备租约** 变更动作按实际设备序列号自动取得或续期五分钟租约。多个 CLI 操作者应各用自己的 `--owner`。MCP 每个进程有独立 owner，可用 `HMOS_OWNER` 指定，正常退出时释放。需要交还设备时可直接运行 `hmos --owner <name> lease release`。
- **失败现场** Flow 在失败时尽可能保存元素树、截图和日志，普通 `act` 则返回每一步的结果、续跑提示和末尾观测。

## Flow

Flow 存在 `~/.hmos-use/flows/<category>/<slug>.json`（`HMOS_USE_FLOWS_DIR` 可覆盖），每次运行写入 `~/.hmos-use/flow-runs/<flow>/<run-id>/`。

`hmos flow report <flow>` 从运行事件重建最近一次结果，中断的记录显示 `complete:false`。`hmos flow update` 对普通目录重新索引，对干净的 Git 仓库仅执行快进更新。设置 `HMOS_USE_FLOWS_REPO` 后，首次显式更新可克隆到尚不存在的流程目录。

```json
{
  "version": 1, "name": "登录", "app": "com.example.app", "category": "demo", "risk": "navigation",
  "inputs": { "user": { "description": "用户名" } },
  "steps": [
    { "kind": "launch_app", "app": "com.example.app" },
    { "kind": "wait_for", "expect": { "label": "登录" }, "timeout_ms": 10000 },
    { "kind": "mark", "name": "login_ready" },
    { "kind": "tap", "label": "跳过", "optional": true, "note": "广告页有时不出现" },
    { "kind": "type", "label": "请输入用户名", "input": "user" },
    { "kind": "tap", "label": "登录", "element_kind": "Button", "settle_ms": 1000 },
    { "kind": "screenshot", "name": "home" }
  ]
}
```

- 顶层字段封闭：`version, name, description, app, category, risk, locale, tags, inputs, example_inputs, verified_on, steps`，拼错即报错。
- 设备步与 `act` 共用动作定义，字段名使用 `kind`。运行器还支持 `pause`（≤ 60s）、`mark` 和按需读取设备图片的 `screenshot`。
- 每步可带 `note`、`optional`（只跳过「确定什么都没发送」的失败）、`settle_ms`（之后读屏登记快照）。
- 只有 `type` 步能引用 `input`，声明的每个输入都必须被使用；`risk: "side_effect"` 运行需 `--confirm`。
- `events.jsonl`：`flow_start` / `step_start` / `step_end`（ok、outcome、retry_safe、elapsed_ms）/ `mark` / `step_skipped` / `settled` / `flow_end`，每条带 `ts_ms`、`ts`（UTC）、`t_ms`。输入值不进事件。
- 失败时写 `failure-elements.json`（输入值替换为 `<input:name>`，其余输入框内容 `<redacted>`）、`failure.png`（不脱敏）、`failure-hilog.txt`。
- 不自动重试：已有变更生效后失败，按提示读屏后 `--from N` 续跑。

### 草稿录制

- 录制默认关闭：`hmos --owner X flow draft --reset` 开始后，该 owner 成功执行的 act/tap/text/key 才被记下（最多 500 步）；`--stop` 停止并删除。草稿文件权限 0600。
- 按元素 ID 的步骤会改写成 `label` + `element_kind`（仅当录制当下能唯一找回同一元素）；否则退回屏幕比例坐标，并在 `note` 与导出提示里标出。
- 输入的文本默认导出为 `input` 引用（不写原文），`--keep-text` 才写入原文。
- 会切换界面的步骤后面没有 `wait_for` 时，导出会提示补上。
- flow 运行自身的步骤默认不录，`flow run --record-trail` 才录。
- `flow publish <file> --as <category>/<slug>`：校验后写入仓库，已存在需 `--overwrite`。

## 架构

```
crates/
  hm-core/   核心内核：hdc 封装、uitest 解析、会话快照、租约、部署闭环
  hm-cli/    hmos 命令行
  hm-mcp/    stdio MCP Server
```

Phase 2 路线：`uitest` 常驻 daemon socket RPC（读屏 < 150ms）→ `AccessibilityExtensionAbility` + Wi-Fi TLS 伴侣 App。

详细设计见 [docs/DESIGN.md](docs/DESIGN.md)，产品规格见 [docs/SPEC.md](docs/SPEC.md)。

## 在电脑上验证

```bash
cargo test --workspace --locked
cargo build --release --workspace --locked
python3 tests/offline_device.py target/release
```

回归脚本在临时目录启动模拟 hdc，通过发行版 CLI 与 MCP 检查搜索、类别切换、截图、租约、部分执行和 Flow 报告，支持手机离线时运行。

开发版另有可复跑的读屏基准，使用同一组 120 个控件衡量 MCP 文本 token、传输字节、设备读屏次数和耗时。[对照设计与测量方法](docs/DESIGN.md)

## License

本项目的代码采用 MIT 许可证，允许使用、修改、分发和商用，分发副本时须保留版权和许可声明。[本项目许可证](LICENSE)

设计参考项目 android-use 单独采用 PolyForm Shield 1.0.0，其中包含对竞争用途的限制。引入其实现时应单独核对对应授权。[android-use 参考版本许可证](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/LICENSE)

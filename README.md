# HarmonyOS-use

鸿蒙 AI 开发调试一体化工具：让 AI Agent 用最少的 Token 驱动 HarmonyOS NEXT / OpenHarmony（API 12+）真机与模拟器，并把「写代码 → 部署 → 看报错」闭环成一条命令。

对标 [leeguooooo/android-use](https://github.com/leeguooooo/android-use) 的核心设计（紧凑读屏、批量动作与语义等待、租约锁防冲突、失败不盲目重放、CLI/MCP/Skill 三位一体），底层迁移到 `hdc` / `uitest`。

## 快速开始

```bash
cargo build --release

# 1. 环境体检：自动探测 hdc（含 DevEco Studio 内置路径），直接输出可复制的修复命令
./target/release/hmos doctor

# 2. 读屏（紧凑文本，省上下文 Token）
./target/release/hmos elements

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

## MCP 接入

`hm-mcp` 是 stdio JSON-RPC MCP Server，默认暴露 12 个工具（progressive disclosure）：

| 工具 | 用途 |
| --- | --- |
| `hm_status` | hdc/设备/租约状态 + 修复命令 |
| `hm_capabilities` | 全部动作类型与字段（action_schema） |
| `hm_elements` | 读屏并返回紧凑元素清单（自动登记快照） |
| `hm_run_steps` | 批量 tap/longpress/type/swipe/scroll/back/home/launch_app/wait_for，失败即停、绝不重放 |
| `hm_screenshot` | 按需截图（默认不截图） |
| `hm_debug_logs` | hilog 错误 + faultlog 崩溃栈聚合 |
| `hm_dev_deploy` | 构建→安装→启动→等首屏→聚合报错 |
| `hm_flow_list` | 列出已保存的 flow |
| `hm_flow_run` | 运行 flow（inputs / from / to / confirm / dry_run） |
| `hm_flow_draft` | 草稿录制：reset 开始，不带参数导出 |
| `hm_flow_publish` | 校验后发布 flow 到仓库 |
| `hm_release` | 释放设备租约 |

Claude Code / Codex 配置示例：

```json
{
  "mcpServers": {
    "hmos": { "command": "/abs/path/target/release/hm-mcp" }
  }
}
```

## 安全模型

- **快照绑定（poka-yoke）**：按元素 ID 操作必须引用快照（CLI 按 owner 落盘到 `~/.hmos-use/session-*.json`）；执行前重新读屏校验锚点（class+text），界面漂移即拒绝执行。
- **label 定位**：逐级匹配「text 精确 → hint 精确 → 包含」，命中即停；同一层级命中多个直接拒绝（`ambiguous_element`），列出候选 ID 供补 `element_kind`。
- **批次语义**：整批先校验，不合法则一条输入都不发；首个失败即停，区分 `completed` 与 `applied_actions`；已有变更生效时 `retry_safe=false` 并给出续跑步号。
- **绝不盲目重放**：断线、超时等不确定结果一律返回 `outcome: unknown` + `retry_safe: false`，由 Agent 先读屏再决策。
- **租约锁**：同一设备同一时刻只允许一个 owner（`hmos lease acquire --owner <name>`），过期租约自动可回收，活跃会话不可抢占。
- **失败三件套**：批次失败自动落盘 `failure-elements.json` / `failure.png` / `failure-hilog.txt`（毫秒时间戳对齐）。

## Flow

Flow 存在 `~/.hmos-use/flows/<category>/<slug>.json`（`HMOS_USE_FLOWS_DIR` 可覆盖），每次运行写入 `~/.hmos-use/flow-runs/<flow>/<run-id>/`。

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
- 设备步就是 `act` 的动作，用 `kind` 代替 `type`；运行器步不碰设备：`pause`（≤ 60s，优先用 `wait_for`）、`mark`、`screenshot`。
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
  hm-mcp/    stdio MCP Server（12 工具）
```

Phase 2 路线：`uitest` 常驻 daemon socket RPC（读屏 < 150ms）→ `AccessibilityExtensionAbility` + Wi-Fi TLS 伴侣 App。

详细设计见 [docs/DESIGN.md](docs/DESIGN.md)，产品规格见 [docs/SPEC.md](docs/SPEC.md)。

## License

[MIT](LICENSE)

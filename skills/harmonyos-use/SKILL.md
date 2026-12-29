---
name: harmonyos-use
description: 用 HarmonyOS-use 驱动鸿蒙真机/模拟器：读屏、防呆点击、注入文本、一键部署调试、聚合日志。当需要在 HarmonyOS NEXT / OpenHarmony 设备上做 UI 自动化、调 Bug、部署验证时使用。
---

# HarmonyOS-use Agent Skill

通过 `hmos` CLI 或 `hm-mcp` 操作鸿蒙设备。先读取当前界面，按快照 ID 或可复核的语义定位操作，遇到结果未知时重新读屏。用户要使用手机时，释放自己持有的租约，电脑端仍可运行离线回归。

首次使用按[使用规范](../../docs/使用规范.md)准备 HDC、手机 USB 调试授权和客户端配置。预编译包与源码安装均可用 `hmos setup` 注册 MCP。调试开发中的应用还需准备项目 SDK、依赖和有效的调试签名。

## 连接设备与预览

先调用一次 `hm_status`，核对目标、授权和租约。只查看时用不带包名的 `hm_app_info` 确认前台。多台设备未指定、锁屏、未授权或其他会话占用时停下，不抢占设备。

支持 MCP Apps 的 Codex 会自动打开右侧预览。用户想重新打开时用 `hm_screen`。模型不要调用 `hm_screen_frame` 或为预览循环读屏，照常用 `hm_elements` 和动作回执判断结果。用户要求不截图、不显示画面或需要私密输入时，用 `hm_status({"screen":false})` 关闭预览。用户接管或本次操作结束时用 `hm_release` 停止侧栏并释放本会话租约。

## 标准工作流

开发版先用 `hm_elements(brief=true)` 读取带 ID 的语义行。已知要找什么可传 `query`，跟踪变化时保持同一查询并传上次的 `since`。已知多步合为一次 `hm_run_steps(brief=true)`。返回 `sN unchanged` 表示这次已重新读取设备。需要几何或完整属性时使用普通模式。

自绘页面需要连续操作时，用 `hm_visual {}` 取一张 JPEG。要点的目标已经可见、每次点击会改变该处图形时，一次提交这张图的 `frame`、一个保持静止的图标框 `guard`，以及各个目标的紧边框 `targets`。四个数依次为预览图像素的左、上、右、下。电脑逐步核对，给模型回传末帧。若下一步依赖刚揭开的内容，先读返回的图片再决定。看到 `stop` 时检查 `acknowledged`、`changed` 和末帧。断线或失去画面后先重新取图。

```bash
# 0. 环境体检（hdc 缺失/未授权/离线都会给出可复制的修复命令）
hmos doctor
hmos apps --filter tencent
hmos app-info com.tencent.videohm

# 1. 读屏：返回紧凑元素清单与快照 ID
hmos elements
# snapshot=s1
# e3 [Button] "登录" @(540,950) clickable
# e5 [TextInput] hint:请输入用户名 @(540,340) clickable
hmos --json elements --since s1

# 2. 点击 / 输入（引用元素 ID；界面漂移会被直接拒绝）
hmos tap e3
hmos text e5 "hello"

# 3. 查看报错（hilog 错误 + faultlog 崩溃栈聚合）
hmos logs
```

## 批量动作（已知步骤一次发完）

```bash
hmos act '[{"type":"tap","label":"设置"},
  {"type":"wait_for","expect":{"label":"蓝牙"},"timeout_ms":5000},
  {"type":"tap","label":"蓝牙","element_kind":"Text"}]'
```

- 优先用快照中的 ID，或按文本、提示、无障碍描述与标识定位。对没有提示的输入框，可用 `element_kind:"TextInput"` 查找唯一可见控件。坐标对均在 0..1 时按屏幕比例解释。
- 用 `launch_app` 时传包名即可。用 `wait_for` 配合 `expect.app` 检查目标应用已到前台。搜索时先输入，再用 `expect.text` 加 `element_kind` 核对输入框内容，随后发送 `enter`。实际结果从下一次读屏中读取。
- 等待完整标签用 `exact:true`，等待控件消失用 `gone:true`。批次可传 `settle_ms` 以检查布局稳定性，报告中的 `observation_error` 只表示末尾读屏失败。
- `ambiguous_element`：按返回的候选补 `element_kind` 或改用元素 ID。
- 失败报告含 `resume:` 时只从提示的步号续跑，不要整批重放。
- 全部动作与字段：`hmos capabilities`。

## Flow（重复走的路径存成文件）

```bash
hmos flow list                                   # 先看有没有现成的
hmos flow run settings/bluetooth --timeout-scale 2
hmos flow run demo/login --input user=ann --from 4
hmos flow report demo/login
```

- 失败报告给出 `resume:` 时，先 `hmos elements` 读屏，再按提示的 `--from N` 续跑；不要从头重跑。
- 失败现场在报告的 `run_dir`：`failure-elements.json`、`failure.png`、`failure-hilog.txt`、`events.jsonl`。
- `risk: side_effect` 的 flow 会产生外部影响，运行前要用户确认后才加 `--confirm`。
- 写新 flow 后先 `hmos flow validate <file>`（离线，不需要设备）。
- 录制：`hmos --owner X flow draft --reset` → 正常操作 → `flow draft --out draft.json` → 按「复查」提示补 `wait_for`、改坐标步 → `flow publish draft.json --as cat/slug`。

## 开发调试闭环（AI 改完代码后首选）

```bash
hmos deploy --project /path/to/app --bundle com.example.app
```

一条命令完成：hvigorw 构建 → hdc 安装 → aa 启动 → 等待首屏 → 聚合 hilog 报错与 faultlog 崩溃栈。失败时首句即结论，附首个编译错误或超时步骤。

### 持续观测和复测

Mac 正在投屏时，`hm_mirror {"op":"status"}` 只返回本机播放统计。观察 `frames` 是否增长和 `last_frame_ms`，帧间隔只能说明预览情况。只在需要重新计量时用 `reset-stats`。用户要求停止投屏时调用 `stop`，再查一次 `status` 确认 `offline`。视频连接与 MCP 租约独立。

诊断用 `hm_diagnose` 的 `start` 指定 `diagnose.version=1` 和目标 `bundle`。需人工或 AI 主动结束时加 `manual_stop:true`。在同一 MCP 连接里，用 `read` 传回 `run_id`、上次的 `next_seq` 作为 `after_seq`，以及 `brief:true`。按 `evidence_seq` 补查单条，结束时调用 `stop`。事件缓冲出现丢失或窗口不符时保留证据缺口。

运行带 `diagnose` 的 `hm_flow_run` 时优先取 `brief:true`。用 `hm_flow_report` 的 `run` 和 `compare_to` 核对基线与复测，检查真实回读、构建变化和环境缺口。只验证了 UI 时，不推断 H5 内部状态或业务写入。详见[诊断示例](../../docs/diagnostics/README.md)。

## 安全规则（必须遵守）

1. **先 `elements` 后 `tap`**：元素 ID 只在快照内有效；tap 前工具会重读屏校验锚点，界面漂移直接拒绝（`ui_drifted`），此时重新读屏拿新 ID，不要用旧 ID 重试。
2. **`outcome: unknown` 禁止重放**：断线、超时返回 `retry_safe: false`，必须先读屏确认状态再决策。
3. **并发用租约** 不同 CLI 会话使用各自的 `--owner`。变更动作自动取得或续期租约。多台在线设备用 `--target` 或 `HMOS_TARGET` 指定，交还时显式 `lease release`。手机断线后先核实状态。
4. **自绘页面** 优先读取语义树。缺少文字时，开发版可用 `hm_read_text` 指定 `crop`、`query`、`exact` 和可选 `wait_ms`。核对输入内容只框输入栏。输入法候选词要在输入栏回读成功后才提交。筛选结果等对应分区标题出现。折叠或旋转后重新确定区域。布局或图标仍需目视时再用 `hm_screenshot`。

## MCP 工具对照

| CLI | MCP 工具 |
| --- | --- |
| `hmos doctor` | `hm_status` |
| `hmos mirror status` / `reset-stats` / `stop` | `hm_mirror` |
| 持续诊断（stdio 会话） | `hm_diagnose` |
| `hmos apps` / `hmos app-info` | `hm_apps` / `hm_app_info` |
| `hmos elements --since s1` | `hm_elements`（`since` 可选） |
| `hmos read-text --query 诛仙` | `hm_read_text`，开发版提供 |
| 同一 MCP 会话内先取图再连续点击 | `hm_visual`，开发版 3 提供 |
| `hmos capabilities` | `hm_capabilities` |
| `hmos act '<json>'` | `hm_run_steps`（失败即停、绝不重放） |
| `hmos screenshot --max-width 640` | `hm_screenshot`（`save:false` 仅返回图片） |
| `hmos logs` | `hm_debug_logs` |
| `hmos deploy ...` | `hm_dev_deploy` |
| `hmos flow list` | `hm_flow_list` |
| `hmos flow info` / `report` / `update` | `hm_flow_info` / `hm_flow_report` / `hm_flow_update` |
| `hmos flow run ...` | `hm_flow_run` |
| `hmos flow draft ...` | `hm_flow_draft` |
| `hmos flow publish ...` | `hm_flow_publish` |
| `hmos lease release` | `hm_release` |

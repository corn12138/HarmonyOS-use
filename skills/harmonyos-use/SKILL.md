---
name: harmonyos-use
description: 用 HarmonyOS-use 驱动鸿蒙真机/模拟器：读屏、防呆点击、注入文本、一键部署调试、聚合日志。当需要在 HarmonyOS NEXT / OpenHarmony 设备上做 UI 自动化、调 Bug、部署验证时使用。
---

# HarmonyOS-use Agent Skill

通过 `hmos` CLI（或 `hm-mcp` MCP 工具）操控鸿蒙设备。核心纪律：**先读屏、再动作；动作必须绑定快照 ID；结果不确定时绝不重放。**

## 标准工作流

```bash
# 0. 环境体检（hdc 缺失/未授权/离线都会给出可复制的修复命令）
hmos doctor

# 1. 读屏：返回紧凑元素清单与快照 ID
hmos elements
# snapshot=s1
# e3 [Button] "登录" @(540,950) clickable
# e5 [TextInput] hint:请输入用户名 @(540,340) clickable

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

- 定位三选一：`snapshot`+`element` / `label`(+`element_kind`) / `x`+`y`（0..1 为屏幕比例）。
- 导航后用 `wait_for`（`app` 或 `label`，`gone:true` 等消失）代替固定等待。
- `ambiguous_element`：按返回的候选补 `element_kind` 或改用元素 ID。
- 失败报告含 `resume:` 时只从提示的步号续跑，不要整批重放。
- 全部动作与字段：`hmos capabilities`。

## Flow（重复走的路径存成文件）

```bash
hmos flow list                                   # 先看有没有现成的
hmos flow run settings/bluetooth --timeout-scale 2
hmos flow run demo/login --input user=ann --from 4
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

## 安全规则（必须遵守）

1. **先 `elements` 后 `tap`**：元素 ID 只在快照内有效；tap 前工具会重读屏校验锚点，界面漂移直接拒绝（`ui_drifted`），此时重新读屏拿新 ID，不要用旧 ID 重试。
2. **`outcome: unknown` 禁止重放**：断线、超时返回 `retry_safe: false`，必须先读屏确认状态再决策。
3. **并发用租约**：操作设备前 `hmos lease acquire --owner <agent-name>`；被拒（`lease_held`）时等待或联系持有方，不要抢占。
4. **默认不截图**：元素树足够判断时不要截图；树无法判断时才 `hmos screenshot`。

## MCP 工具对照

| CLI | MCP 工具 |
| --- | --- |
| `hmos doctor` | `hm_status` |
| `hmos elements` | `hm_elements` |
| `hmos capabilities` | `hm_capabilities` |
| `hmos act '<json>'` | `hm_run_steps`（失败即停、绝不重放） |
| `hmos screenshot` | `hm_screenshot` |
| `hmos logs` | `hm_debug_logs` |
| `hmos deploy ...` | `hm_dev_deploy` |
| `hmos flow list` | `hm_flow_list` |
| `hmos flow run ...` | `hm_flow_run` |
| `hmos flow draft ...` | `hm_flow_draft` |
| `hmos flow publish ...` | `hm_flow_publish` |
| `hmos lease release` | `hm_release` |

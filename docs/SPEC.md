# HarmonyOS-use 产品规格（product-words 协议）

遵循克制选词，聚焦对 AI Agent 与开发者体感杠杆最高的 5 组词，落到「具体行为 + 数值阈值 + 验收方式」。

## 1. time to value & pit of success（60 秒首闭环）

**行为**：`doctor` 一条命令自动检测 hdc（含 DevEco 默认路径）、设备连接、授权、锁屏与 uitest 可用性，直接输出可复制的修复命令；`elements` 读屏零手工配置；所有变更动作默认返回增量 UI 观测。

**阈值**：新环境 `doctor → elements` 首次跑通 ≤ 60s；零手工配置。

**验收**：新环境冷启动实测 `doctor → elements` 耗时；`hmos doctor` 在 hdc 缺失/未授权/离线各状态下输出对应修复命令（`error::tests::all_failure_kinds_have_headline_and_next_step` 已覆盖文案契约）。

## 2. perceived latency & response time limits（0.1s / 1s / 10s 分级）

**行为**：
- 本地状态/租约/能力查询 < 100ms 返回。
- Phase 2 daemon 读屏目标中位数 < 150ms（Phase 1 dumpLayout 受子进程冷启动限制，记录实测值）。
- > 1s 的操作（构建、安装、长批次）流式输出阶段进度。
- > 10s 的操作（deploy）强制带 `timeout_ms` 上限（默认 180s）。

**验收**：基准脚本采集 10 次读屏/批处理耗时分布（P50/P99），存档 `docs/measurements/`。

## 3. idempotency & poka-yoke（防呆与绝不盲目重放）

**行为**：
- `tap` / `text` 强制绑定快照 ID；执行前重读屏校验锚点（class+text），漂移即 `Rejected`，零注入。
- 不确定结果（断线/超时/进程异常）严格返回 `outcome: unknown` + `retry_safe: false`，绝不静默重放。
- 多 Agent 通过租约（owner/ttl）隔离，活跃会话不可抢占。

**验收**：
- `outcome::tests::unknown_is_never_retry_safe`：Unknown 一律 retry_safe=false。
- `session` 漂移路径：快照元素在最新布局缺失时返回 Rejected 且不注入。
- `lease::tests::acquire_then_reject_foreign`：活跃租约被他人持有即拒绝；过期租约可回收。

## 4. complete state coverage & front-loading（全状态覆盖 + 结论前置）

**行为**：显式枚举全部设备与执行态，每条错误首句即结论 + 精确下一步命令；批次失败自动落盘三件套（failure-elements.json / failure.png / failure-hilog.txt，毫秒时间戳对齐）。

**状态枚举**：`hdc_missing` / `hdc_version_unsupported` / `no_device` / `device_offline` / `device_unauthorized` / `device_locked` / `uitest_unavailable` / `lease_held` / `lease_not_held` / `snapshot_unknown` / `element_missing` / `ui_drifted` / `build_failed` / `install_failed` / `start_failed` / `app_crashed` / `outcome_unknown` / `hdc_cmd_failed` / `io` / `json`。

**验收**：`error::tests::all_failure_kinds_have_headline_and_next_step` 逐一断言非空首句与下一步；`to_json()` 输出结构化契约（error/headline/next_step/detail）。

## 5. low floor, high ceiling & progressive disclosure

**行为**：默认 MCP 仅暴露 7 个高频工具；文本返回极简紧凑（如 `e3 [Button] "登录" @(540,950) clickable` 一行一元素）；高级能力（Flow 录制、断点续跑、完整几何、多设备、Wi-Fi 伴侣）按需展开。

**验收**：典型 4 步导航 + 查日志的 MCP 文本返回 ≤ 2KB 级别（待接入真机后以实测为准）。

当前 CLI 与 MCP 的实际命令集以 `hmos capabilities` 和 MCP `tools/list` 为准。公开预览版 1 提供 17 个 MCP 工具，源码开发版 3 提供 19 个。上面的 7 个高频工具是最初定义的产品目标。[当前接口](../README.md#mcp-接入)

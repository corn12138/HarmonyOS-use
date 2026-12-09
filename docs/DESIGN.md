# HarmonyOS-use 设计蓝图

> 对标 `android-use`（Android）的底层映射与「开发调试一体化」增强。
> 已拍板：Rust 内核 + dumpLayout 起步/daemon 优化 + MCP Server 优先。

## 一、底层映射

| 能力层 | android-use (Android) | 本项目 (HarmonyOS NEXT / OpenHarmony) |
| --- | --- | --- |
| 设备连接与传输 | `adb` / `adb forward` | `hdc` / `hdc fport`（自动探测 DevEco 内置 hdc 与 PATH） |
| 读屏与注入引擎 | UIAutomator Runner (adapter.dex) | **Phase 1**：`uitest dumpLayout` + `uiInput`（daemon socket RPC 为后续优化）<br>**Phase 2**：`AccessibilityExtensionAbility` + Wi-Fi TLS 伴侣 App |
| 截图 | `screencap`（按需） | `uitest screenCap`（默认不截图，树无法判断时按需取图） |
| 应用生命周期 | `am start` / `am force-stop` | `aa start` / `aa force-stop` / `bm install` / `bm dump` |
| **开发调试一体化** | 仅 logcat 对齐 | **dev_deploy 一键闭环**：hvigorw 构建 → hdc install → aa start → 等首屏 → 聚合 hilog 报错与 /data/log/faultlog 崩溃栈 |
| Agent 接入面 | CLI + stdio MCP + SKILL.md | 统一内核暴露 CLI + stdio MCP Server + Agent Skill |

### 可复核的参考实现

本项目对照 android-use 的控制行为，在 Rust 内核中使用鸿蒙工具独立实现。上游版本固定为 [3e05c7f](https://github.com/leeguooooo/android-use/tree/3e05c7f64d032a0bc32e2db0357c084d5fdde344)。

| 上游模块 | 在鸿蒙端的实现 |
| --- | --- |
| [shared/control](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/shared/control/src/lib.rs) | 以设备和会话区分快照，保留原有行 ID 返回增量。批次整体校验、逐步执行。布局稳定性与已执行动作分别报告。 |
| [tools](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/src/tools.rs) | 用 `bm dump` 查应用与入口，`aa` 管理应用生命周期。读屏按可见范围剪裁控件，标签稀疏时提示截图，图片可按比例裁切再缩小。 |
| [device](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/src/device.rs) | 识别连接和授权状态，多个在线目标要求选定序列号。超时或发送后断开时保留已完成步数，使用新的观测判断如何恢复。 |
| [flow](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/src/flow.rs) | 从事件读取最近报告，识别不完整运行，显式快进更新已配置的流程库。 |
| [mcp](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/src/mcp.rs) | stdio 会话固定设备和 owner。读屏与批次提供紧凑文本和结构化数据，截图直接返回 PNG。 |

## 二、模块设计

```
crates/hm-core/src/
  hdc.rs      hdc 探测（env HM_HDC_PATH → PATH → DevEco 内置路径）、shell/file 执行、设备状态
  uitest.rs   dumpLayout 解析（XML/JSON 双格式）→ 紧凑 Element（id/class/text/hint/bounds/clickable）
  driver.rs   UiDriver：dumpLayout / uiInput click / inputText / keyEvent / screenCap
  device.rs   Device trait（真机 UiDriver / 单测 FakeDevice）
  apps.rs     已安装包名、版本、入口模块与主 Ability
  screenshot.rs PNG 校验、裁切、缩小与原子保存
  action.rs   统一动作模型：字段表驱动校验 + capabilities + label 定位
  batch.rs    批处理执行器：先解析定位再注入、首败即停、续跑提示、末尾一次增量观测
  draft.rs    草稿录制：成功步骤的可回放形式 → v1 flow（输入转 input 引用、坐标步标记复查）
  flow.rs     Flow v1：封闭格式 + 离线校验 + 一步一批回放 + events.jsonl + 失败现场 + 仓库
  flow_history.rs 运行报告和流程库快进同步
  session.rs  快照登记（可落盘）+ 增量观测 + 租约守卫
  lease.rs    文件租约锁（owner/ttl/过期回收；Phase 2 迁移为设备进程锁）
  hilog.rs    hilog 错误聚合 + faultlog 崩溃栈读取
  deploy.rs   dev_deploy 闭环：build → install → start → 等首屏 → 聚合报错
  outcome.rs  Applied / Rejected / Unknown 语义 + retry_safe + Observation
  error.rs    全量失败状态枚举 + 首句结论 + 可复制下一步命令
```

## 三、关键取舍

1. **dumpLayout 起步而非 daemon 直连**：`uitest dumpLayout` 走公开 CLI，兼容性最好；常驻 daemon socket RPC 是私有协议，待 Phase 2 调研后作为性能优化替换，接口层（`UiDriver`）已隔离该差异。
2. **快照锚点** 按包名、控件类型、文本、提示、描述与可用标识复核。界面变化时，两次观测都必须能唯一确定目标。按类型定位可用于空输入框。
3. **租约 Phase 1 落在宿主机文件**：真机进程锁需要伴侣 App 或 daemon，Phase 1 先用 `~/.hmos-use/lease-<target>.json` 达成多 Agent 互斥语义，迁移时不改接口。
4. **MCP 返回格式** 读屏和批次的紧凑文本供模型阅读，结构化结果保留元素几何、观测错误与逐步结果，截图以图片内容块返回。
5. **Unknown 与 Rejected 严格分离**：Rejected 是防呆规则确定拒绝（安全，可修正参数后重试）；Unknown 是结果不可知（必须先读屏确认，禁止重放）。

6. **一张字段表驱动校验与 capabilities**：`action::ACTIONS` 同时是解析白名单、错误文案和 `hm_capabilities` 输出，单测逐项解析保证三者不漂移。
7. **定位先于注入**：所有定位（快照锚点 / label / 比例坐标）在发送任何 uiInput 前解析完；这一段的失败一律 Rejected，发送之后的失败才是 Unknown。
8. **Flow 一步一批**：每个设备步单独交给 batch 执行器（跳过末尾读屏），因此每步有独立 outcome/耗时/失败现场；`optional` 只放过 Rejected（确定未发送），Unknown 一律中止。
9. **录制时就转写定位**：快照 ID 离开会话即失效，所以按元素 ID 的步骤在执行当下（手里还有最新界面）就改写成 label+element_kind，并验证它能唯一找回同一元素；导出时再做已经晚了。

## 四、Phase 2 路线

0. ✅ 统一动作模型 `act` + `wait_for` + label 定位 + CLI 快照落盘（已完成）。
1. `uitest` daemon socket RPC 常驻连接（读屏 P50 < 150ms，见 SPEC 指标）。
2. `AccessibilityExtensionAbility` 伴侣 App：Wi-Fi TLS 直连，脱离 USB。
3. ✅ Flow：v1 文件、`flow list/info/validate/run`（`--from/--to/--input/--confirm/--timeout-scale`）、events.jsonl 与失败三件套。
   ✅ `flow draft`、`flow publish`、`flow report`、`flow update`。
4. 已实现单目标选择、会话绑定和按设备隔离。设备池调度留待后续。

## 验证范围

真机记录确认 `com.tencent.videohm` 的入口为 `AppAbility`，启动后实际布局报告同一包名，首页自绘控件提供「搜索框」无障碍描述。搜索流程在输入框里回读片名后才提交。离线回归覆盖成功提交、中文未写入时停止，以及两类模拟结果。腾讯视频当前版本的真机结果仍待核对。[离线回放](../tests/offline_device.py)

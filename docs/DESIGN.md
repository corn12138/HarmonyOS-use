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

## 二、模块设计

```
crates/hm-core/src/
  hdc.rs      hdc 探测（env HM_HDC_PATH → PATH → DevEco 内置路径）、shell/file 执行、设备状态
  uitest.rs   dumpLayout 解析（XML/JSON 双格式）→ 紧凑 Element（id/class/text/hint/bounds/clickable）
  driver.rs   UiDriver：dumpLayout / uiInput click / inputText / keyEvent / screenCap
  device.rs   Device trait（真机 UiDriver / 单测 FakeDevice）
  action.rs   统一动作模型：字段表驱动校验 + capabilities + label 定位
  batch.rs    批处理执行器：先解析定位再注入、首败即停、续跑提示、末尾一次增量观测
  draft.rs    草稿录制：成功步骤的可回放形式 → v1 flow（输入转 input 引用、坐标步标记复查）
  flow.rs     Flow v1：封闭格式 + 离线校验 + 一步一批回放 + events.jsonl + 失败现场 + 仓库
  session.rs  快照登记（可落盘）+ 增量观测 + 租约守卫
  lease.rs    文件租约锁（owner/ttl/过期回收；Phase 2 迁移为设备进程锁）
  hilog.rs    hilog 错误聚合 + faultlog 崩溃栈读取
  deploy.rs   dev_deploy 闭环：build → install → start → 等首屏 → 聚合报错
  outcome.rs  Applied / Rejected / Unknown 语义 + retry_safe + Observation
  error.rs    全量失败状态枚举 + 首句结论 + 可复制下一步命令
```

## 三、关键取舍

1. **dumpLayout 起步而非 daemon 直连**：`uitest dumpLayout` 走公开 CLI，兼容性最好；常驻 daemon socket RPC 是私有协议，待 Phase 2 调研后作为性能优化替换，接口层（`UiDriver`）已隔离该差异。
2. **锚点用 class+text 而非坐标**：坐标随分辨率/状态变化，语义锚点在重读屏后可稳定命中；几何坐标保留在 Element.bounds 里按需取用。
3. **租约 Phase 1 落在宿主机文件**：真机进程锁需要伴侣 App 或 daemon，Phase 1 先用 `~/.hmos-use/lease-<target>.json` 达成多 Agent 互斥语义，迁移时不改接口。
4. **MCP 文本返回而非大 JSON**：核心高频返回（elements、logs）用紧凑文本省上下文 Token；结构化 JSON 保留在错误对象与失败三件套里。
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
   ✅ `flow draft` 录制与 `flow publish`。待做：`report/update`（共享 flow 仓库，git 同步）。
4. 多设备 `--target` 并行与设备池。

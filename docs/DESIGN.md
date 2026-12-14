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

### 连续读屏的成本与准确度

对照基线为公开鸿蒙预览版 `v0.2.0-preview.1` 与 android-use `3e05c7f`。开发版在鸿蒙 HDC 和系统 OCR 上实现下列行为。

| 上游的实际做法 | 鸿蒙开发版的对应取舍 |
| --- | --- |
| Android 端 Runner 从活动无障碍树提取有用节点，主机控制器维护设备会话和短期快照历史。[Runner](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/runner/src/com/androiduse/Runner.java) | 每次检查目标连接并通过公开的 `uitest` 获取当前树。同一进程只复用已验证的 HDC 可执行文件版本。设备标识、前台窗口和控件内容均按请求核对。 |
| 控制器按基线返回变化行并保留原索引，MCP 文字清单省略大部分几何，完整属性留给客户端。[控制器](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/shared/control/src/lib.rs) · [MCP](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/src/mcp.rs) | `brief` 只传一份文字，`query` 只挑匹配行。基线与当前帧使用相同条件；一行改名后离开查询范围，增量会移除其旧 ID。锚点校验仍使用完整快照。 |
| 已知动作成批提交，导航后按条件等待；结果有明确的完成步数、稳定性与失败语义。[控制器](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/shared/control/src/lib.rs) | 批末成功等待所读的那一帧直接成为观测；后续有输入就丢弃该帧。要求稳定时用下一次独立读屏确认。未知结果仍需读屏后决定是否续跑。 |
| 自绘页面语义节点过少时，上游提示按需裁切截图。[上游读屏说明](https://github.com/leeguooooo/android-use/blob/3e05c7f64d032a0bc32e2db0357c084d5fdde344/README.md) | 鸿蒙端新增本地 OCR。可以只回传输入框或结果卡片的文字，等待时比较新帧；系统提供窗口包名时，应用内语义等待会排除输入法等其他窗口。 |

Apple Silicon Mac 上运行两个真实的 MCP 可执行文件，各自在完成一次预热后，每个场景重复 25 次。模拟 HDC 提供相同的 120 个控件，每次布局读取额外等待 40 ms。记录从写入 stdio 请求到读完响应的耗时。文本 token 用 `o200k_base` 对 MCP `content[0].text` 计数；传输字节包括完整 JSON-RPC 回包。模型调用、手机 USB 延迟和应用渲染不在此次计时内。

| 场景 | 文本 token，预览 1 → 开发版 | 回包字节 | P50 / P95 毫秒，预览 1 → 开发版 |
| --- | ---: | ---: | --- |
| 读全部 120 个标签 | 2,357 → 974 | 23,557 → 3,033 | 83.0 / 90.8 → 69.5 / 75.6 |
| 查其中两个含「诛仙」的标签 | 2,357 → 30 | 23,557 → 177 | 81.4 / 89.6 → 70.7 / 82.8 |
| 同一快照没有变化 | 18 → 3 | 298 → 103 | 82.8 / 87.5 → 70.0 / 80.7 |
| 等标签出现并返回观测 | 29 → 17 | 17,888 → 132 | 139.8 / 151.7 → 70.1 / 78.3 |

最后一个场景的布局读取从两次减为一次，目标仍逐次检查。开发版测量启用 `brief:true`，搜索场景另传 `query`。按下列命令可复测，Python 环境安装 `tiktoken` 后会同时报告 token。基准脚本自行创建临时 HDC，手机可以保持断开。

~~~sh
python3 tests/measure_reads.py /预览版目录/hm-mcp target/release/hm-mcp --rounds 25
~~~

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
4. **MCP 返回格式** 读屏和批次启用 `brief` 时只返回一份文本。完整模式同时提供文本与结构化结果，含元素几何、观测错误与逐步结果。截图以图片内容块返回，本地 OCR 返回文字及原屏像素框。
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

公开预览版 1 在真机上通过 `AppAbility` 打开腾讯视频 `com.tencent.videohm`。首页返回了「搜索框」的无障碍描述，搜索页的自绘输入栏需要截图定位。选中输入法候选词并核对输入栏后，电视剧结果中出现《青云志》（又名《诛仙》，全55集），动漫结果中出现《诛仙 最终季》。内置搜索 Flow 依赖可读的 `TextInput`，在这台手机上停在等待该控件的步骤。[搜索 Flow](../examples/tencent-video/zhuxian.json)

开发版在这台 Mac 本地回放上次留存的两张结果截图。7 个预先指定的区域查询覆盖电视剧标题、别名、集数、两个动漫条目，以及输入栏中的一个命中和一个排除项。仅识别裁切区域时通过 6 项，同帧全图复核后通过 7 项。小字「全55集」需要两次识别，但只读取一张图片。模拟输入法另外覆盖「候选区有诛仙、输入框为空」的场景。[离线回归](../tests/offline_device.py)

该组截图在 Vision 预热后，单次区域识别的 CLI 墙钟时间为 210–225 ms，同帧复核为 390–391 ms。早先第一次运行 Vision 时一次全图调用约 18 秒，包含系统初始化和当时的主机负载。这组时间只覆盖电脑本地读取图片。

## 微信小游戏的有线耗时

在一台 1080 × 2444 的鸿蒙真机上运行微信《箭头消消消》。第一轮逐步看图操作 8 次，点击命令的回执中位数为 391 ms，点击到棋盘图片返回为 1,025 ms。用每帧保存时间减去本步测得的往返时间，还原 7 个相邻间隔。上张图片到下次点击请求，中位数为 7.14 秒，包含 AI 看图选点、工具调度和对话反馈，无法从该记录分出模型推理单项时间。

暂停游戏，在进度 10% 的画面上用 7 组配对采样测 HDC。表内每项为单独计算的中位数，包含宿主机启动 HDC 命令的开销。在进度 13% 的暂停画面上，用两个常驻 MCP 执行文件交替读图，预热后各 9 次，均返回 640 × 1448 预览。

| 测量项 | 预览版 2 的 PNG 读图 | 预览版 3 的视觉操作 |
| --- | ---: | ---: |
| HDC 目标查询 | 18.7 ms | 18.4 ms |
| 设备截屏与编码命令 | 443.0 ms | 351.2 ms |
| 拉取图片到电脑 | 54.1 ms | 38.5 ms |
| 清理设备临时文件 | 86.4 ms | 81.0 ms |
| 一帧经过设备链路的图片字节 | 657,651 | 142,617 |
| MCP 请求到收到完整图片 | 678.5 ms | 553.9 ms |
| 一张预览图的完整 MCP 回包字节 | 408,854 | 136,300 |

在电脑上用同一批已保存的画面单独测图像处理，预热后各 19 次。旧路径的 PNG 解码、缩放与重编码中位数为 27.9 ms。新路径的 JPEG 解码与缩放为 20.7 ms，生成返回给客户端的 JPEG 为 6.2 ms。这个测量不含手机命令和 HDC 回传。

视觉操作使用系统公开的 `snapshot_display` 命令在手机上生成 JPEG。固定图标和下一点击目标在每一张新帧上核对，途中无需把图片逐张发回模型。相邻两次真实点击在一批内相隔 833 ms，命令回执分别为 360 ms、348 ms。整批在 2.199 秒返回，包含一次点击前核对、两次点击后取图和末帧传输。游戏进度从 10% 到 13%，剩余点击从 92 到 90。第三个候选框的外观改变，工具在发送第三次输入前停止。这是一个局面的单次批内间隔。逐步模式的 7 个间隔是另一轮样本。[华为截屏命令说明](https://developer.huawei.com/consumer/en/doc/harmonyos-guides-V13/ide-screenshot-V13/)

同屏比较可运行 `python3 tests/measure_visual.py /旧版/hm-mcp /新版/hm-mcp --target 已授权设备标识`。脚本交替读图，输出每次的耗时、字节数与中位数，手机上没有点击操作。需要对比无线时，把同一部手机置于同一静止画面，在已配对的无线 HDC 目标上复跑同一组采样。本次实测走 USB。[读图基准](../tests/measure_visual.py)

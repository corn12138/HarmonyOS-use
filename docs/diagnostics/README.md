# 用真实回读验证一次操作

使用同一版本的 `hmos` 和 `hm-mcp`。以下命令在仓库或已解压的发行包根目录执行。投屏为可选项，持续诊断也无需逐帧传图。

## 运行一个原生用例

在手机上打开已安装的 [Mirror Lab](../../examples/mirror/README.md)，点「复位」并确认显示「数量 9」。运行下列命令会点击一次「加一」，然后读取界面上的整数。

```sh
python3 scripts/ai_verify.py examples/mirror/quantity.flow.json --diagnose examples/mirror/quantity.case.json --owner demo
```

不用 Python 时，可直接运行 `hmos --owner demo --json flow run examples/mirror/quantity.flow.json --diagnose examples/mirror/quantity.case.json --brief`。两种方式择一执行。`diagnose.bundle`、Flow 中的应用和实际窗口应一致。若改用自己的应用，请同时调整两份 JSON 和等待条件。`watch.step` 从 1 开始，示例在第三步回读「数量 」之后的整数。

查看 `attempted`、`applied`、`readback`、`expected`、`actual` 和 `gaps`。用例应为一次操作，读回 10。仅收到点击回执、窗口不匹配、日志权限不足等情形应分别处理。对结果未知或 `retry_safe:false` 的操作，先读取现状，避免重复提交。

## 只读历史和复测

使用运行结果的 `report.run_id` 替换运行编号。`first_issue_seq` 和 `last_read_seq` 可用于定位证据。以下命令仅读取本地报告。

```sh
hmos --json flow report examples/mirror/quantity.flow.json --run "$RUN_ID" --brief
hmos --json flow report examples/mirror/quantity.flow.json --run "$RUN_ID" --evidence-seq "$SEQ"
python3 scripts/ai_verify.py examples/mirror/quantity.flow.json --run "$RUN_ID" --baseline "$BASELINE_ID"
```

MCP 的 `hm_flow_run` 接收 `flow` 路径、`diagnose` 配置对象与 `brief:true`。`hm_flow_report` 使用 `flow`、`run` 和 `brief:true`，或改传 `evidence_seq` 补取单条证据。传 `compare_to` 可以对照基线。摘要限长 2,048 字节，证据保留在本地。普通 Flow 的失败现场可能包含截图，分享运行目录前注意检查。

| 脚本输出 | 结论 |
| --- | --- |
| `case_passed` | 当前用例通过，仍应查看证据缺口 |
| `inspect_issue` | 有可定位的失败证据，先取出首个偏差 |
| `need_evidence` | 缺少可靠回读、有效报告或目标页面证据 |
| `unverified_change` | 复测通过，但构建、基线或环境不足以确认修复 |
| `local_fix_verified` | 基线失败，新构建在相同条件下通过，关键证据完整。仅适用于本次设备和用例 |

`ai_verify.py` 运行一次已审阅的用例，或比较两份历史记录。它不调用外部模型，不写入业务代码。AI 可先读取摘要，按编号补取证据，修改代码后在同一条件下重新部署、复位和验证。

## 保持诊断直到主动结束

在同一个 stdio MCP 连接中依次向 `hm_diagnose` 发送以下参数。把 `RUN_ID` 换成启动返回的 `run_id`。第一条 `read` 后用返回的 `next_seq` 更新 `after_seq`。如需精查，`evidence_seq` 使用已返回的证据编号。

```json
{"op":"start","manual_stop":true,"diagnose":{"version":1,"bundle":"com.hmuse.mirrorlab"}}
```

```json
{"op":"read","run_id":"RUN_ID","brief":true,"after_seq":0,"wait_ms":3000}
```

```json
{"op":"stop","run_id":"RUN_ID"}
```

`manual_stop:true` 使 `idle_timeout_ms` 返回 `null`，无需定时请求模型保活。省略时默认空闲 120 秒回收。`wait_ms` 只限制本次读取等待，最多 10 秒。`hm_release`、MCP 退出、设备断开、所有者变化或已跟踪的进程实例结束仍会停止采集。投屏单独用 `hm_mirror` 的 `stop` 结束。

实时事件缓存最多 512 条、1 MiB。大事件会截断，读取时检查 `dropped`、`expired_range`、`has_more` 和 `gaps`。首个偏差单独保留。长期不读会失去较早的细节。需要完整记录时由本地程序按游标消费。

## H5 与日志

对自有、允许调试的 ArkWeb 页面，参考 [web.case.json](web.case.json) 配置实际宿主包名、允许的 `origin`、页面 `path`、页面测试标识和构建号。示例地址用于离线测试。开发包需自行启用 Web 调试，发布业务应用前关闭。只有宿主与目标页面证据可用时才判定页面内部结果。可用证据包括脚本异常、网络错误、布局溢出、命中偏差和业务回读。请求成功与业务成功需要分别核对。

`hmos --json logs --pid 1234 --limit 20` 可按实际应用进程过滤日志。进程启动标识缺失时保留候选标志，权限不足时记录缺口。无法确认应用归属的部署日志只提供范围和计数。

开发验证中，已有签名应用的原生计数器从 9 变为 10，操作一次。H5 内部诊断通过模拟 ArkWeb 回归，尚未在该手机的真实调试页面上完成验收。一次真机只读用例的 MCP 报告正文用 `o200k_base` 计数，从 495 降到 95 个 token。该值仅覆盖 `content[0].text`，不代表其他模型或整段会话的费用。

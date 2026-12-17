# Mirror Lab 本地投屏

鸿蒙调试端把经过系统授权的画面编码为 H.264，经已绑定设备的 HDC 端口转发交给 Mac 上的 FFplay。播放和分析分开运行。`hm_mirror` 只读统计或控制现有会话，无法启动采集。工具关闭音频，不保存视频，也不把视频发给模型。

## 准备

1. 在 Mac 上安装同一版本的 `hmos` 和 `hm-mcp`，准备 HDC、Python 3.9+ 及含 FFplay 的 FFmpeg。用 `hmos --version`、`hdc version`、`ffplay -version` 检查路径。播放程序使用本地 Unix 套接字，本版只在 Mac 验证过。Windows 可用 CLI 与 MCP 诊断，无法运行这个播放器。
2. 在 DevEco Studio 打开 `examples/mirror`，配置自己的调试签名，在允许调试的手机上构建并运行。工程包名为 `com.hmuse.mirrorlab`，目标 SDK 26.0.1，最低 API 22，原生库为 arm64-v8a。发行包只含示例源码，未附开发者签名、设备描述文件或可直接安装的 HAP。
3. 手机和电脑连同一可信 Wi-Fi，首次用 USB 连接并授权，运行 `hmos link enable`，然后用 `hmos link status --json` 核实路径。已绑定的手机可以直接查状态。该步骤会启用无线调试。结束后如需撤销绑定，保持手机可连并执行 `hmos link disable`。

仅检查示例编译时，在仓库或解压后的发行包根目录运行 `sh examples/mirror/build.sh`。工具链默认在 `~/Library/Huawei/command-line-tools`，可设置 `HARMONY_TOOLCHAIN_DIR`。该脚本构建未签名的调试 HAP。macOS 通过安装脚本安装后的资料目录默认为 `~/.local/share/harmonyos-use/current`。

## 开始和停止

在根目录执行 `python3 examples/mirror/view.py`。手机打开 Mirror Lab，点「生成配对码」，在 Mac 终端的隐藏输入提示中输入完整配对码。请勿把配对码发给模型。配对成功后在手机选择共享范围，再确认系统授权。

| 选择 | 可见内容 | 退出行为 |
| --- | --- | --- |
| 共享此窗口 | 仅测试窗口，适合观察计数器 | 切到后台或改变窗口尺寸会结束 |
| 共享全屏 | 包含切换后的应用及可见通知，适合测试跨应用路径 | 等界面显示可切换应用后再切换。后台任务未获准时系统可能中断 |

配对码有效期 90 秒，验证后另有 90 秒等待授权。**播放没有倒计时，静止画面也不会触发空闲回收。** 关闭 FFplay、按终端 Ctrl+C、点手机「停止共享」、使用系统的停止录屏入口或从第二个终端执行停止命令都可以结束。

```sh
hmos mirror status
hmos mirror reset-stats
hmos mirror stop
hmos mirror status
```

`reset-stats` 只重置计量。`stop` 返回 `stopping` 表示接到请求，随后 `offline` 表示本机接收端退出。还可以在手机上核对系统录屏提示已消失。MCP 使用 `hm_mirror`，参数为 `{"op":"status"}`、`{"op":"reset-stats"}` 或 `{"op":"stop"}`。控制端与播放器需要使用同一账号和 `HMOS_USE_HOME`。

设备断连、系统撤销或中断、受保护场景回调、编码失败或发送队列持续积压都会结束传输。普通 HDC 操作会重新选择通道。现有视频流绑定到启动时的转发，断开后需重新配对和授权。播放器退出只清理本次转发，设备绑定仍然保留。

## 读懂数据

`frames`、`bytes` 和 `errors` 是本次计量的累计值。`changes` 根据相邻解码帧的校验值计数，第一帧也计入。`last_frame_ms` 是距上次解码的时间。`fps`、`interval_ms` 和 `gaps_over_100ms` 使用最近 60 秒内的解码时间，其中三个间隔值依次为中位数、P95 和最大值，单位毫秒。看静态页面时，需结合页面是否应该发生变化判断。

可在启动时用 `python3 examples/mirror/view.py --region 0.30,0.265,0.40,0.21` 选择以左上角为原点的区域，参数依次为左、上、宽、高占全图的比例。FFplay 将该区域缩至 96 × 54，`region_motion` 统计相邻样本平均亮度差大于 1 的次数，帮助区分视频内容变化和周边控件刷新。

开发期间将同一采集模块嵌入已有签名的调试应用，鸿蒙真机通过 Wi-Fi 全屏共享直播。进入直播间后 391.59 秒内，Mac 记录 9,756 帧，平均约 24.9 帧/秒，解码日志未见报错。最后约一分钟为 21.9 帧/秒，109 次间隔超过 100 毫秒，最长约 262 毫秒。这个样本存在卡顿。统计覆盖本机解码，无法单凭它判断应用原始渲染帧率、端到端延迟或故障原因。独立示例还需要用开发者自己的签名进行真机验证。

排查业务结果时结合[应用与 H5 诊断](../../docs/diagnostics/README.md)。投屏可关闭，诊断仍可单独运行。

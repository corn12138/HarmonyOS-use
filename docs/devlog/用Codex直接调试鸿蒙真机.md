# 不用开模拟器，怎么让 Codex 直接在鸿蒙真机上调试应用？

上次让 Codex 在鸿蒙版腾讯视频里搜《诛仙》，我最关心的是手机屏幕上方那一小条输入框。

“诛仙”出现在键盘的候选栏里，离搜出去还差一下。那次我是通过截图找到候选词，点一下，确认那两个字进了输入框，再提交。切到电视剧，出来的是《青云志》，切到动漫，能看到《诛仙 最终季》。[那次真机搜索的记录](https://juejin.cn/post/7717099018619617331)

**这些操作就发生在 USB 线另一头的鸿蒙手机上。手边有一台能开 USB 调试的鸿蒙真机，做这类界面调试就可以不用开模拟器。**

我写的 [HarmonyOS-use](https://github.com/corn12138/HarmonyOS-use) 装在电脑上。Codex 通过它读手机上的控件、点按钮、输文字，遇到问题还能拿截图和日志。调自己的应用时，改完代码还能让它重新打包，装回同一台手机，再跑一遍刚才出错的步骤。

## 第一次连，先让它报出你眼前那行字

先去[下载预览版](https://github.com/corn12138/HarmonyOS-use/releases/tag/v0.2.0-preview.1)。M 系列 Mac 选 `darwin-arm64`，Intel Mac 选 `darwin-x86_64`，Windows 和 Linux 的包名分别带 `windows-x86_64`、`linux-x86_64`。把包解压到打算长期放工具的目录，打开终端进入这一层。

macOS 和 Linux 用这两行。

```sh
./hmos --version
./hmos setup codex
```

Windows x64 打开 PowerShell。

```powershell
.\hmos.exe --version
.\hmos.exe setup codex
```

这里有两个程序。你在终端用的是 `hmos`。`setup codex` 会把旁边那个 `hm-mcp` 的绝对路径写进 Codex 配置，重启 Codex 后它就能调用这些工具了。所以我习惯先放好目录再注册。

连真机还要装华为的 HDC，DevEco Studio 的 SDK 里就有。用数据线连上手机，打开 USB 调试，在手机上允许这台电脑。运行 `./hmos --json doctor`，Windows 用 `.\hmos.exe --json doctor`。看到 `"ok": true` 再往下走。碰到 `false`，先看失败那项的 `fix`。[调试授权和环境配置](https://github.com/corn12138/HarmonyOS-use/blob/v0.2.0-preview.1/docs/%E4%BD%BF%E7%94%A8%E8%A7%84%E8%8C%83.md)

在手机上打开你准备测的页面，新开一个 Codex 对话，发这句。

> 用 harmonyos 的 hm_status 检查连接，再用 hm_elements 读出前台应用的包名和屏幕上三个控件的文字。停在当前页，先别点。

你可以拿着手机一项项对。Codex 负责决定下一步做什么。电脑上的 `hm-mcp` 通过华为的调试工具 HDC，把指令送到手机。手机上的 `uitest` 能把页面里的控件类型、文字和位置读回来。

拿腾讯视频首页举例。那次我能按名字点搜索框，是因为它有个无障碍描述，就叫“搜索框”。如果你刚读到的页面里也有这个控件，可以接着说。

> 先核对前台还是刚才那个应用。用 hm_run_steps 点一次“搜索框”，再用 hm_elements 读一遍，把新增的控件列给我。如果读不到输入框，用 hm_screenshot 截图给我看，先停在这儿。

说完看手机，搜索页应该就在眼前。那次真机上，偏偏是这个页面的输入框没出现在控件树里。我才改用截图，看清键盘候选词和输入框各在哪儿。

## 换成自己写的 App，改完怎么复测

举个待办应用的例子。准备两条测试数据，“买牛奶”未完成，“寄快递”已完成。手机先停在“未完成”页，在 Codex 里打开工程，给它这段话。

> 先确认列表里有“买牛奶”，没有“寄快递”。点一次“已完成”，等“寄快递”出现，再确认“买牛奶”消失。把点击前后的两份列表给我。超时就停，别补点。保留截图，用 hm_debug_logs 看这次操作附近有没有本应用的报错，再查筛选按钮的回调和列表过滤条件。

如果切到“已完成”后两条任务都在，先去看切换分类时有没有清掉旧列表。如果点完直接退回桌面，就先看这次的崩溃栈。有了这点区别，交给 Codex 查的代码也会不同。

找到原因、改完代码，再把下面的路径和包名换成自己的。包名在 `AppScope/app.json5` 的 `app.bundleName` 里。

> 工程在「工程绝对路径」，包名是「bundleName」。用 hm_dev_deploy 构建并安装到刚才那台测试机，启动后核对首屏包名。回到“未完成”页，确认两条测试数据的初始状态，再跑刚才的用例。把改动的代码和复测时读到的列表一起给我。

读手机上已经装好的应用，只要调试连接可用就能开始。重新打包需要配好工程的 SDK、依赖和调试签名，安装会覆盖测试机上的同包名应用。测完可以让 Codex 调 `hm_release` 释放设备。

## 我把点击那一步删了，测试怎么还过了？

这里还有个坑。手机屏幕动了一下，坐在旁边的人能看出列表换没换。让 Codex 自己跑，就得说清楚让它看哪儿。

我拿公开预览版 `v0.2.0-preview.1` 自带的 **Python 模拟设备** 做了个对照。它能把页面固定在同一个状态，方便故意漏掉一次点击。下面的“诛仙（电视剧样例）”是测试数据。开头那次真机上显示的片名是《青云志》。

我让页面停在“电视剧”，拿掉点“动漫”的那一步，只跑最后的检查。工具回了 `ok 1/1 · applied=0`。检查通过，整个请求里一次点击都没有。

我让 Codex 通过 `hm_elements` 读当前页面。去掉坐标，能读到三个控件。

```text
e1 [Button] "电视剧"
e2 [Button] "动漫"
e3 [Text]   "诛仙（电视剧样例）"
```

再看我留给它的检查条件。

```json
{"type":"wait_for","expect":{"label":"动漫","exact":true}}
```

我连 `exact` 都加了，两个字得一模一样。偏偏第二行的按钮就叫“动漫”。点电视剧、点动漫，或者什么都不点，它都在那儿。

我想知道的其实是第三行换了没有。于是我让页面停在“电视剧”，只改检查条件，要求有个 `Text` 控件，里面的文字完整等于“诛仙（动漫样例）”。

这回等到了 `wait_timeout`。报错里还带着当时能读到的字。

```text
可见："电视剧", "动漫", "诛仙（电视剧样例）"
```

现在把点击加回来。这是我传给 `hm_run_steps` 的完整参数。

```json
{
  "steps": [
    {"type": "tap", "label": "动漫", "element_kind": "Button"},
    {
      "type": "wait_for",
      "expect": {"element_kind": "Text", "text": "诛仙（动漫样例）"},
      "timeout_ms": 1500
    }
  ]
}
```

`tap` 按名字和类型找按钮，点它的中心。`wait_for` 会重新读页面，找到符合条件的结果行就往下走。我从这次的输出里摘了三行，省掉了耗时。

```text
ok 2/2 · applied=1
  + Text|诛仙（动漫样例）
  - Text|诛仙（电视剧样例）
```

两步，只点了一次。这里我还多看了一眼减号。要是把动漫结果直接追加到电视剧下面，查新行也会通过，列表里可就混着两种分类了。

我又单独跑了下面这一条，旧行确实消失了。把它加在 `steps` 的末尾，以后就不用自己盯着那个减号了。

```json
{"type":"wait_for","expect":{"element_kind":"Text","text":"诛仙（电视剧样例）","gone":true}}
```

## 手边没手机，也可以复现这三次检查

我用的是 Mac 和 Python 3.12。macOS 或 Linux 上，在解压目录里把 `tests/offline_device.py` 复制一份，取名 `tests/try_filter.py`。找到副本里 `health = cli("doctor")` 这一行，把下面这段插在它上面，保留开头四个空格。

```python
    start = {"page": "tv", "query": "诛仙", "bundle": APP}
    (work / "state.json").write_text(json.dumps(start))
    button = {"type": "wait_for", "expect": {"label": "动漫", "exact": True}}
    row = {"type": "wait_for", "timeout_ms": 1500,
           "expect": {"element_kind": "Text", "text": "诛仙（动漫样例）"}}
    tap = {"type": "tap", "label": "动漫", "element_kind": "Button"}

    print("只等按钮", batch(button)["ok"])
    miss = batch(row, code=2)
    print("直接等结果", miss["steps"][0]["error"]["error"])
    print("点完再等结果", batch([tap, row])["ok"])
    return
```

第一行让模拟设备从“电视剧”开始。`batch` 会调用包里的 `hmos`，第二次我特意传了 `code=2`，因为这里预期检查失败。最后的 `return` 让副本跑完这三次就停。在能看到 `hmos` 的那一层执行，末尾有个点。

```sh
python3 tests/try_filter.py .
```

我这台 Mac 忙起来时，外层的 Python 脚本还报过 `TimeoutExpired`。我把副本里 `cli` 函数的 `timeout=12` 改成了 `timeout=60`，让它多等一会儿命令行进程。里面检查结果行的 `timeout_ms` 仍然是 1500。跑出来是这样。

```text
只等按钮 True
直接等结果 wait_timeout
点完再等结果 True
```

以后遇到“点完就等”的用例，我打算多问 Codex 一句。**先把这一下点击拿掉，告诉我用例会在哪儿失败。**

[项目源码](https://github.com/corn12138/HarmonyOS-use) · [这次用的模拟设备](https://github.com/corn12138/HarmonyOS-use/blob/v0.2.0-preview.1/tests/offline_device.py) · [HarmonyOS-use 开发日志](https://juejin.cn/column/7717099018619535411)

<!--
2026-12-14 发布记录

掘金文章 https://juejin.cn/post/7719001714494718015
实操专栏 https://juejin.cn/column/7718977724957786175
开发日志 https://juejin.cn/column/7717099018619535411

专栏及文章封面由内置 imagegen 生成，文件为「鸿蒙自动化测试实操专栏封面.png」。
生成提示词
横版 16:9 技术专栏封面，双色丝网印刷插画，米白纸、钴蓝墨、朱红点缀。一台笔记本电脑通过一根弯曲的 USB 线连着竖屏手机，电脑屏幕上是终端光标，手机上是三行简洁的测试清单，一支大箭头正在点选其中一行。居中紧凑，轮廓清楚，略带手印纹理，无文字、无商标。

X 帖子 1  https://x.com/HtmYms/status/2132398453753827607

我用 USB 把鸿蒙手机连上电脑，让 Codex 在腾讯视频里搜《诛仙》。点开“电视剧”，出来的是《青云志》。

手边有鸿蒙真机，这类调试就可以不用开模拟器。我写了个开源工具 HarmonyOS-use，让 Codex 直接读手机上的界面、点控件、查日志。

https://github.com/corn12138/HarmonyOS-use

X 帖子 2  https://x.com/HtmYms/status/2132398460297232743

第一次用，先让它读一屏。

电脑装好 HDC，手机开 USB 调试并授权。解压工具，在 Mac 或 Linux 上进入目录运行 ./hmos setup codex，重启 Codex，试试这句。

“用 hm_status 查连接，再用 hm_elements 读出前台包名和三个控件，先别点。”

拿手机一对，就知道它能读到什么了。

X 帖子 3  https://x.com/HtmYms/status/2132398469708947747

拿待办应用举例，我会这样交代 Codex。

“点一次已完成，确认‘寄快递’出现、‘买牛奶’消失。失败就截图、查日志，别补点。改完用 hm_dev_deploy 装回同一台测试机再跑一遍。”

我还用离线样例试了试，删了点击，测试居然还能过。真机接入和用例都写在这里。

https://juejin.cn/post/7719001714494718015
-->

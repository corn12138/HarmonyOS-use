# 我让 Codex 测一个鸿蒙按钮，9 怎么加成了 91？

上篇写的是让工具去点腾讯视频。这回换成自己写的鸿蒙页面。一行字显示“数量 9”，底下有个“加一”按钮。我特意在例子里留了一个小问题，想看看把工程交给 Codex，它能不能一路查到出错的那行代码。

验收条件很短。从 9 开始，只点一次，页面要显示“数量 10”。这个“只点一次”挺要紧。要是等不到结果就再点一下，眼下这个错就更难查了。

这次用的是公开预览版 `HarmonyOS-use v0.2.0-preview.1`。工程在本机用华为的 Hvigor 构建，修复前后都产出了未签名的 HAP。安装、启动、点击和读屏在电脑上模拟。测试设备运行编译生成的页面回调，再把页面 `Text` 生成的文字交给工具读，下面的 91 和 10 就是这样读出来的。

## 编译过了，第三步还是红的

Codex 先调 `hm_dev_deploy` 构建应用、启动入口、拿首屏。我把上面那句验收条件存成了一条 Flow，也就是下次改代码还能原样再跑的 JSON 用例。

```json
{
  "version": 1,
  "name": "点一次加一，数量从 9 到 10",
  "app": "com.example.devlogquantity",
  "steps": [
    {"kind": "wait_for", "expect": {"app": "com.example.devlogquantity", "label": "数量 9", "exact": true}, "timeout_ms": 2000},
    {"kind": "tap", "label": "加一", "element_kind": "Button"},
    {"kind": "wait_for", "expect": {"app": "com.example.devlogquantity", "label": "数量 10", "exact": true}, "timeout_ms": 1200}
  ]
}
```

第一次调 `hm_flow_run`，前两步过了，第三步超时。报告里记着 `applied_actions: 1`，那一下已经点出去了。接着用 `hm_elements` 读当前页面，两个控件都还在。我摘了其中的文字。

```text
e1 [Text]   "数量 91"
e2 [Button] "加一"
```

看到 91 就有地方下手了。如果按钮根本没收到点击，数量应该还停在 9。我让 Codex 顺着“加一”的 `onClick` 往下找，里面调了 `nextQuantity(value)`。这个页面把数量存成字符串，函数里写的却是 `value + 1`。传进去一个 `"9"`，末尾自然就接了个 `1`。

## 只改应用里的一行，再点一次

```diff
-  return value + 1;
+  return String(Number(value) + 1);
```

改完重新构建，让页面回到“数量 9”，把刚才那份 Flow 原样跑了一遍。`hm_flow_report` 里这次三步全过，仍然只点了一下。再读页面，第一行变成了 `e1 [Text] "数量 10"`。我还给这个函数留了 0、9、19 三组输入。改之前算出的是 `01`、`91`、`191`，改完分别是 `1`、`10`、`20`。

我觉得省事的地方就在第一次失败之后。“按钮能点，数字变成了 91”这句话，原本得有人看一眼页面，再回来告诉 AI。这回数字和点击次数都在 Codex 能读的报告里。下次再动数量框，我可以直接让它把这条用例跑一遍。

换到自己的工程，先给手机开 USB 调试、配好调试签名。装好工具，运行 `hmos setup codex`，重新加载 MCP 配置。把下面的路径和包名换成自己的，就可以交给 Codex 跑了。

> 工程在 `<工程路径>`，包名是 `<bundleName>`。用 HarmonyOS-use 部署到我的调试设备。等首页显示“数量 9”，点一次“加一”，读出实际数量。如果没变成 10，把当时的文字和失败步号留下来，查按钮回调。修好后从初始值再跑同一条用例。

[安装与真机调试说明](https://github.com/corn12138/HarmonyOS-use/blob/v0.2.0-preview.1/docs/%E4%BD%BF%E7%94%A8%E8%A7%84%E8%8C%83.md) · [上一篇《在鸿蒙版腾讯视频搜〈诛仙〉，脚本卡在了输入框》](https://juejin.cn/post/7717099018619617331)

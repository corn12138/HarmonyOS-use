# HarmonyOS-use

鸿蒙 AI 开发调试一体化工具：让 AI Agent 用最少的 Token 驱动 HarmonyOS NEXT / OpenHarmony（API 12+）真机与模拟器，并把「写代码 → 部署 → 看报错」闭环成一条命令。

对标 [leeguooooo/android-use](https://github.com/leeguooooo/android-use) 的核心设计（紧凑读屏、批量动作与语义等待、租约锁防冲突、失败不盲目重放、CLI/MCP/Skill 三位一体），底层迁移到 `hdc` / `uitest`。

## 快速开始

```bash
cargo build --release

# 1. 环境体检：自动探测 hdc（含 DevEco Studio 内置路径），直接输出可复制的修复命令
./target/release/hmos doctor

# 2. 读屏（紧凑文本，省上下文 Token）
./target/release/hmos elements

# 3. 防呆点击：必须引用 elements 返回的元素 ID，界面漂移直接拒绝
./target/release/hmos tap e3

# 4. 注入文本
./target/release/hmos text e5 "hello"

# 5. 一键开发闭环：构建 → 安装 → 启动 → 等首屏 → 聚合 hilog 报错与 faultlog 崩溃栈
./target/release/hmos deploy --project /path/to/harmonyos-app --bundle com.example.app

# 6. 聚合日志
./target/release/hmos logs

# 7. MCP Server（供 AI 客户端接入）
./target/release/hm-mcp
```

## MCP 接入

`hm-mcp` 是 stdio JSON-RPC MCP Server，默认只暴露 7 个工具（progressive disclosure）：

| 工具 | 用途 |
| --- | --- |
| `hm_status` | hdc/设备/租约状态 + 修复命令 |
| `hm_elements` | 读屏并返回紧凑元素清单（自动登记快照） |
| `hm_run_steps` | 批量 tap/text/key_back，失败即停、绝不重放 |
| `hm_screenshot` | 按需截图（默认不截图） |
| `hm_debug_logs` | hilog 错误 + faultlog 崩溃栈聚合 |
| `hm_dev_deploy` | 构建→安装→启动→等首屏→聚合报错 |
| `hm_release` | 释放设备租约 |

Claude Code / Codex 配置示例：

```json
{
  "mcpServers": {
    "hmos": { "command": "/abs/path/target/release/hm-mcp" }
  }
}
```

## 安全模型

- **快照绑定（poka-yoke）**：任何 `tap` / `text` 必须引用快照内的元素 ID；执行前重新读屏校验锚点（class+text），界面漂移即拒绝执行。
- **绝不盲目重放**：断线、超时等不确定结果一律返回 `outcome: unknown` + `retry_safe: false`，由 Agent 先读屏再决策。
- **租约锁**：同一设备同一时刻只允许一个 owner（`hmos lease acquire --owner <name>`），过期租约自动可回收，活跃会话不可抢占。
- **失败三件套**：批次失败自动落盘 `failure-elements.json` / `failure.png` / `failure-hilog.txt`（毫秒时间戳对齐）。

## 架构

```
crates/
  hm-core/   核心内核：hdc 封装、uitest 解析、会话快照、租约、部署闭环
  hm-cli/    hmos 命令行
  hm-mcp/    stdio MCP Server（7 工具）
```

Phase 2 路线：`uitest` 常驻 daemon socket RPC（读屏 < 150ms）→ `AccessibilityExtensionAbility` + Wi-Fi TLS 伴侣 App。

详细设计见 [docs/DESIGN.md](docs/DESIGN.md)，产品规格见 [docs/SPEC.md](docs/SPEC.md)。

<p align="center"><img src="assets/readme-icon.png" width="88" alt="ZGSTokenBar 图标" /></p>
<h1 align="center">ZGSTokenBar</h1>

ZGSTokenBar 是一个开源、本地优先的 Windows 任务栏 AI 用量监控工具，采用 **Rust + 原生 Win32/Direct2D 任务栏玻璃 Dock + 懒加载 WebView2 详情面板** 架构，实时追踪对话生成速率（`tok/s`）、多平台配额、Router 验证队列与系统资源指标。

## 核心亮点

- **原生任务栏与悬浮卡**采用 Direct2D，管理页按需加载 WebView2。单击固定，外点关闭。悬停和固定时都可滚动浏览会话、进程、配额窗口和 Router 任务。
- **实时吞吐**按 30 秒滑动窗口统计。
  - 每次响应按与窗口重叠的时间比例计入。总速由已确认输出和在途估算组成。
  - 将**最近一次 LLM 纯解码速率**（Codex 优先解析 `token_usage_record` 扣除工具耗时，Grok 优先使用 `apiDurationMs`）、**30s 窗口贡献**与**整轮平均速率**清晰拆分展示。
  - 在途估算在静默 120 秒内保持满置信，随后线性衰减，180 秒归零。保留 240 秒历史用于绘制 60 秒曲线。
- **本机数据**沿用 `%APPDATA%\ZGSTokenBar` 下的 `settings.json`（v2）、`codex-token-usage-index.json`（schema 9，完整保留 `historicalBaselineTokens` 历史总账）、`provider-token-ledger-v1.json`（schema 2）、`quota-cache.json`、`codex-imports.v1.dpapi`、`provider-accounts.v1.dpapi`、`cockpit-accounts.json` 与 `network-traffic-history.json`。
- **多平台配额与账号同步**：内置 Codex（本机 OAuth、Bridge 多实例、DPAPI 导入库，保留 `previousReset`）、Claude、Antigravity（本机 CLI + DPAPI 库）、Grok、Cursor、GitHub Copilot、DeepSeek、OpenCode、xAI 与 OpenRouter 监控，通过独立 DPAPI 凭据库直查配额（支持按需一次性从 Cockpit 导入，运行时零依赖），并支持按套餐档位过滤显示。
- **Router v5 实时看板**：直连本机 `http://127.0.0.1:18761` Direct Core + Verify Router v5，实时展示在线验证槽位、等待队列、可搜索历史记录及原始 JSON 详情弹窗。
- **会话隔离命名管道与原生 CLI**：`\\.\pipe\ZGSTokenBar.v1.s<sid>`（内核级拒绝远程客户端）及完整 `ZGSTokenBar.Cli.exe --json` 命令行控制。
- **无遥测、无云同步。**

## 构建与验证

需要 Windows 10/11 (x64)、PowerShell 7（`pwsh`）、Rust stable（见 `rust-toolchain.toml`）与 Node.js 24+（仅用于轻量脚本与门禁验收，零 npm 依赖）：

```powershell
npm run verify
npm run dist
```

`npm run verify` 执行完整的非交互终审门禁（静态检查、Node 契约测试、`cargo test --workspace --locked`、便携打包、5 套独立 CLI 验收及 `git diff --check`）；`npm run dist` 在 `release/` 下生成便携目录、ZIP 与 SHA-256 校验文件。

## 常用 CLI

```powershell
ZGSTokenBar.Cli.exe help --json
ZGSTokenBar.Cli.exe app status --json
ZGSTokenBar.Cli.exe window inspect --json
ZGSTokenBar.Cli.exe config prefs --json
ZGSTokenBar.Cli.exe plugin list --json
ZGSTokenBar.Cli.exe accounts list --json
ZGSTokenBar.Cli.exe codex-accounts quota --json
ZGSTokenBar.Cli.exe cockpit-accounts sync --json
ZGSTokenBar.Cli.exe codex-usage summary --json
ZGSTokenBar.Cli.exe router verify --json
ZGSTokenBar.Cli.exe reset-forecast status --json
```

更多开发与验收约定见 [开发文档](docs/development.md) 与 [隐私与安全](docs/privacy-security.md)。

## 许可证

MIT，详见 [LICENSE](LICENSE)。

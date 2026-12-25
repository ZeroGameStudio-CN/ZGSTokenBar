<p align="center"><img src="assets/readme-icon.png" width="88" alt="ZGSTokenBar 图标" /></p>
<h1 align="center">ZGSTokenBar</h1>

ZGSTokenBar 是一个开源、本地优先的 Windows 任务栏 AI 用量监控工具，采用 **Rust + 原生 Win32/Direct2D 任务栏玻璃 Dock + 懒加载 WebView2 详情面板** 架构，实时追踪对话生成速率（`tok/s`）、多平台配额、Router 验证队列与系统资源指标。

## 核心亮点

- **极致轻量的原生 Rust 体积与内存**：主程序 `ZGSTokenBar.exe` 仅约 **2 MB**，命令行工具 `ZGSTokenBar.Cli.exe` 仅约 **1.5 MB**；任务栏常驻层采用硬件加速 Direct2D 绘制，详情面板使用懒加载 WebView2 并在隐藏 60 秒后自动回收渲染进程，后台常驻内存仅约 **10 MB**。
- **精准滑动窗口 `tok/s` 引擎**：
  - 采用 **30 秒真实时间重叠滑动窗口**（`Σ(tokens × 重叠时长 / 响应时长) / 30s`），各平台与各会话的速率贡献之和严格等于总速率，彻底消除旧版 60 秒非重叠累加导致的 2–4 倍虚高。
  - 将**最近一次 LLM 纯解码速率**（Codex 优先解析 `token_usage_record` 扣除工具耗时，Grok 优先使用 `apiDurationMs`）、**30s 窗口贡献**与**整轮平均速率**清晰拆分展示。
  - 新增 **60 秒 1 秒粒度实时速率曲线**、思考模型 120s 阶段宽限（不再误判静默思考为停止）、AGY 增量偏移解析（修复 256 KiB 截断与单步耗时为 0）及 Claude 乱序事件过滤。
- **100% 兼容现有用户数据与契约**：无缝沿用 `%APPDATA%\ZGSTokenBar` 下的 `settings.json`（v2）、`codex-token-usage-index.json`（schema 9，完整保留 `historicalBaselineTokens` 历史总账）、`provider-token-ledger-v1.json`（schema 2）、`quota-cache.json`、`codex-imports.v1.dpapi`、`cockpit-accounts.json` 与 `network-traffic-history.json`。
- **多平台配额与账号同步**：支持 Codex（本机 OAuth、Bridge 多实例、DPAPI 导入库、Cockpit 同步，保留 `previousReset`）、Claude、Antigravity（本机 + Cockpit）、Grok 与 DeepSeek 余额监控，支持按套餐档位过滤显示。
- **Router v5 实时看板**：直连本机 `http://127.0.0.1:18761` Direct Core + Verify Router v5，实时展示在线验证槽位、等待队列、可搜索历史记录及原始 JSON 详情弹窗。
- **会话隔离命名管道与原生 CLI**：`\\.\pipe\ZGSTokenBar.v1.s<sid>`（内核级拒绝远程客户端）及完整 `ZGSTokenBar.Cli.exe --json` 命令行控制。
- **无遥测、无云同步。**

## 构建与验证

需要 Windows 10/11 (x64)、Rust stable（见 `rust-toolchain.toml`）与 Node.js 24+（仅用于轻量脚本与门禁验收，零 npm 依赖）：

```powershell
npm run verify
npm run dist
```

`npm run verify` 执行完整的非交互终审门禁（静态检查、Node 契约测试、`cargo test --workspace`、便携打包、3 套独立 CLI 验收及 `git diff --check`）；`npm run dist` 在 `release/` 下生成便携目录、ZIP 与 SHA-256 校验文件。

## 常用 CLI

```powershell
ZGSTokenBar.Cli.exe help --json
ZGSTokenBar.Cli.exe app status --json
ZGSTokenBar.Cli.exe window inspect --json
ZGSTokenBar.Cli.exe config prefs --json
ZGSTokenBar.Cli.exe plugin list --json
ZGSTokenBar.Cli.exe codex-accounts quota --json
ZGSTokenBar.Cli.exe cockpit-accounts sync --json
ZGSTokenBar.Cli.exe codex-usage summary --json
ZGSTokenBar.Cli.exe router verify --json
```

更多开发与验收约定见 [开发文档](docs/development.md) 与 [隐私与安全](docs/privacy-security.md)。

## 许可证

MIT，详见 [LICENSE](LICENSE)。

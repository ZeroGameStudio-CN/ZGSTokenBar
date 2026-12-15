<p align="center"><img src="assets/readme-icon.png" width="88" alt="ZGSTokenBar 图标" /></p>
<h1 align="center">ZGSTokenBar</h1>

ZGSTokenBar 是一个开源、本地优先的 Windows 任务栏用量工具。紧凑 Mini 可以吸附任务栏，也可以拖出成为桌面悬浮条。

## 主要能力

- 内置 Claude、Codex 配额 Provider、系统指标，以及随应用打包的 DeepSeek Harness Provider。现有本机 Provider 凭据会被自动识别，无需复制 Key；显式模块开关始终优先。
- 任务栏玻璃 Dock：每个有额度的账号一个圆环，左下角统一百分比角标（剩余额度一律向下取整，圆环与悬浮卡数值一致），右侧为 Router、系统指标和实时 tok/s。开启「任务栏同排显示（实验）」后，点 `+N` 会直接在任务栏同行展开——有空位时优先避让，空间不足或布局探针暂未确认时原地展开并允许覆盖其他任务栏图标（靠托盘侧会自动左移避开托盘），不再强行弹出到任务栏外，收起后回到原座位。仅当整条任务栏宽度都容不下完整单行圆环时，才在按钮旁弹出多行圆环浮层。
- 用量 Provider：Grok（套餐额度与预付余额，静默续期 CLI 登录）、Antigravity（按配额组读取，圆环默认固定 Argon 组，可在设置中切换；其他组将用完时角标变色）、Cursor、Copilot、OpenCode、xAI、OpenRouter、DeepSeek。只访问固定白名单内的官方用量接口。
- 本机 Codex Token 汇总，以及今日、昨日和 30 天 API 等值美元估算。估算使用带日期的模型价格快照，不等同于订阅账单。
- 最近对话的输出 Token、耗时与整轮平均 tok/s；包含思考、工具和等待时间，不等同于纯生成速度。
- 多个 Codex 账号先按 Pro、Plus 分组，同一套餐内再按剩余额度从高到低排序。
- 打开 Cockpit Tools 1.5.8 或更新版本，在「设置 → 模块」点「同步本机账号」，或执行 `ZGSTokenBar.Cli cockpit-accounts sync --json`，可同步本机各平台的账号和已保存额度。用 `cockpit-accounts list --platform antigravity --json` 回读 AGY 账号，任务栏的闲置账号可从 `+N` 查看。
- `ZGSTokenBar.Cli codex-accounts preview --json` 直接列出本机 Cockpit 账号。用 `codex-accounts sync --id <ID> --json` 选中指定账号，或用 `codex-accounts sync --all --json` 同步当前列表。用 `codex-accounts quota --json` 查看额度，`codex-accounts help` 查看全部参数和 JSON 备份导入用法。
- `codex-accounts tiers` 查询显示档位，`codex-accounts tiers --set all` 显示所有档位。`mini overflow expand` 打开任务栏的 `+N`，`mini overflow status` 返回实际展开方式。
- 悬停圆环查看全部窗口、重置时间、速度预测与订阅日期；实时速率悬浮卡汇总会话 tok/s、近 24 小时曲线，以及总 Token / 今日 Token / 缓存命中率。
- Codex 账号悬浮卡在进度条下显示当前窗口上次重置前的剩余额度和本地采样时间。多个账号的同类额度同期回满时，即使之前还剩 98% 或 99%，也会分别记录。剩余 0% 也会显示，缺少记录时隐藏该行。切换窗口可查看相应记录，命令行可用 `codex-accounts quota --json` 查看 `previousReset`。
- 可选“登录时启动”。
- Router 的主任务和验证池保持可见。点项目名或槽位只筛选下方队列、历史和耗时，再点一次或点筛选标签上的 × 取消。悬停可见总占用、平均耗时、各段时间和占比，灰色表示未拆分的历史。点「明细」展开来源、优先级和管理操作。
- 「常规」包含提醒、版本和隐私说明。「模块」管理数据读取和账号。「外观」选择任务栏要显示的账号和档位。
- 类型化 Provider SDK、严格 Manifest、自动生成的内置注册表，以及隔离的进程插件支持。
- 本机命名管道控制 API 和 NativeAOT 命令行工具。
- 无遥测、无云同步。

## 使用

左键拖动区块可换位。拖动 Mini 的空白处可沿任务栏移动整条栏，也可拖到桌面成为悬浮条。关闭悬浮条会将应用隐藏到系统托盘；单击托盘图标可恢复，需完全退出时使用托盘菜单中的“退出”。悬停真实配额胶囊可查看准确重置时间、实时倒计时、新鲜度和用量详情；单击可固定弹窗，单击外部或按 Escape 关闭。

Claude、Codex 和 DeepSeek Harness 会复用各自本机工具已经配置的凭据，ZGSTokenBar 不提供 Provider API Key 输入框。未知或不受支持的 Codex 价格类别会明确显示为“未定价”；混合周期显示为 `≈$1.23+` 这类下限估算，不会错误显示为零。

## 构建与验证

需要 Windows 10 或更高版本。源码构建使用 .NET SDK 10 和 Node.js 24：

```powershell
npm ci
npm run verify
npm run dist
```

`npm run verify` 是完整的非交互终审门禁；`npm run dist` 会在 `release/` 下生成便携版应用和 CLI。

Provider 扩展请看 [Provider 开发](docs/providers.md)，其他说明见 [开发文档](docs/development.md) 和 [隐私与安全](docs/privacy-security.md)。

## 许可证

MIT，详见 [LICENSE](LICENSE)。

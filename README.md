<p align="center"><img src="assets/readme-icon.png" width="88" alt="ZGSTokenBar icon" /></p>
<h1 align="center">ZGSTokenBar</h1>

ZGSTokenBar is an open-source, local-first Windows taskbar companion written in **Rust** with a **Direct2D/DirectWrite** taskbar glass dock and **lazy WebView2** detail panels for monitoring AI token throughput, provider quotas, Router verification queues, and system metrics.

## Highlights

- **Native taskbar and hover cards** use Direct2D. The WebView2 management panel loads on demand. Hover for details, click to pin, and click outside to dismiss. Scroll sessions, process groups, quota windows and Router jobs in either state.
- **Live output** uses a 30-second sliding window.
  - Each completed response contributes in proportion to its overlap with the window. The total includes separate measured and estimated contributions.
  - Separates per-session **Last-LLM decode speed** (excluding tool execution time via Codex `token_usage_record` and Grok `apiDurationMs`) from **30s window contribution** and **whole-turn average**.
  - The estimate stays at full confidence for 120 seconds of silence and fades to zero by 180 seconds. A 240-second history supports the 60-point chart.
- **Local data** uses `%APPDATA%\ZGSTokenBar` (`settings.json` v2, `codex-token-usage-index.json` schema 9 with `historicalBaselineTokens`, `provider-token-ledger-v1.json` schema 2, `quota-cache.json`, `codex-imports.v1.dpapi`, `provider-accounts.v1.dpapi`, `cockpit-accounts.json`, and `network-traffic-history.json`).
- **Multi-provider quota & account sync**: Built-in Codex (OAuth, interactive bridge, DPAPI vault), Claude, Antigravity (local CLI + DPAPI vault), Grok, Cursor, GitHub Copilot, DeepSeek, OpenCode, xAI, and OpenRouter monitoring with independent DPAPI vaults (optional one-shot Cockpit import, zero runtime Cockpit dependency), tier filtering (`free`, `plus`, `pro`, `ultra`, `other`), and `previousReset` tracking.
- **Router v5 Live Board**: Direct Core + Verify Router v5 client (`http://127.0.0.1:18761`) with online verification slots, queues, searchable terminal history, and raw JSON detail modal.
- **Local Named Pipe IPC & native CLI**: Session-scoped named pipe (`\\.\pipe\ZGSTokenBar.v1.s<sid>`, remote clients rejected) and `ZGSTokenBar.Cli.exe` with `--json` readback.
- **No telemetry or cloud sync.**

## Requirements

- Windows 10 or 11 (x64) with Microsoft Edge WebView2 Runtime (preinstalled on Windows 11).
- Building from source: Rust stable (`rust-toolchain.toml`), PowerShell 7 (`pwsh`), and Node.js 24+ (lightweight task/verification runner, zero npm dependencies).

## Build and verify

```powershell
npm run verify
npm run dist
```

`npm run verify` runs the complete non-interactive graduation gate (static hygiene checks, Node contract tests, `cargo test --workspace --locked`, portable packaging, 5 packaged CLI acceptance suites, and `git diff --check`). `npm run dist` creates the portable package, ZIP archive, and SHA-256 checksums under `release/`.

## CLI

```powershell
ZGSTokenBar.Cli.exe help --json
ZGSTokenBar.Cli.exe app status --json
ZGSTokenBar.Cli.exe window inspect --json
ZGSTokenBar.Cli.exe config prefs --json
ZGSTokenBar.Cli.exe plugin list --json
ZGSTokenBar.Cli.exe accounts list --json
ZGSTokenBar.Cli.exe codex-accounts preview --json
ZGSTokenBar.Cli.exe codex-accounts quota --json
ZGSTokenBar.Cli.exe cockpit-accounts sync --json
ZGSTokenBar.Cli.exe codex-usage summary --json
ZGSTokenBar.Cli.exe router verify --json
ZGSTokenBar.Cli.exe router projects --json
ZGSTokenBar.Cli.exe reset-forecast status --json
```

See [development](docs/development.md) and [privacy and security](docs/privacy-security.md).

## License

MIT. See [LICENSE](LICENSE).

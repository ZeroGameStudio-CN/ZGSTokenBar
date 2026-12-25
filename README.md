<p align="center"><img src="assets/readme-icon.png" width="88" alt="ZGSTokenBar icon" /></p>
<h1 align="center">ZGSTokenBar</h1>

ZGSTokenBar is an open-source, local-first Windows taskbar companion written in **Rust** with a **Direct2D/DirectWrite** taskbar glass dock and **lazy WebView2** detail panels for monitoring AI token throughput, provider quotas, Router verification queues, and system metrics.

## Highlights

- **Ultra-light native Rust footprint**: ~2 MB self-contained GUI binary + ~1.5 MB CLI binary, Direct2D hardware-accelerated taskbar dock, and lazy WebView2 panel reclamation after 60 seconds of idle hide (~10 MB idle RAM).
- **Accurate sliding-window `tok/s` engine**:
  - True 30-second time-overlap throughput (`Σ(tokens × overlap / duration) / 30s`) where per-provider and per-session contributions strictly sum to the global total (eliminating 2×–4× non-overlapping rate inflation).
  - Separates per-session **Last-LLM decode speed** (excluding tool execution time via Codex `token_usage_record` and Grok `apiDurationMs`) from **30s window contribution** and **whole-turn average**.
  - Live 60-second 1-second-resolution sparkline, 120s reasoning-model phase grace, incremental AGY transcript parsing (no 256 KiB tail truncation), and Claude out-of-order queue-event filtering.
- **Full data compatibility**: Reads and updates `%APPDATA%\ZGSTokenBar` (`settings.json` v2, `codex-token-usage-index.json` schema 9 with `historicalBaselineTokens`, `provider-token-ledger-v1.json` schema 2, `quota-cache.json`, `codex-imports.v1.dpapi`, `cockpit-accounts.json`, and `network-traffic-history.json`) without migration or data loss.
- **Multi-provider quota & account sync**: Built-in Codex (OAuth, interactive bridge, DPAPI vault, Cockpit), Claude, Antigravity (local + Cockpit), Grok, and DeepSeek balance monitoring with tier filtering (`free`, `plus`, `pro`, `ultra`, `other`) and `previousReset` tracking.
- **Router v5 Live Board**: Direct Core + Verify Router v5 client (`http://127.0.0.1:18761`) with online verification slots, queues, searchable terminal history, and raw JSON detail modal.
- **Local Named Pipe IPC & native CLI**: Session-scoped named pipe (`\\.\pipe\ZGSTokenBar.v1.s<sid>`, remote clients rejected) and `ZGSTokenBar.Cli.exe` with `--json` readback.
- **No telemetry or cloud sync.**

## Requirements

- Windows 10 or 11 (x64) with Microsoft Edge WebView2 Runtime (preinstalled on Windows 11).
- Building from source: Rust stable (`rust-toolchain.toml`) and Node.js 24+ (lightweight task/verification runner, zero npm dependencies).

## Build and verify

```powershell
npm run verify
npm run dist
```

`npm run verify` runs the complete non-interactive graduation gate (static hygiene checks, Node contract tests, `cargo test --workspace`, portable packaging, CLI acceptance suites, and `git diff --check`). `npm run dist` creates the portable package, ZIP archive, and SHA-256 checksums under `release/`.

## CLI

```powershell
ZGSTokenBar.Cli.exe help --json
ZGSTokenBar.Cli.exe app status --json
ZGSTokenBar.Cli.exe window inspect --json
ZGSTokenBar.Cli.exe config prefs --json
ZGSTokenBar.Cli.exe plugin list --json
ZGSTokenBar.Cli.exe codex-accounts preview --json
ZGSTokenBar.Cli.exe codex-accounts quota --json
ZGSTokenBar.Cli.exe cockpit-accounts sync --json
ZGSTokenBar.Cli.exe codex-usage summary --json
ZGSTokenBar.Cli.exe router verify --json
ZGSTokenBar.Cli.exe router projects --json
```

See [development](docs/development.md) and [privacy and security](docs/privacy-security.md).

## License

MIT. See [LICENSE](LICENSE).

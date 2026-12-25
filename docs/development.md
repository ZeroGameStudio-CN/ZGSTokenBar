# Development

Default agent closeout and standing local-update authorization are defined in [AGENTS.md](../AGENTS.md). This page owns the technical build, architecture, ledger, and verification details.

## Requirements

- Windows 10 or 11 (x64)
- Rust stable toolchain (`rust-toolchain.toml`, Edition 2024 / Cargo resolver v3) with MSVC build tools
- Microsoft Edge WebView2 Runtime (preinstalled on Windows 11)
- Node.js 24 or newer (zero npm dependencies; used only as the lightweight test/task runner)
- PowerShell 7 (`pwsh`)

## Workspace Layout

```text
Cargo.toml                    Rust workspace root (3 crates, release opt-level="z", thin LTO)
rust-toolchain.toml           Pinned stable Rust channel
crates/zgs-core/              Settings, sliding-window tok/s engine, unified conversation scanner,
                              token ledgers (schema 9 + v1), DPAPI/AES-GCM vault, quota providers,
                              Router v5 client, Named Pipe IPC, Win32 system metrics
crates/zgs-cli/               Native Rust CLI (packaged as ZGSTokenBar.Cli.exe)
crates/zgs-app/               Native Win32 + Direct2D/DirectWrite taskbar dock, tray icon,
                              host job-object escape, lazy WebView2 SPA panels (embedded HTML/CSS/JS)
assets/                       10 official provider PNG icons, app.manifest, THIRD_PARTY_NOTICES.md
scripts/                      Portable packaging, graduation gate, contract tests, CLI acceptance, cleanup
```

## Commands

```powershell
npm test
npm run build
npm run cli -- help --json
npm run dist
npm run verify
npm run verify:fast
```

`npm run verify` runs the complete non-interactive graduation gate:
1. Phase 0: `scripts/graduation-static-checks.mjs` and fast Node contract tests (`cli-contract`, `plugin-host-contract`, `public-ci-contract`, `graduation-gate`).
2. Phase 1–2: `cargo test --workspace --locked` in an isolated temporary target directory (or locked reuse cache with `--reuse-cache`).
3. Phase 3: `scripts/build-native-portable.ps1` producing the exact 4-file portable directory (`LICENSE`, `THIRD_PARTY_NOTICES.md`, `ZGSTokenBar.Cli.exe`, `ZGSTokenBar.exe`), ZIP archive, and SHA-256 manifest, plus `scripts/task-cleanup.test.mjs`.
4. Phase 4: End-to-end isolated CLI acceptance against the packaged `ZGSTokenBar.Cli.exe`:
   - `scripts/retired-commands-acceptance.mjs`
   - `scripts/codex-accounts-acceptance.mjs`
   - `scripts/config-prefs-acceptance.mjs`
5. Phase 5: `git diff --check` and `git diff --cached --check`.

## Throughput (`tok/s`) & Conversation Scanning

- **Sliding Window Conservation**: Global throughput is computed over a strict 30-second sliding window:
  $$\text{rate}_{\text{total}} = \frac{1}{30} \sum_{i} \text{output\_tokens}_i \cdot \frac{\text{overlap}([s_i, e_i], [t-30, t])}{\max(e_i - s_i, 0.05)}$$
  Per-provider and per-session `windowTokS` values use the exact same overlap integral so their sums strictly equal `totalTokS`, and `sharePercent` sums to 100%.
- **Separate LLM Decode Rate**: Each session reports `lastResponseTokS` (decode speed of the latest completed LLM call, excluding tool runtime) separately from `windowTokS` and whole-turn `turnAvgTokS`.
- **Provider-specific timestamp accuracy**:
  - **Codex**: Uses `token_usage_record` as the authoritative LLM end timestamp (excluding post-LLM tool execution) and only treats real tool invocations (`function_call`/`custom_tool_call`) as `tools` phase; falls back cleanly to legacy `event_msg/token_count`. Opens active files directly to inspect live NTFS length even when directory mtimes lag.
  - **Antigravity (AGY)**: Scans incrementally from saved byte offsets (eliminating 256 KiB tail truncation) and derives turn completion timestamps from step transitions or file modification time so single-step turns produce accurate non-zero durations.
  - **Claude**: Ignores out-of-order `queue-operation` and `attachment` entries when computing turn timing.
  - **Grok**: Prefers `apiDurationMs` over whole-turn `elapsed_ms`.
- **Reasoning-model phase grace**: Active `generating` / `tools` sessions retain their phase across 120 seconds of silent thinking rather than dropping to idle after 5–15 seconds.
- **60-second sparkline**: `sparkline60s` samples the sliding throughput curve at 1-second resolution over the past 60 seconds.

## Data Compatibility & Token Ledger

Production state lives in `%APPDATA%\ZGSTokenBar` (overridable via `ZGSTOKENBAR_DATA_DIRECTORY` for isolated testing):
- `settings.json` (schema v2): Preserves unknown/legacy fields via serde flatten; refuses to overwrite future schema versions (`schemaVersion > 2`).
- `codex-token-usage-index.json` (schema 9): Preserves `historicalBaselineTokens`, `historicalBaselineAt`, per-file `baselineTokens`, and daily model usage under cross-process `.wmt.lock` + atomic `MoveFileExW` writes. Newly discovered post-cutoff sessions compute pre-cutoff `baselineTokens` accurately without double-counting historical totals.
- `provider-token-ledger-v1.json` (schema 2): Tracks AGY, Claude, and Grok daily totals and cache counters.
- `codex-imports.v1.dpapi`: Current-user Win32 DPAPI encrypted vault (`CryptProtectData` / `CryptUnprotectData`), byte-compatible with existing vaults.
- `cockpit-accounts.json` & Cockpit AES-256-GCM account envelopes (`secure-account-storage.key`).
- `quota-cache.json` (including `codexResetHistory` / `previousReset`) & `network-traffic-history.json` (schema 1).

Tests MUST always run against an isolated temporary `ZGSTOKENBAR_DATA_DIRECTORY` and NEVER mutate production data, settings, credentials, or caches.

## Local API & Runtime Isolation

- Local IPC uses a session-scoped Windows Named Pipe (`\\.\pipe\ZGSTokenBar.v1.s<sid>`) with `reject_remote_clients(true)` and 4-byte little-endian length-prefixed JSON frames (max 1 MiB).
- On startup (non-isolated mode), `ZGSTokenBar.exe` checks whether it is inside a terminating host Job Object and relaunches itself detached via an Explorer-parented / breakaway process handshake so agent or shell shutdowns never terminate the running taskbar app.
- Verify live replacements with `ZGSTokenBar.Cli.exe window inspect --json` (PID, executable path, `buildId` SHA-256, `runtime: "rust-win32-d2d-webview2"`, `embeddedInTaskbar`, `displayedTokenTotal`, live `tok/s`) and an external job-object check.

## Task Cleanup

Supported platform: Windows 10/11 with PowerShell 7.

`scripts/cleanup-task.ps1` previews and applies scoped disposal of task-owned temporary directories (`%TEMP%\zgstokenbar-<task-id>-<32 hex>`) and merged local branches listed in `release/task-cleanup/<task-id>/manifest.json`:

```powershell
pwsh -NoProfile -NonInteractive -File scripts/cleanup-task.ps1 -Manifest <absolute-manifest-path>
pwsh -NoProfile -NonInteractive -File scripts/cleanup-task.ps1 -Manifest <absolute-manifest-path> -Apply -ExpectedPlanHash <preview-plan-hash>
```

Verify cleanup invariants with `node --test scripts/task-cleanup.test.mjs`.

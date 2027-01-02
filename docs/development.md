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
Cargo.toml                    Rust workspace root (3 crates, release opt-level="z", thin LTO, CGU=16, dev line-tables-only, dev deps debug=0)
rust-toolchain.toml           Pinned stable Rust channel
crates/zgs-core/              Settings, sliding-window tok/s engine, unified conversation scanner,
                              token ledgers (schema 9 + v1), DPAPI/AES-GCM vault, quota providers,
                              Router v5 client, Named Pipe IPC, Win32 system metrics
crates/zgs-cli/               Native Rust CLI (packaged as ZGSTokenBar.Cli.exe)
crates/zgs-app/               Native Win32 + Direct2D/DirectWrite taskbar dock, tray icon,
                              host job-object escape, lazy WebView2 SPA panels (embedded HTML/CSS/JS)
assets/                       9 official provider PNG icons, icon.ico, readme-icon.png, app.manifest, THIRD_PARTY_NOTICES.md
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
npm run verify:reuse
npm run deploy:local -- -StageDir <verified-export-dir>
npm run review:packet -- --range origin/main..HEAD --out <packet.md> --json
```

`npm run verify` runs the complete non-interactive graduation gate:
1. Phase 0: instant fail-fast `scripts/graduation-static-checks.mjs`.
2. Phase 1–3: `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, `scripts/build-native-portable.ps1` producing the exact 4-file portable directory (`LICENSE`, `THIRD_PARTY_NOTICES.md`, `ZGSTokenBar.Cli.exe`, `ZGSTokenBar.exe`), ZIP archive, and SHA-256 manifest, fast Node contract/UI tests, and `scripts/task-cleanup.test.mjs`. On `--mode=all` runs with `>= 8` CPU cores, tests and portable packaging execute in parallel using separate Cargo target subdirectories (either fresh temporary directories or `<reuse-cache>/tests` and `<reuse-cache>/release` under the locked `--reuse-cache` dir; `ZTB_REUSE_CACHE_DIR` overrides the default temp cache path). When `sccache` is installed on `PATH` and `RUSTC_WRAPPER` is unset (and `ZTB_NO_SCCACHE` is not `1`), the gate and packager automatically enable `RUSTC_WRAPPER=sccache` with `CARGO_INCREMENTAL=0`; warm local `--reuse-cache` debug test runs automatically re-enable `CARGO_INCREMENTAL=1` for fast single-file iteration.
3. Phase 4: End-to-end isolated CLI acceptance against the packaged `ZGSTokenBar.Cli.exe`:
   - `scripts/retired-commands-acceptance.mjs`
   - `scripts/codex-accounts-acceptance.mjs`
   - `scripts/config-prefs-acceptance.mjs`
   - `scripts/reset-forecast-acceptance.mjs`
   - `scripts/mail-sync-acceptance.mjs`
   - `scripts/throughput-acceptance.mjs` verifies `window inspect --json` with a short-lived isolated monitor, including PID, executable, SHA-256, data directory, the recorded and estimated split, completion, and idle output.
4. Phase 5: `git diff --check` and `git diff --cached --check`.
5. Optional `--export-release <empty-dir>`: only after all phases pass, exports the exact verified portable directory, ZIP, SHA-256 manifest, and `verified-export.json` (commit + SHA-256 binding) so local deployment reuses the verified artifact with zero redundant release compilation.

`scripts/deploy-local.ps1` (`npm run deploy:local`) automates local release replacement: verifies a clean `main` synced with `origin/main`, inspects path reparse points while keeping `%APPDATA%\ZGSTokenBar` strictly read-only, consumes `-StageDir` (or runs the graduation gate into an auto-cleaned temp stage), backs up the active `release/ZGSTokenBar-v<ver>` to `release/backups/v<ver>-pre-<short-sha>`, gracefully exits via `ZGSTokenBar.Cli.exe app quit --json`, swaps atomically with SHA-256 checks, relaunches, verifies `window inspect --json` plus an external Win32 `IsProcessInJob` (`NOT_IN_JOB`) check, and conditionally rolls back only if the live/on-disk target is confirmed to still be the newly deployed build. Existing backups are never pruned unless `-KeepBackups <N>` (`N >= 1`) is explicitly supplied.

`scripts/build-review-packet.mjs` (`npm run review:packet`) builds a compact, byte-budgeted (`--max-bytes`, default `130000`) review packet from `--range` or `--staged`, automatically omitting diff-covered lines from `--context <path>:<start>-<end>` slices.

## Live throughput and hover previews

The dock combines recorded output over 30 seconds with a bounded estimate for generating sessions. Calculate the recorded part by multiplying each sample's output by the fraction of its effective interval inside the window and dividing by 30. Reject nonpositive output, inverted intervals, starts at or after the observation time, ends over 5 seconds ahead and effective durations over 900 seconds. Clamp the end to the observation time and extend shorter samples backwards to 500 ms before computing both overlap and duration.

The estimate starts at the later of the generation phase start and the latest recorded end in the session. Use recency-weighted total output divided by total pure model time (180 s half-life, 3× duration-weighted median Winsorized outlier guard on pools of at least three calls, and recency-scaled Empirical Bayes shrinkage toward the same provider and model peer baseline when a session has under 25 s of recent LLM time), preferring recent calls in the same session and model. Without a reference, leave the estimate at zero. Cap the reference at 500 tok/s. Confidence stays at 100% for 120 seconds of silence and falls linearly to zero at 180 seconds.

- Each platform and session contributes its recorded and estimated parts to the total. The 60-point chart evaluates the same window at one-second intervals using historical silence. The global curve sums unrounded platform values. The rightmost point uses the displayed total rounded to one decimal.
- Retain up to 240 seconds of phase history. Keep 64 reference samples even for sparse sessions and preserve all contributions needed by the oldest chart point. Above 4,352 recent calls per incremental log, fold the oldest intervals into a bounded 90-second timeline of millisecond rate changes. Late corrections are limited to retained identities.
- The most recent completed model call, whole-turn elapsed speed and window contribution are separate measurements. Model comparisons group pure model output and duration by provider, model and effort. A platform without a recent model call can still have recorded output.
- Codex waits for all outstanding blocking tool IDs. Late usage corrections preserve call order by completion time. The rotating tail probe checks up to 64 files every ten seconds. Terminal files can occupy unused slots without competing with generating sessions.
- Antigravity classifies old steps before updating a new turn, reconciles completed `PLANNER_RESPONSE` start/TTFT/completion timestamps and completed tool end timestamps read-only from `conversations/<id>.db` (`steps.metadata` `f1`/`f6`/`f7`/`f8`), waits for all parallel tool steps before returning to `generating`, and falls back to the last tool step's `created_at` (with tight inter-event wait caps on non-tool cold replays) when no DB is present. Repeated planner steps preserve their resolved duration or rejection. Claude merges request and message aliases and applies cumulative usage corrections to the original completed interval. Grok retains previous-turn samples in the global window and restricts phase changes to the current turn. A completion without a matching ID exactly at the start boundary belongs to the previous turn. Wall-clock fallback durations are excluded from model speed and estimate references.
- All four hover views use one 640 × 428 Direct2D surface scaled to fit the monitor. Hovering over throughput shows the window, in-progress model counts (grouped by compact family names such as `Neon`, `Carbon`, `Astra`, `Opus`, scoped per provider on hover), provider and session contributions, 84-day activity, costs, cache and network data. Scroll through longer session lists. Click the module or the card to pin it in place, click again to unpin, or click outside the card and dock to dismiss. The original outside click goes to its target. The mouse listener is scoped to the visible preview and does not log input. The × button also closes the card. While pinned, a click on another module switches the pinned view. Hover alone cannot replace it. No pin or hover state is saved. Tray management tools retain explicit controls and use the same dimensions. WebView2 initializes on demand. The native render test can save synthetic Chinese and English PNGs to a fresh directory specified by `ZGSTOKENBAR_PREVIEW_DIR`.

### Native card interactions

Hover over a platform to inspect its speed curve and chats, a time point to inspect its historical speed, a session to view usage and timing, or a calendar cell to see the daily total. Hover over quota rows for individual reset windows, CPU, RAM and GPU for process rankings, and Router rows for tasks, durations and period comparisons. None of these actions changes settings or runs a job.

`ZGSTokenBar.Cli.exe mini preview` accepts `status`, `pin rate|system|router|quota` (optional 1-based account index for quota), `hover <x> <y>` and `click <x> <y>` in logical card coordinates, `scroll <rows>`, `clear` to remove hover focus, `unpin` and `hide`. Use `--json` or the `preview` field of `window inspect --json` to check the view, pinned state, focus and bounds. Visibility reflects the actual native window after rendering. The isolated monitor exercises the same state and frame builder with no visible window.

A CLI click outside the logical card dismisses the preview without injecting a desktop event. Scroll through all quota windows without modifying the provider's primary ring group. The subscription card separates provider-reported expiry, billing cycles and quota resets. A reported zero remains visible. Direct2D 3–4 window quota cards (including Antigravity) and WebView2 quota cards both surface `previousReset` badges/summaries and hover capture timestamps, while 2-window Codex cards also render the per-model averages band. Codex accounts display per-account local-calendar-day totals attributed from synchronous local JSONL logs (`local-jsonl`) when unambiguous and fall back to provider-wide totals otherwise.

- `ZGSTokenBar.Cli.exe accounts quota [--provider <all|antigravity|codex|...>] [--json]` inspects cached quota windows (`remainingPercent` and `previousReset`, including read-only Antigravity backfill from `quota-rate-history.json`) without mutating on-disk state.

Native pointer redraws reuse bounded text layouts and up to two previously rendered frames (6 MiB total for the two extra surfaces). Dismissing the card releases those surfaces. Incremental redraw tests compare the pixels against a full repaint. Set `ZGSTOKENBAR_HOVER_BENCH=1` when running the `native_hover_frames` test with `--nocapture` for local warm-cache frame measurements. Timings exclude window activation, dwell timers and PNG encoding.

## Lists and automation

The right-hand list scrolls while the card is transient or pinned. Scroll over a provider to browse its sessions, then move across to inspect them. The full list retains its own position. Scrollbars only appear on overflow. Raw mouse wheel fallback is limited to the visible card when Windows routes the wheel to the focused window.

- `mini preview status --json` and `window inspect --json` return the normalized row offset, visible end, total rows, provider scope and scroll availability. Router section headings occupy rows.
- `mini overflow expand` and `mini overflow scroll <rows>` browse account rings. `mini width <area> <logical-px>` and `mini collapse|expand|toggle <area>` apply to accounts, router, system and rate. The respective width ranges are 56–480, 24–480, 44–480 and 44–480. Account width limits visible rings. The headless profile can edit an isolated layout without opening a desktop.
- `codex-usage export --output <new.csv> --range 30d --sort output --ascending --json` queries Codex sessions and archives independently of the live file budget. The retained IPC method serves the latest monitored rows, in 4 KiB chunks with a snapshot ID. The CLI reads local files for longer date ranges.
- The ledger processes every new cumulative counter and falls back to usage records for logs without counters. A short restored copy cannot reduce an established Codex entry. Existing historical baselines are preserved. Disabling local usage stops new sampling and leaves historical totals intact.
- Codex 100% quota capacity estimates (tokens and exact per-event API-equivalent USD independently) use synchronous local JSONL `token_count` closed-bucket math (`1..=99` interior ticks with both `k-1` and `k+1` observed, excluding bucket `100` credits overflow and cross-device gaps): `5% <= d < 15%` emits a preliminary estimate with quantization bounds (`[100*Δ/(d+R), 100*Δ/(d-R)]`), while `d >= 15%` passing a 3-segment consistency check emits a formal estimate and archives complete cycles into the schema-v1 `codex-quota-token-history.json` calibration ring buffer (last 3 complete cycles per plan/window plus up to 16 authoritative `knownResets` for reset-card and multi-instance attribution). Incremental 21-day event-timestamp-filtered rollout telemetry is cached in the discardable derived file `codex-quota-calibration-v1.json`, and local burn rates are cross-checked against `/wham/profiles/me` `lifetime_tokens` (`<95%` used, `>=15%` span) to flag multi-device partial coverage without polluting calibrated history. They are calibrated estimates, never authoritative token limits.
- `router verify --json` preserves the original Router records. Each slot has a `currentLease` only for a current business lease. Its `occupiedSeconds` starts at `leasedAt` and its `queueSeconds` stops at that instant. Only a live submission matching both `leaseSubmissionId` and `slotId` can supply a label or a missing start. A queued row's `queueSeconds` continues to advance while waiting. Hover over the slot to see both durations. A stale view freezes its clock.
- Router controls require a pinned management panel, a fresh observation and a matching instance and request. Queue actions also require the selected Direct project and its current queue version. Test controls on fixtures only.

## Data Compatibility & Token Ledger

Production state lives in `%APPDATA%\ZGSTokenBar` (overridable via `ZGSTOKENBAR_DATA_DIRECTORY` for isolated testing):
- `settings.json` (schema v2): Preserves unknown/legacy fields via serde flatten; backs up transitional schema 3 before saving, and rejects unreadable or newer files.
- `codex-token-usage-index.json` (schema 9): Preserves `historicalBaselineTokens`, `historicalBaselineAt`, per-file `baselineTokens`, and daily model usage under cross-process `.wmt.lock` + atomic `MoveFileExW` writes. Newly discovered post-cutoff sessions compute pre-cutoff `baselineTokens` accurately without double-counting historical totals.
- `provider-token-ledger-v1.json` (schema 2): Tracks AGY, Claude, and Grok daily totals and cache counters.
- `codex-imports.v1.dpapi`: Current-user Win32 DPAPI encrypted Codex vault (`CryptProtectData` / `CryptUnprotectData`), byte-compatible with existing vaults.
- `provider-accounts.v1.dpapi`: Current-user Win32 DPAPI encrypted multi-provider vault (`antigravity`, `copilot`, `grok`, `cursor`) for direct native quota checks and OAuth token rotation without any runtime dependency on Cockpit Tools.
- `mail-sync.v1.dpapi` & `mail-sync-state.json`: Optional default-off read-only IMAP (`EXAMINE`) vault (DPAPI encrypted) and non-secret sync watermark state for automatic Google AI/Google One billing email date synchronization over direct TLS or Windows system HTTP proxy (`CONNECT`).
- `cockpit-accounts.json`: Non-secret compatibility summary written on explicit one-shot Cockpit import (`accounts import --from-cockpit` / `cockpit-accounts sync`); Cockpit AES-256-GCM account envelopes (`secure-account-storage.key`) are read only as an optional one-shot import source and are never polled at runtime.
- `quota-cache.json` (including `codexResetHistory` and provider-agnostic `resetHistory` / `previousReset`, with read-only AGY backfill from `quota-rate-history.json`), `reset-forecast-cache.json` (optional reset-forecast cache + deduplicated `notifiedEventIds`), & `network-traffic-history.json` (schema 1).

Tests MUST always run against an isolated temporary `ZGSTOKENBAR_DATA_DIRECTORY` and NEVER mutate production data, settings, credentials, or caches.

### Memory checks

A completed JSONL record can release its large scratch buffer at the end of the poll. A partial record must survive until its newline. The rate calculation consumes the scanner's scratch samples and borrows their keys without changing the retention window or replay limits.

The Codex summary reader folds files into daily aggregates while decoding. An update stores file positions in the lookup table, preserves opaque conversation history as raw JSON, streams the resulting ledger into a locked temporary file and reuses the successfully published rows for the summary. A failed write leaves the previous file in place. Compare the hot summary to a cold reload after modifying both ledgers.

For a memory comparison, run the same isolated CLI input against both release builds. After startup, append long records to the same number of sessions and verify the scan byte count before sampling. Measure both working set and private committed bytes. Record uptime, active sessions, panel visibility and CPU alongside real desktop samples. The isolated monitor omits graphics and background services, so its numbers apply only to the scanner. Repeat the native hover benchmark with the same DPI and data. Do not use forced working-set eviction to measure a saving.

## Local API & Runtime Isolation

- Local IPC uses a session-scoped Windows Named Pipe (`\\.\pipe\ZGSTokenBar.v1.s<sid>`) with `reject_remote_clients(true)` and 4-byte little-endian length-prefixed JSON frames (max 1 MiB). For a non-default data root, both ends append the same normalized data path digest. Isolated clients never fall back to the default pipe. The test monitor accepts only inspection, transient preview commands and shutdown. It runs without a visible UI and expires after 30 seconds.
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

# Features

- Docked or floating compact Mini with topology-aware placement.
- Claude and Codex quota windows with reset time, health, caching, and pace estimates.
- Separate, default-collapsed Grok and Antigravity cards have independent Settings switches. Antigravity reads its model quota through the signed-in local CLI and independent DPAPI vault (`provider-accounts.v1.dpapi`); Grok queries its billing endpoint directly or via vault credentials and reports unavailable when no credential or CLI quota is available.
- Built-in providers (Codex, Claude, Antigravity, Grok, Cursor, GitHub Copilot, DeepSeek, OpenCode, xAI, OpenRouter) with individual module switches and no duplicate API-key entry.
- Local Codex, Claude (including subagent rollouts), Antigravity, and Grok token/cache-hit summaries plus Today, 7d, 30d, and All-Time API-equivalent USD estimates without conversation-content retention.
- Hover over a platform to filter the native session list. Move into the list to browse that platform. The tray usage page also offers model filtering, provider ordering, collapsible ledgers and a 30-day calendar breakdown.
- Local Codex history export covers the latest retained turn per session, including archived rollouts. Date filters use the local start date. The monitor keeps its own smaller working set.
- The quota view separates per-account Codex local-calendar-day usage attributed from local JSONL logs (`local-jsonl` with persistent authoritative `knownResets` across reset cards and multi-instance switches, falling back to provider-wide totals when unobserved or ambiguous), calibrates per-window 100% token and API-equivalent USD capacity via 21-day complete-cycle closed-bucket synchronous JSONL math (`>=5%` preliminary, `>=15%` + 3-segment check + multi-device coverage cross-check archived to `codex-quota-token-history.json` schema v1), and falls back to the outlier-proof median of the last 3 calibrated cycles.
- All native hover lists support the wheel, thumb dragging and click pinning. When the taskbar is narrow, scroll expanded account rings in place.
- Router merges Direct and Verify history before applying the page offset. Partial outages mark the display stale and disable controls.
- Exact known-model pricing accounts for uncached input, cache reads, cache writes, output, and proven long-context requests. Unknown or unsupported pricing remains visible as unpriced or as a partial `≈$…+` lower bound.
- Local CPU, memory, disk, and GPU metrics.
- Start-at-login registration.
- Reorderable Mini blocks with per-block collapse and width preferences. Account width limits the number of visible rings.
- Optional official reset-forecast tracker (`zgstokenbar.monitor.reset-forecast`, off by default): supports custom read-only JSON snapshots (`zgs-reset-forecast/v1`, auto-fallback to public structured `codex-resets.com` / `nextreset.org` feeds) with dock ring badges, native hover-card forecast row, WebView quota banner & history, deduplicated tray balloon alerts, and `ZGSTokenBar.Cli.exe reset-forecast status|refresh|config --json`.
- Current-user named-pipe API and a native Rust CLI.

# Features

- Docked or floating compact Mini with topology-aware placement.
- Claude and Codex quota windows with reset time, health, caching, and pace estimates.
- Separate, default-collapsed Grok and Antigravity cards have independent Settings switches. Antigravity reads its model quota through the signed-in local CLI; Grok reports unavailable when its local CLI cannot expose plan usage.
- Bundled DeepSeek Harness balance Provider with local credential discovery, no duplicate API-key entry, and account-bound cached fallback.
- Codex multi-account display ordered by plan and remaining quota.
- Local Codex token and cache-hit summaries plus Today, Yesterday, and 30-day API-equivalent USD estimates without conversation-content retention.
- Hover over a platform to filter the native session list. Move into the list to browse that platform. The tray usage page also offers model filtering, provider ordering, collapsible ledgers and a 30-day calendar breakdown.
- Local Codex history export covers the latest retained turn per session, including archived rollouts. Date filters use the local start date. The monitor keeps its own smaller working set.
- The quota view separates per-account Codex daily usage when reported by `/wham/profiles/me` (falling back to provider-wide totals), persists per-window 100% token capacity estimates in `codex-quota-token-history.json`, and projects an indicative 100% API-equivalent USD value from recent provider pricing.
- All native hover lists support the wheel, thumb dragging and click pinning. When the taskbar is narrow, scroll expanded account rings in place.
- Router merges Direct and Verify history before applying the page offset. Partial outages mark the display stale and disable controls.
- Exact known-model pricing accounts for uncached input, cache reads, cache writes, output, and proven long-context requests. Unknown or unsupported pricing remains visible as unpriced or as a partial `≈$…+` lower bound.
- Local CPU, memory, disk, and GPU metrics.
- Start-at-login registration.
- Reorderable Mini blocks with per-block collapse and width preferences. Account width limits the number of visible rings.
- Built-in providers with individual switches.
- Current-user named-pipe API and a native Rust CLI.

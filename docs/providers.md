# Providers & Architecture

ZGSTokenBar v3.0.0 is a native single-process Rust application (`crates/zgs-core`, `crates/zgs-app`, `crates/zgs-cli`). All built-in providers live in `crates/zgs-core/src/providers/` and share a unified `QuotaCard` / `QuotaWindow` data model projected into both the Direct2D taskbar dock and the WebView2 detail panel.

## Built-in providers

| Provider | Account / Credential Source | Quota / Balance Endpoint |
| --- | --- | --- |
| Codex | `~/.codex/auth.json`, bridge instances, DPAPI vault (`codex-imports.v1.dpapi`), and optional one-shot Cockpit import | `GET https://chatgpt.com/backend-api/wham/usage` (+ `/wham/profiles/me` and `/wham/rate-limit-reset-credits`) |
| Claude | `~/.claude/.credentials.json` (optional auto-refresh when enabled) | `GET https://api.anthropic.com/api/oauth/usage` |
| Antigravity / Gemini | Local AGY CLI (`agy usage --json`) and DPAPI vault (`provider-accounts.v1.dpapi`, no runtime Cockpit dependency) | Headless `agy usage --json` (closed stdin, `CREATE_NO_WINDOW`, `kill_on_drop`, bounded timeout; isolated per-account staging for vault entries) |
| Grok | `~/.grok/auth.json`, `GROK_OAUTH_TOKEN`, DPAPI vault (`provider-accounts.v1.dpapi`), or `grok usage --json` fallback | `GET https://cli-chat-proxy.grok.com/v1/billing?format=credits` |
| Cursor | Cursor `state.vscdb` (`cursorAuth/accessToken`) and DPAPI vault (`provider-accounts.v1.dpapi`) | `GET https://cursor.com/api/usage-summary` |
| GitHub Copilot | GitHub CLI `hosts.yml`, Copilot `hosts.json` / `apps.json`, and DPAPI vault (`provider-accounts.v1.dpapi`) | `GET https://api.github.com/copilot_internal/user` |
| DeepSeek | `DEEPSEEK_API_KEY` or `~/.deepseek/` / `.env` config | `GET https://api.deepseek.com/user/balance` |
| OpenCode | OpenCode `auth.json` | `GET https://opencode.ai/zen/go/v1/usage` |
| xAI platform | `XAI_MANAGEMENT_API_KEY` / `XAI_API_KEY` + `XAI_TEAM_ID` (or `~/.xai/config.json`) | `GET https://management-api.x.ai/v1/billing/teams/{team}/prepaid/balance` |
| OpenRouter | `OPENROUTER_API_KEY` | `GET https://openrouter.ai/api/v1/credits` |

All provider HTTP requests disable redirects (`Policy::none()`) and enforce bounded streaming reads (`512 KiB` max for JSON responses). Disabled providers make no network calls.

## Taskbar dock & activity policy

- The Direct2D taskbar dock is **40 logical pixels** high (`DOCK_LOGICAL_HEIGHT = 40`).
- `glassDockMaxRings` defaults to **6** (configurable `1..=12` in Settings or via `config prefs --max-rings`).
- Collapsed mode shows active in-use accounts up to the ring cap and folds idle accounts into the `+N` overflow chip; expanded mode renders additional accounts inline with wheel scrolling when the taskbar gap is narrow.
- Activity detection uses a read-only process snapshot excluding ZGSTokenBar and its descendant tree. Codex also matches live `auth.json` bindings across homes.
- **Settings → Appearance & Taskbar Dock** and `mini tiers` filter visible Codex (`free`, `plus`, `pro`, `other`) and Antigravity (`ultra`, `pro`, `free`, `other`) tiers on the dock without altering background quota collection, ledgers, or CLI inspection.
- Taskbar occupancy probing uses fast Win32 bounds immediately on the STA UI thread and refines Win11 XAML icon widths asynchronously on a background MTA thread (`tray-occupancy`).
- Fullscreen applications hide the dock while keeping state clean; `window inspect --json` reports live PID, executable path, `buildId`, bounds, embed status, active models, and throughput.

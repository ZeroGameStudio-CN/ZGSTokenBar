<p align="center"><img src="assets/readme-icon.png" width="88" alt="ZGSTokenBar icon" /></p>
<h1 align="center">ZGSTokenBar</h1>

ZGSTokenBar is an open-source, local-first Windows taskbar companion for monitoring AI usage and system metrics. The compact Mini can dock to a taskbar or float on the desktop.

## Highlights

- Built-in Claude and Codex quota providers plus a bundled DeepSeek Harness Provider. Existing local Provider credentials are detected without copying a key into ZGSTokenBar; an explicit module toggle always wins.
- Local Codex token summaries and Today, Yesterday, and 30-day API-equivalent USD estimates. Estimates follow a dated model-price snapshot and are not subscription invoices.
- Multiple Codex accounts are grouped with Pro accounts before Plus accounts, then sorted by remaining quota within each plan.
- A glass taskbar dock: one ring per account with quota, a shared bottom-left percent chip (remaining is always rounded down, so rings and hovers agree), then Router, system metrics and live tok/s. In experimental taskbar row mode, click `+N` to expand directly inside the taskbar row—preferring a clear gap, or overlapping sibling icons (shifting left of the system tray when needed) without popping out beside the taskbar, and returning to the original seat on collapse. If the entire taskbar row is narrower than the expanded dock, `+N` opens a multi-row ring popover anchored to the chip.
- Usage providers: Grok (plan quota and prepaid balance, silent CLI sign-in renewal), Antigravity (per quota group; the ring follows the Argon group by default, selectable in Settings, and warns when another group runs low), Cursor, Copilot, OpenCode, xAI, OpenRouter and DeepSeek. Only a fixed allowlist of official usage endpoints is contacted.
- Router keeps the active workspaces and verification slots visible. Select a project or slot to filter the queue, results and timing breakdown in place. Select it again or clear the filter chip to restore the aggregate. Details reveals the management controls. Settings groups alerts and version information under General, accounts under Modules and dock visibility under Appearance.
- Hover a ring for every window, reset times, pace forecast and subscription dates; the live-rate hover groups per-chat tok/s, a 24-hour curve, and total / today tokens with the cache hit rate.
- Optional start-at-login registration.
- Typed Provider SDK, strict manifests, generated built-in registry, and isolated process-plugin support.
- Local named-pipe control API and a NativeAOT command-line client.
- No telemetry or cloud sync.

## Use

Left-drag a block to reorder it. Drag the Mini's background to reposition the whole bar along the taskbar or pull it onto the desktop. Closing the bar hides the app to the system tray; click the tray icon to restore it, or use the tray menu's Quit command to exit completely. Hover a real Mini quota capsule to see its exact reset time, live countdown, freshness, and usage details; click to pin the popover. Click outside or press Escape to close it.

Claude, Codex, and DeepSeek Harness reuse credentials already configured by their own local tools. ZGSTokenBar has no Provider API-key field. Unknown or unsupported Codex price classes remain visibly unpriced; a mixed period is shown as a lower-bound estimate such as `≈$1.23+` instead of a false zero.

## Requirements

- Windows 10 or later, x64.
- .NET SDK 10 and Node.js 24 only when building from source.

## Build and verify

```powershell
npm ci
npm run verify
npm run dist
```

`npm run verify` is the complete non-interactive graduation gate. `npm run dist` creates the portable application and CLI artifacts under `release/`.

## CLI

With Cockpit Tools 1.5.8 or later running, use **Sync local accounts** in Settings → Modules or run `cockpit-accounts sync --json` to sync the local Cockpit account libraries and saved quotas. Run `cockpit-accounts list --platform antigravity --json` to review AGY accounts.

Use `codex-accounts preview --json` to discover Codex subscriptions in the local Cockpit library. Run `codex-accounts sync --id <id> --json` for selected accounts or `codex-accounts sync --all --json` for the current list. Read quota windows with `codex-accounts quota --json`. `codex-accounts help` also lists the JSON backup import commands.

Hover a Codex account to see how much quota remained in the selected window before its last reset. The row shows the last recorded percentage, including zero, and the local sample time. When multiple accounts refill together for the same window, even a change from 99% to 100% is recorded. When no reading is available, the row and the CLI window's `previousReset` field are omitted.

```powershell
ZGSTokenBar.Cli.exe settings
ZGSTokenBar.Cli.exe router show --json
ZGSTokenBar.Cli.exe router projects --json
ZGSTokenBar.Cli.exe router project all --json
ZGSTokenBar.Cli.exe router details --json
ZGSTokenBar.Cli.exe router history --json
ZGSTokenBar.Cli.exe router hide --json
ZGSTokenBar.Cli.exe status --json
ZGSTokenBar.Cli.exe plugin list
ZGSTokenBar.Cli.exe mini collapse zgstokenbar.provider.codex
ZGSTokenBar.Cli.exe mini width zgstokenbar.provider.codex 180
ZGSTokenBar.Cli.exe window inspect
```

See [Provider development](docs/providers.md), [development](docs/development.md), and [privacy and security](docs/privacy-security.md).

## License

MIT. See [LICENSE](LICENSE).

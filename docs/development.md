# Development

Default agent closeout and standing local-update authorization are defined in [AGENTS.md](../AGENTS.md). This page owns the technical build and verification details.

## Requirements

- Windows 10 or 11
- .NET SDK 10.0.115 (runtime 10.0.15), pinned without roll-forward
- Node.js 24 or newer, used only as the lightweight test/task runner
- A terminal environment for the CLI-only acceptance workflow

## Layout

```text
src/ZGSTokenBar.Core/          provider, settings, cache, pace
src/ZGSTokenBar.App/           WinForms bar, popovers, tray, settings
src/ZGSTokenBar.PluginSdk/     stable plugin and local API contracts
src/ZGSTokenBar.Host/          plugin lifecycle and typed dispatcher
src/ProcessPlugins/            isolated packaged Provider processes
src/ZGSTokenBar.Transport.NamedPipe/ current-user local transport
src/Plugins/                   typed built-in plugins, including optional Router observation
tests/ZGSTokenBar.Tests/       executable contract suite and visual captures
tools/ZGSTokenBar.Cli/         shipped command-line controller
scripts/                       static UI contracts and portable packaging
```

There is one production runtime. The repository does not contain Electron main, renderer, preload, bridge, installer, or macOS targets.

## Commands

```powershell
npm ci
npm test
npm run build
npm run settings-captures
npm run cli -- status --json
npm run dist
npm run verify
```

For a focused Cockpit API-service check, run:

```powershell
dotnet run --project tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj -c Release -- --cockpit-api-service
```

The persistence and plugin lifecycle regressions can be run independently with
`dotnet run --project tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj -c Release -- --persistence-regressions`.
They use synthetic settings, ledgers and Providers in temporary directories.

Settings font and row geometry after native window creation/reopening can be checked with
`dotnet run --project tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj -c Release -- --settings-layout-regressions`.
Append a temporary capture directory for Chinese/English captures at 96, 144 and 192 DPI.
On the running app, `app settings` followed by `window inspect --json` reports
`settingsVisible` and `settingsFontsMatchLayout` without changing the settings draft.

System metrics sampling and presentation can be checked with
`dotnet run --project tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj -c Release -- --system-usage-regressions`.
Append a temporary capture directory to render Chinese/English populated,
unavailable and long-name cases at 96, 144 and 192 DPI.

`npm run verify` is the graduation gate: static and Node contracts, .NET contracts, single-file App and NativeAOT CLI publication, isolated process-plugin acceptance, deterministic captures, and whitespace validation.

`scripts/build-ai-gateway-observer-plugin.ps1` builds the independently verifiable DeepSeek Harness package. The portable build embeds that exact package so a normal application start can idempotently install the missing bundled version before local-only Provider discovery runs. Version 1.2.5 uses the same length-prefixed frame reader and writer as the host. It installs alongside earlier immutable versions. No runtime package or pricing download is required.

## Task cleanup

**Supported platform: Windows 10/11 with PowerShell 7.** This entry is qualified
for Windows only; macOS/Linux execution has not been qualified. Sharing its skill
instructions to another platform does not extend this support boundary.

The fixed entry is `scripts/cleanup-task.ps1`. Record the authorized
task scope in `release/task-cleanup/<task-id>/manifest.json`, outside the outputs
being removed. A manifest grants no authority by itself and must list only the
current task's disposable outputs and local branches. For example:

```json
{
  "schemaVersion": 1,
  "taskId": "example-task",
  "temporaryRoots": ["C:/Users/you/AppData/Local/Temp/zgstokenbar-example-task-0123456789abcdef0123456789abcdef"],
  "localBranches": [{"name": "codex/example-task", "commit": "<exact 40-character task commit>"}]
}
```

```powershell
pwsh -NoProfile -NonInteractive -File scripts/cleanup-task.ps1 -Manifest <absolute-manifest-path>
pwsh -NoProfile -NonInteractive -File scripts/cleanup-task.ps1 -Manifest <absolute-manifest-path> -Apply -ExpectedPlanHash <preview-plan-hash>
```

Preview records an inventory digest without deleting anything. Apply rechecks the
entry script, manifest, paths, file contents and branch tips against that digest. Only direct
children of the system temporary directory named `zgstokenbar-<task-id>-<32 hex>`
are eligible. Links/reparse points, read-only or open files, changed inventories,
checked-out branches and commits missing from either local or remote-tracking
`main` are refused. Fetch before preparing a branch cleanup; the entry does not
fetch or delete remote branches. Existing worktrees and persistent data are outside
its scope. Files are removed individually and directories only when empty, so a
new file cannot be swept into a recursive deletion. Keep task output directories
exclusive to their owner until cleanup returns.

`preview.json` and `result.json` retain per-target outcomes next to the manifest.
Exit 0 means a successful preview/apply (including already absent targets), 2 means
preflight refusal, and 3 means a partial apply with exact remaining targets. There
are no interactive prompts or force-delete fallbacks. If the host refuses to launch
the entry, retain that external rejection separately; a script cannot override it.
Run `node --test scripts/task-cleanup.test.mjs` for isolated unattended and refusal
cases. These fixtures never use production settings or data roots.

## Linked worktree build outputs

`scripts/cleanup-worktree-builds.ps1` is the Windows PowerShell 7 entry for
separately authorized, reproducible build files left in an inactive linked
worktree. The caller must first establish task closure, absence of active use,
and which exact files have no retention requirement. A manifest does not
grant authority. Worktrees, branches, source, settings, user data and unlisted
files are never targets.

Store `worktree-builds.json` under `release/task-cleanup/<task-id>/`. It has
`schemaVersion` 1, `taskId`, absolute `worktree`, exact `expectedHead` and
`expectedBranch`, non-empty `closureEvidence` and `authorizationRef`, and a
`files` array of objects containing worktree-relative `path`, `bytes` and
lowercase SHA-256 `sha256`. List at most 2,000 files and 512 MiB total. Only
Git-ignored, recognized build files beneath `src` or `tests` project `bin` or
`obj` directories are eligible. The entry refuses linked paths, open files,
dirty or locked worktrees, changed source identities and changed plans.

Preview and apply use the same entry:

```powershell
pwsh -NoProfile -NonInteractive -File scripts/cleanup-worktree-builds.ps1 -Manifest <absolute-manifest-path>
pwsh -NoProfile -NonInteractive -File scripts/cleanup-worktree-builds.ps1 -Manifest <absolute-manifest-path> -Apply -ExpectedPlanHash <preview-plan-hash>
```

Apply rechecks file identities, removes only listed files and removes directories
only if empty. Results are written beside the manifest; inspect any refusal or
partial result before further action. Verify with
`node --test scripts/worktree-builds-cleanup.test.mjs`.

## Acceptance

The optional `zgstokenbar.monitor.router` module is a client of the separately
installed Router monitor at `127.0.0.1:18761`. It is disabled by default and has
no project/journal/Unity dependency. An enabled module refreshes its compact card
every two seconds. The native popup refreshes the current observation independently
of its viewport-sized queue pages and recent history. Explicit paging and filtering
remain on demand. The monitor caches observations across clients. Closing
Token Bar or disabling this module does not stop the monitor or any Editor job.
Enable it in Settings or with `ZGSTokenBar.Cli plugin enable zgstokenbar.monitor.router --json`.

The native window covers project selection, source chat, progress/freshness,
queued-only cancellation and version-bound order changes, qualified stop and
cleanup inspection, filtered/paged history, phase timings/P95 and original CSV
export. Unavailable observations are never rendered as idle. Controls are
instance/request/project bound and are never retried after a lost reply.
The compact bar area contains a state glyph and optional queue-count badge, with
the badge summing waiting requests across all projects with pending work. Running
and blocked requests are excluded using each project's public `queuedCount`; stale
or failed contributing observations make the aggregate unavailable. The selected
project still supplies the execution summary and popup contents.
Hover opens the complete delayed, anchored panel; clicking pins that same window.
The popup has no taskbar entry or window chrome. The shared
pointer timer provides the same leave grace, outside-click and Escape dismissal
as Codex; dialogs/dropdowns retain interaction. Only a pinned view enables
execution controls. Data-only card refreshes do not reset window placement or
dismiss a pinned popup. Screen placement, palette and DPI geometry reuse the bar.
Current execution, queue and recent history share one page with no tab navigation
or scrollbars. Queue pages request the visible row count and bypass background
snapshot polling. History requests only finished requests (successful, failed or
cancelled), excluding queued, running and cleanup-pending work before totals,
date groups, statistics and paging are calculated. The result filter uses
`all` for Direct Core's terminal-only history and `finished` for the legacy
journal. Rows from both engines use their original submission time for display
and cross-project ordering. The date filter can open a calendar for a specific
day, including when Direct Core omits daily metadata. Result breakdowns require
totals from the monitor.
History reads one bounded 100-record window and slices visible
pages locally, keyed by server instance, project and filters. Obsolete read requests
are cancelled; matching in-flight history reads are shared. Outside text or menu
interaction, the first history page refreshes when project counts change or after
60 seconds, with at least ten seconds between automatic attempts. Older pages
retain their snapshot until explicit refresh or context change. The snapshot time
is available with history statistics. Double-click a history row for its result,
timings and resource release status. The detail dialog can copy the original JSON.
History is never used as execution or release authority. Current execution
actions use the existing dark context-menu renderer. Filters are collapsed by
default; full timestamps and waiting/cleanup durations remain in row hover/details.
Wheel gestures page the table under the pointer, including hover previews;
high-resolution partial deltas accumulate and page boundaries do not reread.
The preferred popup body is 760 by 796 logical pixels. A confirmed empty queue
leaves more of the viewport for history. Short desktops clamp the popup to their
working area and retain whole-row pages.
Current, queue and history each have a named rounded surface with consistent
headings and spacing. The bar defaults to the compact icon; the existing expand
control reveals project/phase/elapsed metadata. Router text uses an 11-pixel
logical body size, compact secondary labels and a 12-pixel task title, scaled
with the existing DPI geometry. Full task details remain
in the hover popup. Saved expanded preferences remain effective; old narrow
expanded widths normalize to the readable minimum.
History labels the retained dispatch-to-cleanup interval as resource occupancy.
Known starter refusals have their own result badge; row details show preflight,
dispatch-recovery wait and reported native-runner time separately. Older servers
without those optional fields remain readable.
All-project snapshots skip confirmed idle direct queues (`mode == "direct"`, zero
pending/legacy tasks, `running == false`) while retaining reads for active,
handoff, or incomplete catalog rows. History metrics display slot occupancy,
Editor active time, cleanup wait, other occupied time, and separate unmeasured
history when present, plus cross-project slot overlap and hover/click filtering
(`script_no_cli`) for scripts without observed Unity CLI calls, degrading
cleanly on older monitors.
The project selector has its own full-width surface below the observation/actions
row. Projects sort by cumulative recorded task count, then pending count and a
stable name/key tie-break. The top three remain visible; a selected lower-ranked
project replaces the last visible slot, preserving the two busiest projects.
Overflow follows the same ranking in the styled More menu.
The registered project selector uses flat chips for the current small catalog,
with selected state and pending counts. Switching uses the opaque registered key;
short display labels never select a path. A larger catalog retains every other
project behind the existing styled More menu, without horizontal scrolling.
`ZGSTokenBar.Cli router show --json`, `router hide --json` and `window inspect
--json` expose presentation-only acceptance. Synthetic HTTP, control and capture
checks run with `dotnet run --project tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj
-c Release -- --router-module <temporary-capture-directory>`.
The current task uses a readable method title, separate progress/source lines and
the exact full task/source in hover and accessibility descriptions. An explicit
read-only local performance probe runs with the same command and
`--router-history-benchmark <temporary-output-directory>`; it measures live reads
and cached native page rendering without execution controls or production settings.

The **Work intake** (工单与分拣) inbox icon sits beside Router in the Mini. Left-click it
to pin the same anchored panel host used by Router, with shared screen/DPI
geometry, header and project row. The tables share available space, with a
compact progress section when the confirmed queue is empty.
Pin, close, outside click and Escape use the same popover lifecycle.
Its switch in Settings → Modules is
independent of Router. The two monitors share the same icon slot, highlight
and full-panel hover. There is no intermediate summary card. Disabled monitors
leave no empty slot. The visible panel makes bounded reads; leaving the icon
and panel dismisses the unpinned view. Clicking pins it. Escape and the close
button dismiss either view; text lookup and item actions require a pinned panel.

The intake badge reads the Gateway's `processing_count` every thirty seconds through the installed Zero OS CLI (`api GET /work-items/intake-overview`). The default panel uses the same authorized overview for active items and ready/visible dispatch nodes. A project selection requests that project's overview. Selecting an item opens its original details and timeline. A Gateway that reports the route missing uses the previous counts and recent-item queries. `window inspect --json` exposes the summary counts, status and observation time.

The intake taskbar icon follows that same Gateway observation. A positive count shows a highlighted arrow, a verified idle queue shows an empty tray, and an unavailable observation shows a dim tray with a slash. Like Router, the slot contains an icon with an optional number; its width does not change with status.

The local health check samples existing dock, Codex quota/log, Router and configured intake observations once a minute. It emits a tray warning only after three consecutive failures spanning at least two minutes. An old remote failure is counted only once. Recovery clears the issue silently. A continuing incident is reported once; separate warnings are grouped and spaced at least ten minutes apart. Fullscreen defers notification, and normal fullscreen hiding, a deliberate floating/hidden bar, a verified fallback seat and a progressing log backfill do not count as failures. Resume discards incomplete sequences. Inspect `lastHealthCheckAt`, `healthIssues` and `intakeProcessingCount` in `window inspect --json`; a null intake count means that there is no usable observation. The health check does not start a new provider or service read.
The window uses the current user's managed Zero OS CLI and its existing session. The project list
comes from work item read access; access to a project does not imply that
automatic dispatch is enabled there. The Recent, Triage, Pending and Running chips query the existing bounded list
endpoint with exact project and status/execution filters. All Projects remains
the default; the blocked-only switch composes with the selected view. These are
read-only work-item projections, not a dispatcher service queue. Single-click an
item or enter its number to view its original status and transition history. Diagnostics are requested
only for the selected item and keep the server's authorization and evidence
limits. The diagnosis dialog can copy the bounded, selected-item diagnostics as
JSON. The Zero OS diagnostic-bundle command remains the source of the original
evidence. The timeline presents work-item transitions and current state.

The History view reads up to 24 work items per Gateway page and shows recorded
triage decisions, original notes and archived prechecks. It uses the item's
update order and the current project and blocked filters. Newer and Older
change the Gateway page. History reads occur on opening, paging and explicit
refresh. The visible History view rechecks authorization between page reads and
clears its rows and timeline when access changes or expires. Selecting a row
opens the original item and its transition times. Prechecks display an archived
event only for a transition into the historical archive state.
The previous service journal's runtime and archive receipts require their own Gateway projection.

Handled monitor read failures append timestamp, component, operation, target
identifier, failure code and any HTTP status or collector exit code to
`%LOCALAPPDATA%/ZGSTokenBar/diagnostics/monitor-reads.jsonl`. Repeated identical
failures are limited to one entry per minute. The log rotates to
`monitor-reads.jsonl.previous`. Isolated instances use their explicit data root.
The two tables distinguish connecting/loading, no matching work items, no selected
item and unavailable responses. The timeline never labels an unselected item as
an empty queue. Missing list/history arrays are invalid responses, not empty
results. Loading one item retains the recent list's read state, so the next item
can be selected immediately; in-flight detail reads still cancel on a new
selection. View controls, table paging and all-project navigation use the same
monitor host, sizing and theme as Router. No hidden business reads or new watcher
are added by prewarming.
Visible refresh updates both the recent-item list and selected-item details,
keeping the current item and page. A selected item's keyboard focus follows its
identity when rows reorder; a removed or off-page selection clears the focus.
Rows are updated in place; changed access
clears both surfaces before another read. Closing the window stops reads.
The client stores no work item data on disk.
The default scope is all projects available to the current CLI session. Recent
items in the Recent view merge bounded project reads by update time; a project chip narrows the
scope. Router also starts in its all-project read-only overview: queue rows keep
their project's original order, history merges by submission time, and execution
controls/CSV require a concrete project. Per-project P95 values are not combined.

Mini hovers share a 200 ms dwell delay. Both full monitor panels prepare their
native controls shortly after startup, while hidden; intake prewarming performs
no business reads. Opening and pinning reuse that same prepared window.
Router and intake hovers fade in and out on their shared host without resizing or
moving the content. The narrow icon-to-panel gap and the existing 150 ms leave grace keep
pointer travel stable; returning during fade-out reverses it on the same window.
Switching between these two icons keeps the old panel until the new native frame
is ready after a short 75 ms dwell. Geometry refresh does not restart that lifecycle.
Pinning, Escape, module disable and dragging still dismiss or settle immediately;
the existing animation setting disables the fades.

The first All Projects hover paints the prepared history grid and timing strip
before starting a stale-data refresh. A fresh page keeps its normal polling
cadence. While hidden, the first history read requests enough rows per project
for the viewport and its next page. Totals and timing still cover the full
selection, and paging beyond the prepared rows loads the normal history window.

The collapsed ring row keeps reporting accounts with usage, exhausted quotas,
and accounts needing attention visible. Known zero-usage or inactive healthy
accounts remain counted in +N and appear on explicit expansion, even below the
normal ring limit. Clicking +N expands directly inside the taskbar row—preferring
a clear gap, or overlapping sibling Shell controls (clamped left of the system
tray when space permits, and over the tray only if needed) instead of popping
out beside the taskbar—and restores the saved seat on collapse. If the full
taskbar row cannot fit the expanded single-row dock (or on a non-primary /
vertical row), +N opens a multi-row ring popover anchored to the chip with
access to each account's details. Signed-out modules still belong in Settings. This uses the
reported quota window, never the momentary generation rate; manual hiding wins.

For the optional **Open in ZOS** link, set
`ZGSTOKENBAR_WORKFLOW_WEB_ORIGIN` in the app's environment to the intended HTTPS
web origin (no path, query, or fragment). The original conversation link is
available only when the card supplies a structured conversation ID.
`ZGSTokenBar.Cli intake show|hide --json` controls presentation only;
`window inspect --json` reports the icon bounds in Mini logical coordinates,
panel visibility, pin state, native bounds and aggregate row counts. Run the
isolated fixture with `--intake-observer [capture-directory]` on the test executable.

Codex quota uses the registered interactive homes from
`%LOCALAPPDATA%/ZGS/codex-home-bridge/instances.json` when available, reads each
home's current authentication locally, and deduplicates by account identity.
It does not infer these accounts from an old launcher's saved process IDs.
Each registered account keeps its own quota response and sample time. While
Codex is active these accounts refresh at most once per minute, coalescing
with a recent normal refresh. Other providers retain their configured cadence.
Without an interactive registry the existing local/Cockpit route remains.
The isolated `--interactive-quota` test covers duplicate homes and stale
launcher bindings. `window inspect` reports the number of Codex accounts
actually painted on the bar.

All acceptance is non-interactive and CLI-only. Do not use desktop automation, injected pointer/keyboard input, or user-performed GUI interaction as required evidence.

Each user-facing feature has a supported operation in the shipped CLI, discoverable in help, with a machine-readable result and exit status. Verify the actual command against isolated state, including its readback. A UI shortcut also exposes its visible state. Instructions for clicking a control and internal fixture switches alone do not provide a production CLI operation.

The **Sync local accounts** button under **Settings → Modules** uses `cockpit-accounts sync --json` to read the running Cockpit Tools account directory through its bundled CLI. The saved roster covers all platform libraries. Antigravity and Antigravity IDE share a library, as do CodeBuddy CN and its CLI. Read the snapshot with `cockpit-accounts list [--platform <id>] [--offset <n>] --json`. Antigravity, Copilot, Grok and Cursor use Cockpit's saved quota for additional accounts, with the existing local reading taking precedence for a matching account. Idle accounts appear in `+N`. `window inspect --json` reports `dockAccountCounts` including overflow. Saved accounts, tiers, and quotas are refreshed while Cockpit is running. Expired windows and stale readings show as unavailable.

The same sync follows supported Codex subscriptions using the existing `codex-accounts sync --all` operation. Codex account management and JSON backups are available under **Advanced**. `codex-accounts preview` lists masked labels and selection IDs from the local Cockpit library. `codex-accounts sync --id <id>` follows one or more selected IDs. The enabled Codex provider reads the followed accounts during normal refreshes, including when the Cockpit process is closed. Account renewal in Cockpit is picked up on the next refresh.

For JSON backups, repeat `--file` with `codex-accounts preview` or `codex-accounts import`. The import accepts repeated `--id` or an explicit `--all`. Use `codex-accounts list` to read saved choices, `codex-accounts quota` to read quota windows and sample times, and `codex-accounts remove --id <id>` to remove a saved choice. List results include `nextOffset` for pagination. The desktop profile uses the live app's data directory and schedules a refresh after changing a selection. Put `--profile headless` before the command to use the local store offline. `codex-accounts open` opens the account picker, and `window inspect --json` reports `codexImportVisible`.

Use `mini tiers antigravity --json` to read the AGY display filter and `mini tiers antigravity --set ultra --json` to show only Ultra in the taskbar and +N. AGY supports `free,pro,ultra,other`. Use `mini tiers codex` or `codex-accounts tiers` for Codex (`free,plus,pro,other`). Both accept `--set all` and `--set none`. `mini overflow status|expand|collapse` controls the +N display, including in-row overlap expansion and the multi-row ring popover fallback.

Delegation skills and their policy, prices and installation belong entirely to
their external source repositories. TokenBar has no skill discovery, status UI,
configuration inspector or delegation commands. Removed commands use the normal
unknown-command response without accessing a Codex profile.

The default .NET suite verifies that old preferences cannot restore removed
controls; published CLI acceptance verifies removed commands have no side effects.

- Behavior: deterministic .NET executable tests and Node source contracts.
- Rendering: CLI-generated captures produced by the production renderers.
- Packaged-window properties: `ZGSTokenBar.Cli window inspect`.
- Final gate: `npm run verify`.

If an acceptance requirement has no CLI evidence route, add a focused test, fixture, capture command, or probe before treating it as passed. Starting or replacing a running app is deployment, not acceptance.

The app is self-contained and single-file. Unsigned packages are supported for local use; public releases require Authenticode signing and timestamp verification.

For local replacement builds, publish with a fresh temporary `--artifacts-path`
and output directory. Verify live behavior after restarting the installed file;
its on-disk hash alone does not prove the running behavior matches the source.
`window inspect` reports the loaded App/Core module IDs, the actual UI Token
total. Compare module IDs
with the built DLLs instead of relying on a hash computed from a path after launch.
It reports native screen bounds and topmost state, plus `visible`,
`embeddedInTaskbar`, `taskbarEmbedStatus` and `remoteSession` for diagnosing taskbar
occlusion and remote reconnects. `nativeWindowHandle` and `nativeVisible` report the
Win32 handle and visibility independently of the Form. `embeddedInTaskbar` verifies
the native parent and child style. The reported DPI is the dock's actual render
DPI. Docked placement reads the target taskbar's current native DPI on every
placement check, including reconnects without a DPI message; pixels, size and
hit targets rescale together before checking the available gap. A DPI-only change
keeps the same native child when its taskbar parent still matches, hiding the old
frame until the new size is verified in the row.
Floating windows use their live native DPI, with the last calibrated scale as
the fallback before handle creation, rather than reverting to WinForms' cached DPI.
`--taskbar-dpi-reconnect [capture-directory]` checks repeated 200% → 100% → 150%
changes on the same window, without changing Windows settings.
`--taskbar-window-regressions` on the .NET test
executable checks full-width fit and fallback, detach coordinates, stale-parent
recovery, drag z-order and same-resolution session reconnects. Experimental
embedding reads the primary taskbar's button bounds on a background worker.
A visible bar stays at its existing bounds while a layout read for the same row
is unavailable. A fresh confirmed layout allows resizing and repositioning. A
newly entering or already hidden bar waits for a verified fit. When returning
from beside the taskbar, the same gap must be verified again after two seconds
(`hidden:waiting-for-space` while waiting).
On Remote Desktop, the same verified gap uses a top-level window
(`overlay:remote-session`, `embeddedInTaskbar: false`). If Windows rejects native
attachment, a verified gap in a reserved row uses the same top-level placement
(`overlay:embed-unavailable`). An incompatible parent is retried after a display,
session or Shell change, keeping a usable row overlay steady between changes.
Both modes require a reserved row and yield to fullscreen. Placement does not
modify the Shell layout. When the setting is off, docking uses the adjacent overlay.

Dragging an existing in-row dock horizontally keeps its native parent (or its
remote-session row overlay) and follows the pointer inside verified clear
space. It clamps before task buttons and the tray. Pulling away from the row
leaves a DPI-scaled capture zone before using the normal floating/snap route.
The isolated taskbar-window regressions verify both 100% and 200% movement
without sending pointer or keyboard input.
Dragging a floating bar back to a verified clear gap immediately shows an in-row
preview while held. Intentional entry uses the first fresh, current layout;
missing, stale or crowded layouts still refuse it. A completed background
probe and the watchdog advance a stationary held drag. Release keeps the same
screen position and commits the native parent swap without returning above
the taskbar.
It also reports `recentConversationCount` and
`latestTurnOutputTokensPerSecond`. The latter is output tokens divided by the
entire turn's wall time, including tools and waiting, not server decode throughput.

Conversation measurement incrementally scans all discovered sessions.
Small live appends retain their 8 MiB per-file budget. Cold/new/large backlogs share
up to 32 MiB and roughly 50 ms of scanning per refresh (checked between 64 KiB
reads); checkpoint validation and disk commits are separate from that scan budget.
A complete turn in the last 2 MiB bootstraps immediately; longer turns catch up
across refreshes. Only complete
catch-up is published. Subsequent refreshes parse new
bytes, retaining partial JSONL lines in a bounded memory buffer and validating
file checkpoints before reuse. No conversation content is persisted. Real turn
start/completion times and cumulative counter deltas determine the average;
explicit first-token latency remains a separate metric. Interrupted turns freeze
their timing; dormant unfinished turns show unavailable speed. The lifetime
baseline is unchanged. Completed turn summaries are retained in the existing
local token index for up to 90 days or 500 turns, keyed by session and turn;
prompts and responses are never written. Unchanged terminal turns reuse the
in-memory history instead of
reloading the full token ledger on every fast refresh. New turns, failed-save
retries and due retention still merge with the latest durable index under its
existing cross-process lock. The opt-in `--history-refresh-memory-probe
<temporary-index-copy> <report>` test command compares this refresh path using
an isolated session and ledger, with unchanged on-disk bytes checked.
The tok/s hover lists the most recent sessions (Token in→out, average speed,
first-token latency and cache hit rate) above today's Token total, the 24-hour
curve and cache read/write statistics. Plugin snapshot details continue to
expose the bounded recent view.

On Windows, `conversation-checkpoints-v1/` under the resolved data root retains
one derived parser checkpoint per source path. Every completed scan batch saves
its byte offset, cumulative-counter baseline, active-turn flags, model/route/cost
metadata and bounded response samples using the existing cross-process lock and
atomic replacement primitive. This sidecar never changes the cumulative ledger,
settings or source logs. The format is versioned with the parser semantics and
limited to 512 KiB per file, with a SHA-256 payload digest. It contains no prompt,
message or tool-output body. A partial UTF-8 line is reconstructed and hash-checked
from its original source, rather than copied into the checkpoint.

Restart validates the physical Windows file identity, length, modification time,
prefix and saved-boundary fingerprints before restoring. Unchanged sources require
no JSONL rescan; appended sources continue at the saved position, including an
unfinished catch-up. Normal exit and process termination retain the latest atomic
checkpoint. Truncation, replacement, corruption or failed validation rebuilds only
the affected source; unavailable caches fall back to bounded scanning. A slower
writer cannot replace a later valid offset, and an older app preserves future
cache formats. These caches are disposable and do not migrate the token index.
Running readers also check physical identity before reusing in-memory state, even
when a replacement preserves length and mtime. This opens a metadata handle, not a
JSONL rescan; invalidated state is removed even if the rebuild must wait for its
cold budget. Only recognizable newer `ZGSCV` versions are preserved as future
formats. Broken/truncated headers and damaged payloads increment the process's
cumulative checkpoint-failure counter and are atomically repaired after source
validation, so the next restart can resume normally.
`window inspect --json` reports `conversationCheckpointRestoredCount`,
`conversationRestoredBytes` (sum of restored byte positions),
`conversationScannedBytes` (JSONL bytes scanned in this process) and
`conversationCheckpointFailures` alongside the existing pending count.

The isolated `--conversation-checkpoints` test mode covers normal and forcibly
terminated child processes, partial UTF-8/JSONL lines, append/truncate/replace,
corruption, stale writers, unavailable/future caches and exact ledger preservation.

Live-only refreshes reuse filtered ordering, summaries, model groups and unchanged
window geometry. Recorded changes, filter changes, local midnight, sample
eligibility/expiry and live-dependent sorting invalidate the relevant cache.
Live cells and running durations still refresh from the current sample.
`--usage-clarity-review <capture-directory>` checks these boundaries, strict model
estimation and quota presentation, with synthetic renderer captures and a
500-row projection benchmark.

The primary view also summarizes matching complete output-producing turns,
grouped by configured model, effort and service tier. Average speed is
summed output divided by summed whole-turn duration; the maximum is the highest
individual turn average, not instantaneous decoding speed. Running, interrupted,
stale, partial and invalid-duration turns are excluded. Up to six most recently
active models are visible, with each model's effort/tier rows collected under
one heading. Model identifiers and effort names independently map to stable,
automatically generated high-contrast text accents, without per-model settings
or runtime-random hashes. Unknown/mixed service tiers and missing effort are
excluded from the comparison display; the raw measurements remain available.
Up to four setting combinations are shown
per model, with sample counts; hover lists every combination and the measurement
definition. This comparison alone does not establish model routing.

Quota depletion uses provider-reported percentage changes, independent of the
conversation token-speed table. Cycle fallback and rolling trend projections
remain estimates conditional on continued consumption. `--quota-pace-review`
runs the focused calculation, weighting, reset, freshness, history and UI cases.
When reset precedes exhaustion, the existing pace row shows the estimated
percentage left at reset, using the same trend or explicitly labeled cycle average.
The quota popover keeps one pace row. Its compact Codex Token section leads with
the estimated Token capacity of 100% quota once at least one percentage point
has been observed. The same section retains the recorded amount, sample span
and partial-cycle or local source; a smaller sample shows recorded usage while
the estimate is pending. Without a current observation the section is hidden.
Linear budget goals and separate historical average/peak figures are omitted.
Live Codex usage balances supersede cached reset-credit balances, including zero.
A positive live balance also queries the same account's read-only
`rate-limit-reset-credits` endpoint in the existing refresh, matching the
[upstream backend client](https://github.com/openai/codex/blob/main/codex-rs/backend-client/src/client/rate_limit_resets.rs).
Only confirmed `codex_rate_limits`/legacy `full` credits contribute full rounds.
The optional query has a five-second deadline and 32 KiB response limit; a failed
query preserves valid usage and known cached metadata. No redemption is performed.
A forecast never confirms a future refill. The former Codex account strategy page
and the account/pool display-mode setting were removed; the glass dock shows one
ring per account, and a legacy `codexMiniDisplayMode` key in settings.json is ignored.
The taskbar quota rail has no obsolete goal marker. Quota cards show remaining
percentage once; pinning uses a small icon and the existing interaction footer.
The underlying token history and ledger collection retain their existing behavior.
Future samples and exhausted prior windows cannot establish current exhaustion.
Already-rendered forecasts expire at their window reset or maximum data age;
known exhausted/weekly-blocked quota can remain blocked until its known reset
while refresh is deferred. This prevents stale "until reset" claims after reset.


The model price table includes exact GPT-6 Astra/Sol/Luna and GPT-6.1 Sol prices
from the official model pages checked on 2026-10-23. Known 6-series Fast/Flex/Batch
and Astra/Sol 6.1 Ultrafast multipliers are explicit, using the
[official API price table](https://developers.openai.com/api/docs/pricing?latest-pricing=ultrafast);
unverified model/tier combinations
remain unpriced. These are present-price API equivalents, not subscription bills
or reconstructed historical invoices.

## Token Ledger

Claude’s recent-session view keeps the newest 16 logs in memory. On Windows NTFS it
reads the unprivileged change journal and matches file IDs under the configured
projects directory. Quiet polls reuse the shortlist. Files already open when the
catalog attaches are checked directly because repeated buffered writes may share
a journal record. Namespace changes or a lost cursor rebuild the catalog. On
volumes without usable change records the existing two-poll metadata scan applies.
The lifetime Token ledger still accounts for all source files.


`codex-token-usage-index.json` is the local per-session ledger. It retains accounted
sessions after source files move or disappear. Default and registered Cockpit
homes are combined before deduplication. Each refresh keeps at most 4096 unique
session filenames, newest first, with a fresh slice per home and a rotating pass
over older files so one home or repeated names cannot permanently hide a new log.
Unchanged files are not reparsed, and
appends resume from the last complete JSONL line. The total no longer uses an old
account-wide Profile counter as a floor. Keep this ledger with the app's data
directory when moving machines; do not add totals from separate copies together.
Desktop and built-in/CLI refreshes use the same ledger transaction: acquire the
cross-process file lock, reload the latest index, scan, and atomically commit.
Index loading deserializes once, with a typed schema-header converter rejecting
unsupported headers before they can be normalized. It avoids a second full JSON
DOM without changing ledger locks, write order or accounting. The opt-in
`--ledger-memory-probe baseline|optimized <temporary-index-copy> <report>` test
route compares fresh processes using the same private snapshot and normalized
data fingerprint; it never forces collection in the running App.
Failed writes retain pending session records for retry even after sources disappear;
retry reconciles session watermarks without adding overlapping totals or baselines.
The built-in adapters receive the explicit host data root through `PluginStartContext.HostDataRoot`;
process Providers still receive only their own plugin data directory.
Transient startup read failures defer local recomputation until the ledger can
be loaded; they must not turn a protected on-disk baseline into a lower in-memory
total.

Transient settings read failures also defer auto-discovery, startup registration
and settings saves until the original file can be restored. Plugin stop/start and
refresh share a lifecycle gate; disable rejects queued refreshes and late results.

An explicitly accepted historical starting amount can be established once with
`--token-ledger-baseline <input-index> <tokens> <output-data-directory>` on the
test executable. Schema 8 retains the fixed amount, cutoff timestamp and per-session
watermarks. The displayed total is then the accepted amount plus post-cutover
increments, not the amount plus all observed historical sessions. Late-discovered
sessions are scanned once to exclude pre-cutover usage. The old historical amount
remains an accepted estimate; this operation does not prove it was accurate.
Back up the ledger before installing it; rolling back to a pre-schema-8 app also
requires its matching backup ledger.

For an explicit one-time cold-history import, prepare only missing or older-accounting
sessions from SHA-256 manifests using `scripts/prepare-token-history.ps1` with
`-PackageRoot`, `-IndexPath`, and a new `-StagingRoot`. Optional `-DependencyIdsPath`
selects parent session IDs needed to resolve forks. This command requires local
7-Zip and may hydrate online-only archives; it never deletes original packages.
Each package has a resumable verification receipt.

Run the test executable with `--token-ledger-import <input-index> <staging-home>
<output-data-directory>` to merge prepared JSONL and current local sessions into
a separate output ledger. Review the unresolved count, stop the app, back up its
ledger and merge the latest local increments before replacing it. Remove only
task-created extraction files after verifying the installed ledger. NAS cleanup
must use the storage provider's release-space operation, never package deletion.
Neither import tool is called during ordinary app refresh. Missing source data
cannot be reconstructed from a cumulative total alone.


## Observed conversation export

The CSV action exports every matching observed row, including older retained
rows beyond the visible page. UTF-8 CSV includes full identities, configured
model, recorded response/routing evidence, known metrics and completeness flags;
missing measurements remain empty, metadata formula prefixes are neutralized,
and costs remain API equivalents rather than subscription bills. Unknown
coverage and incomplete counters are never converted to measured zeros.

The fixed CLI command reads the active desktop cache without changing the
popup, rescanning logs or writing user settings:

```powershell
ZGSTokenBar.Cli codex-usage export --output C:/Temp/observed-turns.csv --range 7d --project POB --sort output --json
```

`--range` accepts `retained|today|7d|30d`; `--model`, `--project`, `--search`,
`--sort recent|name|state|started|input|output|cache|cache-hit|cost|speed|first`
and `--ascending` use the shared UI query semantics. Project names are recorded
metadata, not canonical workspace selectors. The destination must be new; CLI
never replaces an existing file. The desktop-only read API returns 4 KiB binary
CSV chunks with a SHA-256 snapshot identity, staying inside the 64 KiB pipe
frame limit. A changed snapshot aborts before destination creation. The CLI
checks the assembled body digest (excluding the output UTF-8 BOM); the existing
plugin-detail projection remains bounded to recent turns. Export construction
has a four-million-character budget and reports an explicit error rather than
truncating rows. No export opens an Editor operation or contacts a provider.

Focused synthetic query, aggregation, CSV, transport-budget and native-window
checks plus renderer captures:

```powershell
dotnet run --project tests/ZGSTokenBar.Tests/ZGSTokenBar.Tests.csproj -c Release -- --conversation-history-panel C:/Temp/history-panel-captures
```


## Live taskbar readouts

The system area's CPU/RAM/disk/GPU tracks and resource/process hover are preserved.
An active Codex account with verified identity keeps its ring when the quota
read fails: unknown quota is shown as a grey dash, independently of the other
account. Signed-out placeholders do not become additional account rings.
The separate live-rates area defaults to collapsed and shows only summed output:
the compact value above a `tok/s` caption in a stable 50-logical-pixel content slot.
K/M/G use powers of 1000 for token rates; rate changes never resize the collapsed
slot. Expanded widths and other modules retain their saved layouts.
Expand it for activity counts and network RX/TX. Its hover
groups the headline rate and recorded/estimated split, chat activity, and system
network in three compact sections; coverage and sample time share the footer.
It reuses module ordering, resizing, pin/dismiss and anchor geometry;
its hover has independent rate content without CPU/process rows. No extra system
process collection runs for the rates hover.

Rates reuse per-response log timestamps and output counters. Each session contributes
only its latest recorded response within the last sixty seconds: output divided by
that response's own elapsed time. The main value is their unrounded sum, unchanged
between response records; it is not divided by a polling window or faded to zero.
The hover shows the latest contributing response timestamp. Missing/expired samples
are unavailable, including sessions with no recorded output; an actual recorded zero
remains zero. Responses under 500 ms retain the existing 500 ms safety floor; missing,
future, reversed or over-fifteen-minute intervals remain excluded. These are logged
response averages including reasoning/request waits, not per-token server decode speed.

In-flight estimates retain their separate three-second window and existing source:
the same session's latest three matching-model responses within ten minutes, then
up to ten matching-model responses within ten minutes as fallback. Only the uncovered
interval after the last response is extrapolated. Missing model/reference data is
unavailable; estimates expire after five seconds without new phase evidence, and
phase counts require evidence within fifteen seconds. Tools/idle phases are never
extrapolated. Estimates stay separately labelled with approx and never contribute
to the primary value. A configured model change cannot change already recorded output.

The existing incremental reader publishes a separate
in-memory rate feed; it does not change durable token accounting/history. The
conversation table's recorded tok/s column and the bar total use the same sampled
per-session values; the total is their unrounded sum. Only each session's latest
turn row displays that session's live window, including a window spanning a turn
boundary. Older rows remain unavailable rather than repeating that contribution.
Filtering and paging do not change the global total. Recorded/estimated shares
remain separate. The distinct whole-turn
average column and CSV whole-turn fields keep their original meaning; transient
live values are not persisted or exported. Both surfaces require the same feed freshness within fifteen seconds and expire
recorded response samples after sixty seconds. `window inspect` exposes `conversationLiveRateTotal`
and `conversationLiveRateCount` for comparison with the bar's common sample.
The existing one-second clock refreshes this feed under the existing non-overlap gate.
Discovery includes every registered home's session date folders, including resumed
older chats, without a conversation-count cap. Session copies are deduplicated
before reading; unchanged logs retain their incremental checkpoints.
Interactive home registrations participate in discovery even without Cockpit's
registry. Home/instance numbers follow that registry independently of quota
account numbers; two homes sharing an account share only its quota, not their
instance label. The activity list reserves a row for each discovered instance
before filling remaining slots. Live-source home metadata wins over copied title
index metadata; historical counters and their cross-process transaction stay unchanged.
`window inspect` includes `observedCodexInstanceNumbers` from parsed recent rows
so a registered-but-unobserved home cannot be mistaken for captured activity.
No second watcher/timer or ledger is added. Unavailable/expired feeds remain
unavailable; pending catch-up and observed session coverage are shown. Historical
records are positioned on their original timestamps, so discovery cannot produce
a current counter burst.

Network reads up, non-loopback/non-tunnel default-gateway adapter byte counters,
not model/process traffic. Discovery is cached thirty seconds, invalidated on read
failure; K/M/G use powers of 1024 per second. No packet interception or network
configuration changes occur. Existing taskbar drag-to-snap/float placement and
user settings remain intact. `window inspect --json` includes the sixty-second recorded-response age limit,
separate three-second estimate window, recorded response timestamp, recorded/estimated rates, generating/tools counts and existing module and
data identity checks.

The taskbar's `N` bar estimates the busiest adapter's link
utilization. Each adapter's higher receive or send rate is compared with its
reported link speed. `window inspect --json` exposes `networkUtilizationPercent`
as 0–100 or null when unavailable.

Left-drag a Dock block across its neighbor and release over the bar to save its
position. Drag the background to move the whole bar. The right-click menu also
moves blocks left or right. The account rings and their overflow chip move
together. `mini status --json`
returns the visible `dockBlocks` with logical bounds. Use `mini move rate accounts --json`
to put the rate before the account block.

The rate hover's Totals block shows cumulative receive/send/combined bytes beside
the existing Token total. Network totals start with the first valid observed
adapter delta and retain that start time across Bar restarts; no pre-existing
traffic is inferred from Token accounting or counters accumulated before startup.
Closed-Bar, reset, unavailable and over-ten-second sampling gaps are excluded.
This remains system-adapter traffic and is independent of the Token ledger.

`network-traffic-history.json` in the resolved user data root uses the existing
locked atomic-write primitive. Checkpoints run in the existing background sample
path every thirty seconds and on normal exit; an abrupt stop can lose the last
unsaved interval. Session checkpoints make retry/normal restart idempotent; an old
writer cannot overwrite a newer session. Invalid or unreadable history is retained
and reported as unavailable rather than replaced by zero. No settings, credentials
or Token data are rewritten. Cumulative byte units use powers of 1024; live rates
keep `/s`. `window inspect --json` exposes cumulative byte values, start/checkpoint
times and save-failure status for read-only verification.

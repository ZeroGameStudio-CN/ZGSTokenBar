# Privacy and security

ZGSTokenBar is local-first. It has no telemetry or cloud sync.

Built-in Claude and Codex integrations read their official local CLI credential stores and contact only the corresponding provider APIs while enabled. The bundled DeepSeek process Provider reads only the documented credential locations in the current user's DeepSeek Harness home and sends the credential only to the fixed official balance endpoint. Provider discovery reuses those same credential loaders, performs no network request, and returns only whether a usable local credential exists. Raw credentials are not copied into settings, caches, host protocol messages, CLI output, logs, or the repository.

The DeepSeek last-success cache contains sanitized balance fields, the original observation time, and a one-way SHA-256 credential fingerprint. The fingerprint prevents a balance obtained with one credential from being shown after an account switch; it is never exposed through the host snapshot or CLI. Missing or unreadable credentials cannot authorize cached fallback.

Local Codex rollout logs are scanned on the machine, and only bounded date/model/pricing-class/token aggregates are retained. Prompt and response text, file paths, session IDs, and account IDs are not retained in the usage index. The displayed USD value is an API-equivalent estimate from a bundled dated price table, not a subscription invoice or proof of an amount charged by OpenAI.

Application state is stored under `%APPDATA%\ZGSTokenBar`. Explicit plugin credential slots use Windows Credential Manager targets under `ZGSTokenBar:plugin:<plugin-id>:<slot>`. The current-user named-pipe API never returns credentials.

**Settings → Modules → Import from Cockpit** accepts Cockpit Tools Codex JSON exports and exported Codex auth JSON files. Saving the selection stores the selected subscription sign-ins in `codex-imports.v1.dpapi` under the active TokenBar data directory, encrypted for the current Windows user. TokenBar reads quotas and renews those sign-ins directly with the provider after Cockpit closes. Uncheck an account and save to remove its imported sign-in. If authorization expires, sign in again and import a fresh export.

Desktop startup isolation diagnostics are stored only under `%LOCALAPPDATA%\ZGSTokenBar\diagnostics\startup-isolation.jsonl`, rotated at approximately 64 KiB with one previous file. They contain timestamps, process/module IDs, isolation outcomes, Job flags and numeric error codes, never command lines, environment variables, account data or exception messages. Custom-data-directory test instances do not write this default log.

Process plugins are installed from either an explicit local `.zgsplugin` package with an explicit digest or a package embedded in the application build. The bundled DeepSeek package is installed only when its version is missing; an existing same-version directory is never overwritten. Archive paths, sizes, declared files, hashes, schemas, timeouts, and post-install drift are validated. Plugin processes are attached to a kill-on-close Job Object, but they still run with the current user's permissions; install only trusted packages.

Usage providers go through one transport that only allows HTTPS requests to a fixed method/host/path allowlist (`UsageEndpoints`) and refuses redirects; response bodies are size-bounded. The error log (`%LOCALAPPDATA%\ZGSTokenBar\diagnostics\errors.log`) passes every entry through `SecretRedactor`, which masks bearer tokens, JWTs, API keys and token-named JSON/query fields.

Disabled Providers make no Provider requests. The public build contains no organization-private endpoints, credentials, deployment topology, or machine-specific paths.

The Work intake icon starts no data collection. The optional window opens on demand and invokes the current
user's managed Zero OS CLI without a shell, using fixed work item reads and one
authorized diagnostic query. TokenBar does not read or copy its session file.
The window keeps bounded, projected fields in memory and does not return
work item content through the local API. The optional browser link uses an
explicit local HTTPS origin.

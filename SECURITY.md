# Security Policy

Enabled built-in ZGSTokenBar providers read existing local CLI/editor credentials only to request their documented quota or read-only balance snapshots. Raw credentials are never returned over the local named-pipe API, CLI output, or UI snapshots. Report vulnerabilities through a private GitHub security advisory.

Include the affected version, reproduction steps, relevant files or requests, and redacted logs. Never attach tokens, complete credential files, conversation contents, or personal paths.

The supported security posture is: no telemetry, no cloud sync, DPAPI CurrentUser encryption for imported account vaults (`codex-imports.v1.dpapi` and `provider-accounts.v1.dpapi`), locked atomic credential refresh, redirect-disabled and size-bounded HTTPS provider requests, current-user DACL named-pipe IPC with remote clients rejected, WebView2 strict CSP and external-drop/navigation blocking, and disabled-provider network isolation.

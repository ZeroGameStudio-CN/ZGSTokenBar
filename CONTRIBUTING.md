# Contributing

Keep changes scoped to the native quota-bar product and preserve its local-first privacy model.

Requirements: Windows 10/11 (x64), Rust stable (`rust-toolchain.toml`), PowerShell 7 (`pwsh`), and Node.js 24+ (zero npm dependencies — `npm install` is not required).

```powershell
npm test
npm run verify
```

Pull requests should summarize user-visible behavior, identify privacy or credential implications, add focused contracts, and update documentation when package names or provider behavior change.

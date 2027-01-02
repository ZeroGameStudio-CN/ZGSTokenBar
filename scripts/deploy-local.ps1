#Requires -Version 7.0

# Guardrailed one-command local deployment and runtime acceptance for ZGSTokenBar (Windows 10/11, PowerShell 7).
# Preserves user data (%APPDATA%\ZGSTokenBar) strictly read-only, verifies SHA-256, backs up the active release,
# gracefully quits, swaps atomically, verifies CLI window inspect + external Win32 job-object escape,
# and conditionally rolls back ONLY if the target instance is confirmed to still be the newly deployed build.

[CmdletBinding()]
param(
  [string] $StageDir,
  [string] $ReleaseRoot,
  [string] $DataDirectory,
  [switch] $PackageOnly,
  [switch] $ReuseCache,
  [switch] $SkipGitCheck,
  [switch] $SkipLaunch,
  [switch] $DryRun,
  [int] $KeepBackups = 0,
  [switch] $Json
)

$ErrorActionPreference = 'Stop'

if ($KeepBackups -lt 0) {
  throw '-KeepBackups must be 0 (no pruning) or a positive integer.'
}

$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$cargoTomlPath = Join-Path $repoRoot 'Cargo.toml'
$cargoToml = Get-Content -LiteralPath $cargoTomlPath -Raw
$versionMatch = [regex]::Match($cargoToml, '(?ms)^\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"')
if (-not $versionMatch.Success) { throw 'Cargo.toml does not define [workspace.package] version.' }
$version = $versionMatch.Groups[1].Value.Trim()
if ([string]::IsNullOrWhiteSpace($version)) { throw 'Cargo.toml version is empty.' }

$expectedPortableFiles = @('LICENSE', 'THIRD_PARTY_NOTICES.md', 'ZGSTokenBar.Cli.exe', 'ZGSTokenBar.exe')

$resolvedReleaseRoot = if ([string]::IsNullOrWhiteSpace($ReleaseRoot)) {
  [IO.Path]::GetFullPath((Join-Path $repoRoot 'release'))
} else {
  [IO.Path]::GetFullPath($ReleaseRoot)
}
$targetAppDir = [IO.Path]::GetFullPath((Join-Path $resolvedReleaseRoot "ZGSTokenBar-v$version"))
$targetAppExe = Join-Path $targetAppDir 'ZGSTokenBar.exe'
$targetCliExe = Join-Path $targetAppDir 'ZGSTokenBar.Cli.exe'
$targetZip = [IO.Path]::GetFullPath((Join-Path $resolvedReleaseRoot "ZGSTokenBar-Portable-v$version.zip"))
$targetChecksums = [IO.Path]::GetFullPath((Join-Path $resolvedReleaseRoot "ZGSTokenBar-v$version-SHA256.txt"))
$backupsRoot = [IO.Path]::GetFullPath((Join-Path $resolvedReleaseRoot 'backups'))

$hasExplicitDataDir = -not [string]::IsNullOrWhiteSpace($DataDirectory)
$effectiveDataDirOverride = if ($hasExplicitDataDir) {
  [IO.Path]::GetFullPath($DataDirectory)
} else {
  $null
}
$resolvedDataDir = if ($hasExplicitDataDir) {
  $effectiveDataDirOverride
} elseif (-not [string]::IsNullOrWhiteSpace($env:APPDATA)) {
  [IO.Path]::GetFullPath((Join-Path $env:APPDATA 'ZGSTokenBar'))
} else {
  [IO.Path]::GetFullPath((Join-Path ([Environment]::GetFolderPath('ApplicationData')) 'ZGSTokenBar'))
}

function Test-SameFullPath([string] $Candidate, [string] $TargetFull) {
  if ([string]::IsNullOrWhiteSpace($Candidate)) { return $false }
  try {
    return [string]::Equals([IO.Path]::GetFullPath($Candidate), $TargetFull, [StringComparison]::OrdinalIgnoreCase)
  } catch {
    return $false
  }
}

function Get-Sha256Lower([string] $Path) {
  $stream = [IO.File]::OpenRead($Path)
  $sha256 = [Security.Cryptography.SHA256]::Create()
  try {
    return ([BitConverter]::ToString($sha256.ComputeHash($stream))).Replace('-', '').ToLowerInvariant()
  } finally {
    $sha256.Dispose()
    $stream.Dispose()
  }
}

function Inspect-PathReparse([string] $Path) {
  $full = [IO.Path]::GetFullPath($Path)
  $exists = Test-Path -LiteralPath $full
  $isReparse = $false
  $linkTarget = $null
  if ($exists) {
    $item = Get-Item -LiteralPath $full -Force
    $isReparse = [bool]($item.Attributes -band [IO.FileAttributes]::ReparsePoint)
    if ($isReparse) {
      $linkTarget = $item.LinkTarget
    }
  }
  return [ordered]@{
    path = $full
    exists = $exists
    isReparsePoint = $isReparse
    linkTarget = $linkTarget
  }
}

function Assert-NoReparseTarget([string] $Path, [string] $Label) {
  $cursor = [IO.Path]::GetFullPath($Path)
  while ($cursor) {
    try { $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop }
    catch [System.Management.Automation.ItemNotFoundException] { $item = $null }
    if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
      throw "$Label must not be or reside under a reparse point or junction: $cursor -> $($item.LinkTarget)"
    }
    $parent = [IO.Directory]::GetParent($cursor)
    $cursor = if ($parent) { $parent.FullName } else { $null }
  }
}

function Assert-NoReparseTree([string] $Path, [string] $Label) {
  Assert-NoReparseTarget $Path $Label
  $full = [IO.Path]::GetFullPath($Path)
  if (-not (Test-Path -LiteralPath $full -PathType Container)) { return }
  $pending = [Collections.Generic.Stack[string]]::new()
  $pending.Push($full)
  while ($pending.Count -gt 0) {
    $dir = $pending.Pop()
    foreach ($entry in Get-ChildItem -LiteralPath $dir -Force) {
      if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "$Label contains a reparse point or junction: $($entry.FullName) -> $($entry.LinkTarget)"
      }
      if ($entry.PSIsContainer) {
        $pending.Push($entry.FullName)
      }
    }
  }
}

function Invoke-Git([string[]] $Arguments) {
  $out = @(& git -C $repoRoot @Arguments 2>&1)
  if ($LASTEXITCODE -ne 0) {
    throw "git $($Arguments -join ' ') failed ($LASTEXITCODE): $($out -join ' ')"
  }
  return ($out -join "`n").Trim()
}

function Parse-ChecksumManifest([string] $ManifestPath) {
  $map = @{}
  foreach ($line in Get-Content -LiteralPath $ManifestPath) {
    $trimmed = $line.Trim()
    if ([string]::IsNullOrWhiteSpace($trimmed)) { continue }
    $m = [regex]::Match($trimmed, '^([0-9a-fA-F]{64})\s+\*?(.+)$')
    if (-not $m.Success) { throw "Malformed checksum line in ${ManifestPath}: $trimmed" }
    $map[$m.Groups[2].Value.Trim()] = $m.Groups[1].Value.ToLowerInvariant()
  }
  return $map
}

function Invoke-ZtbCli([string] $CliPath, [string[]] $Arguments, [string] $DataDirOverride) {
  $psi = [Diagnostics.ProcessStartInfo]::new()
  $psi.FileName = $CliPath
  foreach ($arg in $Arguments) { [void]$psi.ArgumentList.Add($arg) }
  $psi.UseShellExecute = $false
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.CreateNoWindow = $true
  if (-not [string]::IsNullOrWhiteSpace($DataDirOverride)) {
    $psi.Environment['ZGSTOKENBAR_DATA_DIRECTORY'] = $DataDirOverride
  } else {
    [void]$psi.Environment.Remove('ZGSTOKENBAR_DATA_DIRECTORY')
  }
  $proc = [Diagnostics.Process]::Start($psi)
  try {
    $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
    $stderrTask = $proc.StandardError.ReadToEndAsync()
    if (-not $proc.WaitForExit(10000)) {
      try { $proc.Kill() } catch {}
      throw "CLI timed out: $CliPath $($Arguments -join ' ')"
    }
    [void][Threading.Tasks.Task]::WaitAll(@($stdoutTask, $stderrTask), 2000)
    $stdout = if ($stdoutTask.IsCompletedSuccessfully) { $stdoutTask.Result } else { '' }
    $stderr = if ($stderrTask.IsCompletedSuccessfully) { $stderrTask.Result } else { '' }
    $parsed = $null
    if (-not [string]::IsNullOrWhiteSpace($stdout)) {
      try { $parsed = $stdout | ConvertFrom-Json -AsHashtable } catch { $parsed = $null }
    }
    return [ordered]@{
      exitCode = $proc.ExitCode
      stdout = $stdout.Trim()
      stderr = $stderr.Trim()
      json = $parsed
    }
  } finally {
    $proc.Dispose()
  }
}

function Wait-FileUnlocked([string] $Path, [int] $TimeoutMs = 4000) {
  if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return }
  $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
  while ($true) {
    try {
      $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
      $stream.Dispose()
      return
    } catch {
      if ([DateTime]::UtcNow -ge $deadline) {
        throw "File remained locked after ${TimeoutMs}ms: $Path ($($_.Exception.Message))"
      }
      Start-Sleep -Milliseconds 150
    }
  }
}

function Get-RunningAppPidsForExe([string] $ExePath) {
  $normalized = [IO.Path]::GetFullPath($ExePath)
  $pids = [Collections.Generic.List[int]]::new()
  $inaccessiblePids = [Collections.Generic.List[int]]::new()
  $enumerationError = $null
  try {
    foreach ($p in [Diagnostics.Process]::GetProcessesByName('ZGSTokenBar')) {
      $pidValue = $p.Id
      try {
        $modPath = $p.MainModule.FileName
        if ($modPath -and [string]::Equals([IO.Path]::GetFullPath($modPath), $normalized, [StringComparison]::OrdinalIgnoreCase)) {
          $pids.Add([int]$pidValue)
        }
      } catch {
        # Only ignore processes confirmed to have exited; treat AccessDenied or unknown errors fail-closed.
        $stillAlive = $true
        try {
          $stillAlive = -not $p.HasExited
        } catch {
          $stillAlive = [bool](Get-Process -Id $pidValue -ErrorAction SilentlyContinue)
        }
        if ($stillAlive) {
          $inaccessiblePids.Add([int]$pidValue)
        }
      } finally {
        $p.Dispose()
      }
    }
  } catch {
    $enumerationError = $_.Exception.Message
  }
  return [ordered]@{
    pids = $pids.ToArray()
    inaccessiblePids = $inaccessiblePids.ToArray()
    enumerationError = $enumerationError
  }
}

function Test-ExternalProcessJob([int] $ProcessId) {
  if (-not ('ZtbExternalJobCheck' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class ZtbExternalJobCheck {
  [DllImport("kernel32.dll", SetLastError = true)]
  private static extern IntPtr OpenProcess(uint dwDesiredAccess, bool bInheritHandle, uint dwProcessId);

  [DllImport("kernel32.dll", SetLastError = true)]
  private static extern bool IsProcessInJob(IntPtr processHandle, IntPtr jobHandle, out bool result);

  [DllImport("kernel32.dll", SetLastError = true)]
  private static extern bool CloseHandle(IntPtr hObject);

  public static bool QueryInJob(int pid) {
    const uint PROCESS_QUERY_LIMITED_INFORMATION = 0x1000;
    IntPtr handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, (uint)pid);
    if (handle == IntPtr.Zero) {
      throw new InvalidOperationException("OpenProcess failed with Win32 error " + Marshal.GetLastWin32Error());
    }
    try {
      bool inJob = false;
      if (!IsProcessInJob(handle, IntPtr.Zero, out inJob)) {
        throw new InvalidOperationException("IsProcessInJob failed with Win32 error " + Marshal.GetLastWin32Error());
      }
      return inJob;
    } finally {
      CloseHandle(handle);
    }
  }
}
'@
  }
  $inJob = [ZtbExternalJobCheck]::QueryInJob($ProcessId)
  $parentPid = $null
  $parentName = $null
  try {
    $procInfo = Get-CimInstance Win32_Process -Filter "ProcessId=$ProcessId" -ErrorAction SilentlyContinue
    if ($procInfo) {
      $parentPid = [int]$procInfo.ParentProcessId
      $parentInfo = Get-CimInstance Win32_Process -Filter "ProcessId=$parentPid" -ErrorAction SilentlyContinue
      if ($parentInfo) { $parentName = [string]$parentInfo.Name }
    }
  } catch {}
  return [ordered]@{
    pid = $ProcessId
    inJob = $inJob
    status = if ($inJob) { 'IN_JOB' } else { 'NOT_IN_JOB' }
    parentPid = $parentPid
    parentName = $parentName
  }
}

function Copy-PackageSet([string] $SrcDir, [string] $DstDir, [string] $Ver) {
  New-Item -ItemType Directory -Path $DstDir -Force | Out-Null
  $srcAppDir = Join-Path $SrcDir "ZGSTokenBar-v$Ver"
  $srcZip = Join-Path $SrcDir "ZGSTokenBar-Portable-v$Ver.zip"
  $srcChecksums = Join-Path $SrcDir "ZGSTokenBar-v$Ver-SHA256.txt"
  Copy-Item -LiteralPath $srcAppDir -Destination (Join-Path $DstDir "ZGSTokenBar-v$Ver") -Recurse -Force
  if (Test-Path -LiteralPath $srcZip -PathType Leaf) {
    Copy-Item -LiteralPath $srcZip -Destination (Join-Path $DstDir "ZGSTokenBar-Portable-v$Ver.zip") -Force
  }
  if (Test-Path -LiteralPath $srcChecksums -PathType Leaf) {
    Copy-Item -LiteralPath $srcChecksums -Destination (Join-Path $DstDir "ZGSTokenBar-v$Ver-SHA256.txt") -Force
  }
}

function Start-TargetApp([string] $ExePath, [string] $WorkDir, [string] $DataDirOverride) {
  if ([string]::IsNullOrWhiteSpace($DataDirOverride)) {
    $prevDataDir = $env:ZGSTOKENBAR_DATA_DIRECTORY
    $hadDataDir = Test-Path -LiteralPath 'Env:ZGSTOKENBAR_DATA_DIRECTORY'
    try {
      if ($hadDataDir) {
        Remove-Item -LiteralPath 'Env:ZGSTOKENBAR_DATA_DIRECTORY' -ErrorAction SilentlyContinue
      }
      Start-Process -FilePath $ExePath -WorkingDirectory $WorkDir | Out-Null
    } finally {
      if ($hadDataDir) {
        $env:ZGSTOKENBAR_DATA_DIRECTORY = $prevDataDir
      }
    }
    return
  }
  $psi = [Diagnostics.ProcessStartInfo]::new()
  $psi.FileName = $ExePath
  $psi.WorkingDirectory = $WorkDir
  $psi.UseShellExecute = $false
  $psi.Environment['ZGSTOKENBAR_DATA_DIRECTORY'] = [IO.Path]::GetFullPath($DataDirOverride)
  $proc = [Diagnostics.Process]::Start($psi)
  if ($proc) { $proc.Dispose() }
}

function Swap-ReleaseAtomically([string] $SrcPackageRoot, [string] $DstReleaseRoot, [string] $Ver) {
  $guid = [Guid]::NewGuid().ToString('N')
  $stageSwap = Join-Path $DstReleaseRoot ".deploy-stage-$guid"
  $oldHold = Join-Path $DstReleaseRoot ".deploy-old-$guid"
  $dstAppDir = Join-Path $DstReleaseRoot "ZGSTokenBar-v$Ver"
  $dstZip = Join-Path $DstReleaseRoot "ZGSTokenBar-Portable-v$Ver.zip"
  $dstChecksums = Join-Path $DstReleaseRoot "ZGSTokenBar-v$Ver-SHA256.txt"

  $items = @(
    @{ Name = 'app'; Stage = (Join-Path $stageSwap "ZGSTokenBar-v$Ver"); Final = $dstAppDir },
    @{ Name = 'zip'; Stage = (Join-Path $stageSwap "ZGSTokenBar-Portable-v$Ver.zip"); Final = $dstZip },
    @{ Name = 'checksums'; Stage = (Join-Path $stageSwap "ZGSTokenBar-v$Ver-SHA256.txt"); Final = $dstChecksums }
  )

  New-Item -ItemType Directory -Path $DstReleaseRoot -Force | Out-Null
  Copy-PackageSet -SrcDir $SrcPackageRoot -DstDir $stageSwap -Ver $Ver
  New-Item -ItemType Directory -Path $oldHold -Force | Out-Null

  $movedOld = @()
  $movedNew = @()
  $committed = $false
  try {
    foreach ($item in $items) {
      if (-not (Test-Path -LiteralPath $item.Stage)) { continue }
      if (Test-Path -LiteralPath $item.Final) {
        $holdPath = Join-Path $oldHold $item.Name
        Move-Item -LiteralPath $item.Final -Destination $holdPath
        $movedOld += @{ Item = $item; Hold = $holdPath }
      }
    }
    foreach ($item in $items) {
      if (-not (Test-Path -LiteralPath $item.Stage)) { continue }
      Move-Item -LiteralPath $item.Stage -Destination $item.Final
      $movedNew += $item
    }
    $committed = $true
  } catch {
    foreach ($item in @($movedNew | Sort-Object { $_.Name } -Descending)) {
      if (Test-Path -LiteralPath $item.Final) {
        try { Move-Item -LiteralPath $item.Final -Destination $item.Stage } catch {}
      }
    }
    foreach ($entry in @($movedOld | Sort-Object { $_.Item.Name } -Descending)) {
      if (Test-Path -LiteralPath $entry.Hold) {
        try { Move-Item -LiteralPath $entry.Hold -Destination $entry.Item.Final } catch {}
      }
    }
    throw
  } finally {
    if (Test-Path -LiteralPath $oldHold) {
      if ($committed -or @(Get-ChildItem -LiteralPath $oldHold -Force -ErrorAction SilentlyContinue).Count -eq 0) {
        Remove-Item -LiteralPath $oldHold -Recurse -Force -ErrorAction SilentlyContinue
      }
    }
    if (Test-Path -LiteralPath $stageSwap) {
      Remove-Item -LiteralPath $stageSwap -Recurse -Force -ErrorAction SilentlyContinue
    }
  }
}

$startedAt = [Diagnostics.Stopwatch]::StartNew()
$ownedStageDir = $null
$backupDir = $null
$swapped = $false
$wasRunning = $false
$previousPid = $null
$previousBuildId = $null
$previousTokenTotal = $null
$previousAppSha256 = $null
$expectedAppSha256 = $null
$expectedCliSha256 = $null
$expectedZipSha256 = $null

$report = [ordered]@{
  ok = $false
  version = $version
  dryRun = [bool]$DryRun
  commit = $null
  paths = [ordered]@{
    releaseRoot = Inspect-PathReparse $resolvedReleaseRoot
    targetAppDir = Inspect-PathReparse $targetAppDir
    dataDirectory = Inspect-PathReparse $resolvedDataDir
  }
  stageDir = $null
  backupDir = $null
  prunedBackups = @()
  warnings = @()
  pruneError = $null
  previous = [ordered]@{
    wasRunning = $false
    pid = $null
    buildId = $null
    displayedTokenTotal = $null
  }
  deployed = [ordered]@{
    appSha256 = $null
    cliSha256 = $null
    zipSha256 = $null
  }
  live = $null
  jobCheck = $null
  rollback = $null
  elapsedSeconds = 0.0
  error = $null
}

$exitCode = 0
try {
  # 1) Repository identity & git sync check
  $topLevel = [IO.Path]::GetFullPath((Invoke-Git @('rev-parse', '--show-toplevel')))
  if (-not [string]::Equals($topLevel, $repoRoot, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Repository identity mismatch: expected $repoRoot, got $topLevel"
  }
  $headSha = Invoke-Git @('rev-parse', 'HEAD')
  $shortSha = $headSha.Substring(0, 7)
  $report.commit = $headSha

  if (-not $SkipGitCheck) {
    $status = Invoke-Git @('status', '--porcelain')
    if (-not [string]::IsNullOrWhiteSpace($status)) {
      throw "Working tree is not clean. Commit or stash changes before local deploy.`n$status"
    }
    [void](Invoke-Git @('fetch', 'origin'))
    $branch = Invoke-Git @('rev-parse', '--abbrev-ref', 'HEAD')
    if ($branch -ne 'main') {
      throw "Local deploy requires branch 'main' (current: '$branch'). Pass -SkipGitCheck only for isolated tests."
    }
    $originSha = Invoke-Git @('rev-parse', 'origin/main')
    if ($headSha -ne $originSha) {
      throw "HEAD ($headSha) does not match origin/main ($originSha). Push or fast-forward before deploying."
    }
  }

  # 2) Guard deployment directories against unexpected junctions/reparse points (data dir MAY be a junction and stays read-only).
  Assert-NoReparseTarget $resolvedReleaseRoot 'ReleaseRoot'
  Assert-NoReparseTree $targetAppDir 'TargetAppDir'
  Assert-NoReparseTarget $backupsRoot 'BackupsRoot'

  # 3) Resolve or produce verified portable stage
  if ([string]::IsNullOrWhiteSpace($StageDir)) {
    $ownedStageDir = [IO.Path]::GetFullPath((Join-Path ([IO.Path]::GetTempPath()) ("zgstokenbar-deploy-stage-" + [Guid]::NewGuid().ToString('N'))))
    $gateMode = if ($PackageOnly) { 'package' } else { 'all' }
    $gateArgs = @('scripts/graduation-gate.mjs', "--mode=$gateMode", '--export-release', $ownedStageDir)
    if ($ReuseCache) { $gateArgs += '--reuse-cache' }
    Push-Location -LiteralPath $repoRoot
    try {
      & node @gateArgs
      if ($LASTEXITCODE -ne 0) {
        throw "graduation-gate.mjs (--mode=$gateMode) failed with exit code $LASTEXITCODE."
      }
    } finally {
      Pop-Location
    }
    $resolvedStageDir = $ownedStageDir
  } else {
    $resolvedStageDir = [IO.Path]::GetFullPath($StageDir)
    if (-not (Test-Path -LiteralPath $resolvedStageDir -PathType Container)) {
      throw "StageDir does not exist: $resolvedStageDir"
    }
  }
  $report.stageDir = $resolvedStageDir

  # 4) Verify staged package layout, SHA-256 manifest, and optional verified-export.json commit binding
  $stageAppDir = Join-Path $resolvedStageDir "ZGSTokenBar-v$version"
  $stageAppExe = Join-Path $stageAppDir 'ZGSTokenBar.exe'
  $stageCliExe = Join-Path $stageAppDir 'ZGSTokenBar.Cli.exe'
  $stageZip = Join-Path $resolvedStageDir "ZGSTokenBar-Portable-v$version.zip"
  $stageChecksums = Join-Path $resolvedStageDir "ZGSTokenBar-v$version-SHA256.txt"

  Assert-NoReparseTarget $resolvedStageDir 'StageDir'
  if (-not (Test-Path -LiteralPath $stageAppDir -PathType Container)) {
    throw "Staged app directory missing: $stageAppDir"
  }
  Assert-NoReparseTree $stageAppDir 'StagedAppDir'
  Assert-NoReparseTarget $stageZip 'StagedZip'
  Assert-NoReparseTarget $stageChecksums 'StagedChecksums'
  $stageEntries = @(Get-ChildItem -LiteralPath $stageAppDir -Force | Sort-Object Name)
  $nonFileEntries = @($stageEntries | Where-Object { $_.PSIsContainer -or ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) })
  $actualFiles = @($stageEntries | Select-Object -ExpandProperty Name)
  if ($nonFileEntries.Count -gt 0 -or ($actualFiles.Count -ne $expectedPortableFiles.Count) -or (Compare-Object $expectedPortableFiles $actualFiles)) {
    throw "Staged package layout mismatch in ${stageAppDir}: $($actualFiles -join ', ')"
  }
  if (-not (Test-Path -LiteralPath $stageZip -PathType Leaf) -or -not (Test-Path -LiteralPath $stageChecksums -PathType Leaf)) {
    throw "Staged ZIP or SHA-256 manifest missing in $resolvedStageDir"
  }

  $manifestHashes = Parse-ChecksumManifest $stageChecksums
  $zipName = [IO.Path]::GetFileName($stageZip)
  $expectedAppSha256 = $manifestHashes['ZGSTokenBar.exe']
  $expectedCliSha256 = $manifestHashes['ZGSTokenBar.Cli.exe']
  $expectedZipSha256 = $manifestHashes[$zipName]
  if (-not $expectedAppSha256 -or -not $expectedCliSha256 -or -not $expectedZipSha256) {
    throw "SHA-256 manifest is missing one or more required entries in $stageChecksums"
  }
  if ((Get-Sha256Lower $stageAppExe) -ne $expectedAppSha256) { throw 'Staged ZGSTokenBar.exe SHA-256 mismatch.' }
  if ((Get-Sha256Lower $stageCliExe) -ne $expectedCliSha256) { throw 'Staged ZGSTokenBar.Cli.exe SHA-256 mismatch.' }
  if ((Get-Sha256Lower $stageZip) -ne $expectedZipSha256) { throw 'Staged ZIP SHA-256 mismatch.' }

  $verifiedMetaPath = Join-Path $resolvedStageDir 'verified-export.json'
  if (Test-Path -LiteralPath $verifiedMetaPath -PathType Leaf) {
    Assert-NoReparseTarget $verifiedMetaPath 'VerifiedExportMetadata'
    $meta = Get-Content -LiteralPath $verifiedMetaPath -Raw | ConvertFrom-Json -AsHashtable
    if ($meta -isnot [Collections.IDictionary]) {
      throw 'verified-export.json must be a JSON object.'
    }
    foreach ($reqField in @('version', 'commit', 'appSha256', 'cliSha256', 'zipSha256')) {
      if (-not $meta.ContainsKey($reqField) -or $meta[$reqField] -isnot [string] -or [string]::IsNullOrWhiteSpace($meta[$reqField])) {
        throw "verified-export.json missing or empty required field: $reqField"
      }
    }
    if ($meta.version.Trim() -ne $version) {
      throw "verified-export.json version mismatch: expected $version, got $($meta.version)"
    }
    if ($meta.appSha256.Trim().ToLowerInvariant() -ne $expectedAppSha256) {
      throw 'verified-export.json appSha256 mismatch.'
    }
    if ($meta.cliSha256.Trim().ToLowerInvariant() -ne $expectedCliSha256) {
      throw 'verified-export.json cliSha256 mismatch.'
    }
    if ($meta.zipSha256.Trim().ToLowerInvariant() -ne $expectedZipSha256) {
      throw 'verified-export.json zipSha256 mismatch.'
    }
    if ($meta.commit.Trim() -notmatch '^[0-9a-fA-F]{40}$') {
      throw "verified-export.json commit is not a valid 40-character SHA: $($meta.commit)"
    }
    if (-not $SkipGitCheck -and -not [string]::Equals($meta.commit.Trim(), $headSha, [StringComparison]::OrdinalIgnoreCase)) {
      throw "Staged build commit ($($meta.commit)) does not match HEAD ($headSha)."
    }
  }

  $report.deployed.appSha256 = $expectedAppSha256
  $report.deployed.cliSha256 = $expectedCliSha256
  $report.deployed.zipSha256 = $expectedZipSha256

  # 5) Inspect existing live instance (read-only)
  $hasExistingRelease = Test-Path -LiteralPath $targetAppExe -PathType Leaf
  if ($hasExistingRelease) {
    $previousAppSha256 = Get-Sha256Lower $targetAppExe
  }
  if (-not $SkipLaunch -and (Test-Path -LiteralPath $targetCliExe -PathType Leaf)) {
    $inspectBefore = Invoke-ZtbCli -CliPath $targetCliExe -Arguments @('window', 'inspect', '--json') -DataDirOverride $effectiveDataDirOverride
    if ($inspectBefore.exitCode -eq 0 -and $inspectBefore.json -and $inspectBefore.json.ok -eq $true) {
      $r = $inspectBefore.json.result
      if (-not (Test-SameFullPath ([string]$r.executable) $targetAppExe)) {
        throw "Responding ZGSTokenBar instance executable ($($r.executable)) does not match target ($targetAppExe); refusing to deploy."
      }
      $wasRunning = $true
      $previousPid = [int]$r.processId
      $previousBuildId = [string]$r.buildId
      if ($null -ne $r.displayedTokenTotal) { $previousTokenTotal = [long]$r.displayedTokenTotal }
      $report.previous.wasRunning = $true
      $report.previous.pid = $previousPid
      $report.previous.buildId = $previousBuildId
      $report.previous.displayedTokenTotal = $previousTokenTotal
    }
  }

  if ($hasExistingRelease) {
    $candidateName = "v$version-pre-$shortSha"
    $candidateBackup = Join-Path $backupsRoot $candidateName
    if (Test-Path -LiteralPath $candidateBackup) {
      $suffix = (Get-Date).ToString('yyyyMMdd-HHmmss') + '-' + ([Guid]::NewGuid().ToString('N').Substring(0, 4))
      $candidateBackup = Join-Path $backupsRoot "$candidateName-$suffix"
    }
    $backupDir = [IO.Path]::GetFullPath($candidateBackup)
    $report.backupDir = $backupDir
  }

  if ($DryRun) {
    $report.ok = $true
    $exitCode = 0
  } else {
    # 6) Backup currently deployed release before quitting/replacing
    if ($hasExistingRelease) {
      New-Item -ItemType Directory -Path $backupsRoot -Force | Out-Null
      Copy-PackageSet -SrcDir $resolvedReleaseRoot -DstDir $backupDir -Ver $version
      $backupAppExe = Join-Path (Join-Path $backupDir "ZGSTokenBar-v$version") 'ZGSTokenBar.exe'
      if ((Get-Sha256Lower $backupAppExe) -ne $previousAppSha256) {
        throw "Backup SHA-256 verification failed for $backupAppExe"
      }
    }

    # 7) Gracefully quit live instance
    if (-not $SkipLaunch -and $wasRunning) {
      $quitRes = Invoke-ZtbCli -CliPath $targetCliExe -Arguments @('app', 'quit', '--json') -DataDirOverride $effectiveDataDirOverride
      if ($quitRes.exitCode -ne 0 -or -not ($quitRes.json -and $quitRes.json.ok -eq $true)) {
        throw "Graceful app quit failed: $($quitRes.stdout) $($quitRes.stderr)"
      }
      $quitDeadline = [DateTime]::UtcNow.AddSeconds(12)
      $lastScan = $null
      while ([DateTime]::UtcNow -lt $quitDeadline) {
        $alive = $false
        if ($previousPid -and (Get-Process -Id $previousPid -ErrorAction SilentlyContinue)) { $alive = $true }
        $lastScan = Get-RunningAppPidsForExe $targetAppExe
        if ($lastScan.enumerationError -or $lastScan.pids.Count -gt 0 -or $lastScan.inaccessiblePids.Count -gt 0) { $alive = $true }
        if (-not $alive) { break }
        Start-Sleep -Milliseconds 150
      }
      if ($null -eq $lastScan) { $lastScan = Get-RunningAppPidsForExe $targetAppExe }
      if ($lastScan.enumerationError) {
        throw "Unable to verify ZGSTokenBar process exit: $($lastScan.enumerationError)"
      }
      if ($lastScan.inaccessiblePids.Count -gt 0) {
        throw "Unable to confirm ZGSTokenBar exit; inaccessible process(es): $($lastScan.inaccessiblePids -join ', ')"
      }
      if (($previousPid -and (Get-Process -Id $previousPid -ErrorAction SilentlyContinue)) -or
          ($lastScan.pids.Count -gt 0)) {
        throw "Existing ZGSTokenBar instance did not exit cleanly within 12s."
      }
      Wait-FileUnlocked $targetAppExe 4000
      Wait-FileUnlocked $targetCliExe 4000
    } elseif (-not $SkipLaunch) {
      $scanBefore = Get-RunningAppPidsForExe $targetAppExe
      if ($scanBefore.enumerationError) {
        throw "Unable to inspect running ZGSTokenBar processes before swap: $($scanBefore.enumerationError)"
      }
      if ($scanBefore.inaccessiblePids.Count -gt 0) {
        throw "Inaccessible ZGSTokenBar process(es) ($($scanBefore.inaccessiblePids -join ', ')) cannot be verified as unrelated to $targetAppExe; exit cleanly before deploying."
      }
      if ($scanBefore.pids.Count -gt 0) {
        throw "Existing ZGSTokenBar process(es) ($($scanBefore.pids -join ', ')) are running from $targetAppExe but did not answer window inspect; exit cleanly before deploying."
      }
    }

    # 8) Atomic file replacement & post-copy SHA-256 verification
    Swap-ReleaseAtomically -SrcPackageRoot $resolvedStageDir -DstReleaseRoot $resolvedReleaseRoot -Ver $version
    $swapped = $true
    if ((Get-Sha256Lower $targetAppExe) -ne $expectedAppSha256) { throw 'Deployed ZGSTokenBar.exe SHA-256 mismatch.' }
    if ((Get-Sha256Lower $targetCliExe) -ne $expectedCliSha256) { throw 'Deployed ZGSTokenBar.Cli.exe SHA-256 mismatch.' }
    if ((Get-Sha256Lower $targetZip) -ne $expectedZipSha256) { throw 'Deployed ZIP SHA-256 mismatch.' }

    # 9) Launch & runtime acceptance + external Win32 job-object check
    if (-not $SkipLaunch) {
      Start-TargetApp -ExePath $targetAppExe -WorkDir $targetAppDir -DataDirOverride $effectiveDataDirOverride

      $blockingIssues = @('settings_read_only', 'network_history_save_failed', 'taskbar_detached', 'usage_stale')
      $liveResult = $null
      $inspectDeadline = [DateTime]::UtcNow.AddSeconds(25)
      while ([DateTime]::UtcNow -lt $inspectDeadline) {
        Start-Sleep -Milliseconds 250
        $probe = Invoke-ZtbCli -CliPath $targetCliExe -Arguments @('window', 'inspect', '--json') -DataDirOverride $effectiveDataDirOverride
        if ($probe.exitCode -ne 0 -or -not ($probe.json -and $probe.json.ok -eq $true)) { continue }
        $r = $probe.json.result
        if (-not $r.processId -or ($previousPid -and [int]$r.processId -eq $previousPid)) { continue }
        if (-not [string]::Equals([string]$r.buildId, $expectedAppSha256, [StringComparison]::OrdinalIgnoreCase)) { continue }
        if (-not (Test-SameFullPath ([string]$r.executable) $targetAppExe)) { continue }
        $liveResult = $r
        $needsEmbed = (-not [bool]$r.remoteSession) -and (-not [bool]$r.embeddedInTaskbar)
        $needsTokens = ($null -ne $previousTokenTotal -and $previousTokenTotal -gt 0 -and ([long]($r.displayedTokenTotal ?? 0) -le 0))
        $activeBlocking = @($r.healthIssues | Where-Object { $_ -in $blockingIssues })
        if ([bool]$r.responsive -and (-not $needsEmbed) -and (-not $needsTokens) -and ($activeBlocking.Count -eq 0)) {
          break
        }
      }

      if ($null -eq $liveResult) {
        throw 'New ZGSTokenBar instance did not answer window inspect --json with expected buildId and path within 25s.'
      }
      if ([string]$liveResult.runtime -ne 'rust-win32-d2d-webview2') {
        throw "Unexpected runtime reported: $($liveResult.runtime)"
      }
      if (-not [bool]$liveResult.responsive) {
        throw 'New ZGSTokenBar instance reported responsive=false.'
      }
      $finalBlocking = @($liveResult.healthIssues | Where-Object { $_ -in $blockingIssues })
      if ($finalBlocking.Count -gt 0) {
        throw "New ZGSTokenBar instance reported blocking healthIssues: $($finalBlocking -join '; ')"
      }
      if ((-not [bool]$liveResult.remoteSession) -and (-not [bool]$liveResult.embeddedInTaskbar)) {
        throw 'New ZGSTokenBar instance did not embed in taskbar.'
      }
      if ($null -ne $previousTokenTotal -and $previousTokenTotal -gt 0) {
        $newTokens = [long]($liveResult.displayedTokenTotal ?? 0)
        $minAllowed = [long][math]::Floor($previousTokenTotal * 0.99)
        if ($newTokens -lt $minAllowed) {
          throw "Displayed token total regressed unexpectedly: previous=$previousTokenTotal, new=$newTokens"
        }
      }

      # External Win32 job-object escape check (allow brief settle if launcher handoff just finished)
      $jobInfo = $null
      $jobDeadline = [DateTime]::UtcNow.AddSeconds(6)
      while ([DateTime]::UtcNow -lt $jobDeadline) {
        $jobInfo = Test-ExternalProcessJob ([int]$liveResult.processId)
        if (-not $jobInfo.inJob) { break }
        Start-Sleep -Milliseconds 250
        $recheck = Invoke-ZtbCli -CliPath $targetCliExe -Arguments @('window', 'inspect', '--json') -DataDirOverride $effectiveDataDirOverride
        if ($recheck.exitCode -eq 0 -and $recheck.json -and $recheck.json.ok -eq $true) {
          $liveResult = $recheck.json.result
        }
      }
      if ($null -eq $jobInfo -or $jobInfo.inJob) {
        throw "Live ZGSTokenBar PID $($liveResult.processId) is still inside a host Job Object (IN_JOB)."
      }

      $report.live = [ordered]@{
        pid = [int]$liveResult.processId
        executable = [string]$liveResult.executable
        buildId = [string]$liveResult.buildId
        dataDirectory = [string]$liveResult.dataDirectory
        runtime = [string]$liveResult.runtime
        embeddedInTaskbar = [bool]$liveResult.embeddedInTaskbar
        responsive = [bool]$liveResult.responsive
        healthIssues = @($liveResult.healthIssues)
        displayedTokenTotal = [long]($liveResult.displayedTokenTotal ?? 0)
        observedOutputTokensPerSecond = $liveResult.observedOutputTokensPerSecond
      }
      $report.jobCheck = $jobInfo
    }

    $report.ok = $true
  }
} catch {
  $report.error = $_.Exception.Message
  $exitCode = 1

  # Conditional rollback strictly limited to confirmed newly-updated instance & on-disk binary.
  if ($swapped -and $backupDir -and (Test-Path -LiteralPath $backupDir -PathType Container)) {
    $rollbackInfo = [ordered]@{ attempted = $false; status = 'skipped_indeterminate'; reason = $null }
    try {
      $diskMatchesNew = (Test-Path -LiteralPath $targetAppExe -PathType Leaf) -and ((Get-Sha256Lower $targetAppExe) -eq $expectedAppSha256)
      $liveConfirmedNewOrAbsent = $false
      $liveNeedsQuit = $false
      if ($SkipLaunch) {
        $liveConfirmedNewOrAbsent = $true
      } else {
        $probe = if (Test-Path -LiteralPath $targetCliExe -PathType Leaf) {
          Invoke-ZtbCli -CliPath $targetCliExe -Arguments @('window', 'inspect', '--json') -DataDirOverride $effectiveDataDirOverride
        } else { $null }
        if ($probe -and $probe.exitCode -eq 0 -and $probe.json -and $probe.json.ok -eq $true) {
          $exeMatches = Test-SameFullPath ([string]$probe.json.result.executable) $targetAppExe
          if ($exeMatches -and [string]::Equals([string]$probe.json.result.buildId, $expectedAppSha256, [StringComparison]::OrdinalIgnoreCase)) {
            $liveConfirmedNewOrAbsent = $true
            $liveNeedsQuit = $true
          } elseif (-not $exeMatches) {
            $rollbackInfo.reason = "Live instance executable ($($probe.json.result.executable)) does not match target ($targetAppExe)."
          } else {
            $rollbackInfo.reason = "Live instance buildId ($($probe.json.result.buildId)) does not match newly deployed buildId ($expectedAppSha256)."
          }
        } else {
          $rbScan = Get-RunningAppPidsForExe $targetAppExe
          if ($rbScan.enumerationError) {
            $rollbackInfo.reason = "Unable to inspect target processes for rollback: $($rbScan.enumerationError)"
          } elseif ($rbScan.inaccessiblePids.Count -gt 0) {
            $rollbackInfo.reason = "Cannot confirm absence of target process; inaccessible PID(s): $($rbScan.inaccessiblePids -join ', ')"
          } elseif ($rbScan.pids.Count -eq 0) {
            $liveConfirmedNewOrAbsent = $true
          } else {
            $rollbackInfo.reason = 'Target executable process is running but window inspect could not confirm buildId.'
          }
        }
      }

      if ($diskMatchesNew -and $liveConfirmedNewOrAbsent) {
        $rollbackInfo.attempted = $true
        if ($liveNeedsQuit) {
          [void](Invoke-ZtbCli -CliPath $targetCliExe -Arguments @('app', 'quit', '--json') -DataDirOverride $effectiveDataDirOverride)
          $rbDeadline = [DateTime]::UtcNow.AddSeconds(10)
          while ([DateTime]::UtcNow -lt $rbDeadline) {
            $waitScan = Get-RunningAppPidsForExe $targetAppExe
            if (-not $waitScan.enumerationError -and $waitScan.pids.Count -eq 0 -and $waitScan.inaccessiblePids.Count -eq 0) { break }
            Start-Sleep -Milliseconds 150
          }
          Wait-FileUnlocked $targetAppExe 3000
        }
        Swap-ReleaseAtomically -SrcPackageRoot $backupDir -DstReleaseRoot $resolvedReleaseRoot -Ver $version
        if ($previousAppSha256 -and ((Get-Sha256Lower $targetAppExe) -ne $previousAppSha256)) {
          throw 'Restored backup SHA-256 mismatch.'
        }
        if (-not $SkipLaunch -and $wasRunning) {
          Start-TargetApp -ExePath $targetAppExe -WorkDir $targetAppDir -DataDirOverride $effectiveDataDirOverride
        }
        $rollbackInfo.status = 'restored'
        $rollbackInfo.reason = "Restored recorded backup from $backupDir"
      } elseif (-not $diskMatchesNew) {
        $rollbackInfo.reason = 'On-disk executable no longer matches newly deployed SHA-256.'
      }
    } catch {
      $rollbackInfo.status = 'failed'
      $rollbackInfo.reason = $_.Exception.Message
    }
    $report.rollback = $rollbackInfo
  }
} finally {
  if ($ownedStageDir -and (Test-Path -LiteralPath $ownedStageDir)) {
    Remove-Item -LiteralPath $ownedStageDir -Recurse -Force -ErrorAction SilentlyContinue
  }
}

# 10) Optional opt-in backup rotation OUTSIDE rollback try/catch (never rolls back a verified healthy deployment)
if ($report.ok -and -not $DryRun -and $KeepBackups -ge 1 -and (Test-Path -LiteralPath $backupsRoot -PathType Container)) {
  try {
    Assert-NoReparseTarget $backupsRoot 'BackupsRoot'
    $allBackups = @(Get-ChildItem -LiteralPath $backupsRoot -Directory -Filter "v$version-pre-*" -Force |
      Sort-Object LastWriteTimeUtc -Descending)
    $kept = [Collections.Generic.List[string]]::new()
    if ($backupDir) { $kept.Add($backupDir) }
    foreach ($dir in $allBackups) {
      if ($backupDir -and [string]::Equals($dir.FullName, $backupDir, [StringComparison]::OrdinalIgnoreCase)) { continue }
      if ($kept.Count -lt $KeepBackups) {
        $kept.Add($dir.FullName)
      } else {
        Assert-NoReparseTree $dir.FullName 'PruneBackup'
        Remove-Item -LiteralPath $dir.FullName -Recurse -Force
        $report.prunedBackups += $dir.FullName
      }
    }
  } catch {
    $report.pruneError = $_.Exception.Message
    $report.warnings += "Post-deploy backup pruning failed (deployment remains active): $($_.Exception.Message)"
  }
}

$startedAt.Stop()
$report.elapsedSeconds = [math]::Round($startedAt.Elapsed.TotalSeconds, 2)

if ($Json) {
  Write-Output ($report | ConvertTo-Json -Depth 10)
} else {
  if ($report.ok) {
    $modeLabel = if ($DryRun) { 'DRY-RUN' } else { 'DEPLOYED' }
    Write-Output "ZGSTokenBar v$version $modeLabel ($($report.elapsedSeconds)s)"
    Write-Output "  Commit:  $($report.commit)"
    Write-Output "  BuildId: $($report.deployed.appSha256)"
    if ($report.backupDir) { Write-Output "  Backup:  $($report.backupDir)" }
    if ($report.paths.dataDirectory.isReparsePoint) {
      Write-Output "  DataDir: $($report.paths.dataDirectory.path) -> $($report.paths.dataDirectory.linkTarget) (read-only)"
    }
    if ($report.live) {
      Write-Output "  LivePID: $($report.live.pid) | Taskbar=$($report.live.embeddedInTaskbar) | Job=$($report.jobCheck.status) (parent=$($report.jobCheck.parentName)/$($report.jobCheck.parentPid)) | Tokens=$($report.live.displayedTokenTotal)"
    }
    foreach ($warn in @($report.warnings)) {
      Write-Warning $warn
    }
  } else {
    Write-Error "ZGSTokenBar local deploy failed: $($report.error)"
    if ($report.rollback) {
      Write-Warning "Conditional rollback: $($report.rollback.status) ($($report.rollback.reason))"
    }
  }
}

exit $exitCode

#Requires -Version 7.0

param(
  [string] $ReleaseDirectory,
  [string] $TargetDirectory
)

$ErrorActionPreference = 'Stop'

$root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$release = if ([string]::IsNullOrWhiteSpace($ReleaseDirectory)) {
  [System.IO.Path]::GetFullPath((Join-Path $root 'release'))
} else {
  [System.IO.Path]::GetFullPath($ReleaseDirectory)
}
$cargoTomlPath = Join-Path $root 'Cargo.toml'
$licensePath = Join-Path $root 'LICENSE'
$thirdPartyNoticesPath = Join-Path $root 'assets\THIRD_PARTY_NOTICES.md'

$cargoToml = Get-Content -LiteralPath $cargoTomlPath -Raw
$versionMatch = [regex]::Match($cargoToml, '(?ms)^\[workspace\.package\].*?^\s*version\s*=\s*"([^"]+)"')
if (-not $versionMatch.Success) { throw 'Cargo.toml does not define [workspace.package] version.' }
$version = $versionMatch.Groups[1].Value.Trim()
if ([string]::IsNullOrWhiteSpace($version)) { throw 'Cargo.toml version is empty.' }

$output = [System.IO.Path]::GetFullPath((Join-Path $release "ZGSTokenBar-v$version"))
$zip = [System.IO.Path]::GetFullPath((Join-Path $release "ZGSTokenBar-Portable-v$version.zip"))
$checksums = [System.IO.Path]::GetFullPath((Join-Path $release "ZGSTokenBar-v$version-SHA256.txt"))
$stagingRoot = [System.IO.Path]::GetFullPath((Join-Path $release ".staging-zgstokenbar-v$version-$([Guid]::NewGuid().ToString('N'))"))
$outputStage = Join-Path $stagingRoot "ZGSTokenBar-v$version"
$zipStage = Join-Path $stagingRoot "ZGSTokenBar-Portable-v$version.zip"
$checksumsStage = Join-Path $stagingRoot "ZGSTokenBar-v$version-SHA256.txt"

$ownsTargetDir = [string]::IsNullOrWhiteSpace($TargetDirectory)
$artifactsPath = if ($ownsTargetDir) {
  [System.IO.Path]::GetFullPath((Join-Path ([System.IO.Path]::GetTempPath()) "zgstokenbar-dist-$([Guid]::NewGuid().ToString('N'))"))
} else {
  [System.IO.Path]::GetFullPath($TargetDirectory)
}
$releasePrefix = $release.TrimEnd([System.IO.Path]::DirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
$requireSignature = [string]::Equals($env:ZTB_REQUIRE_SIGNATURE, '1', [System.StringComparison]::Ordinal)

function Get-Sha256([string] $Path) {
  $stream = [System.IO.File]::OpenRead($Path)
  $sha256 = [System.Security.Cryptography.SHA256]::Create()
  try {
    return ([System.BitConverter]::ToString($sha256.ComputeHash($stream))).Replace('-', '')
  } finally {
    $sha256.Dispose()
    $stream.Dispose()
  }
}

function Find-SignTool {
  $fromPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
  if ($fromPath) { return $fromPath.Source }

  $kits = [Environment]::GetFolderPath('ProgramFilesX86')
  if (-not [string]::IsNullOrWhiteSpace($kits)) {
    $bin = Join-Path $kits 'Windows Kits\10\bin'
    if (Test-Path -LiteralPath $bin) {
      $candidate = Get-ChildItem -LiteralPath $bin -Recurse -Filter signtool.exe -File -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '[\\/]x64[\\/]signtool\.exe$' } |
        Sort-Object FullName -Descending |
        Select-Object -First 1
      if ($candidate) { return $candidate.FullName }
    }
  }

  return $null
}

function Resolve-CertificatePath {
  $link = @($env:WIN_CSC_LINK, $env:CSC_LINK) |
    Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
    Select-Object -First 1
  if ([string]::IsNullOrWhiteSpace($link)) { return $null }
  $link = $link.Trim()
  if ($link -match '^file://') { $link = ([Uri]$link).LocalPath }
  if ($link -match '^https?://') {
    throw 'Signing requires a local certificate file; resolve remote CSC_LINK before packaging.'
  }
  $resolved = [System.IO.Path]::GetFullPath($link)
  if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
    throw "Native signing certificate file was not found: $resolved"
  }
  return $resolved
}

function Sign-And-Verify([string] $Path) {
  $certificate = Resolve-CertificatePath
  $password = @($env:WIN_CSC_KEY_PASSWORD, $env:CSC_KEY_PASSWORD) |
    Where-Object { -not [string]::IsNullOrWhiteSpace($_) } |
    Select-Object -First 1
  if (-not $certificate -or [string]::IsNullOrWhiteSpace($password)) {
    if ($requireSignature) {
      throw 'Public packaging requires CSC_LINK/WIN_CSC_LINK and CSC_KEY_PASSWORD/WIN_CSC_KEY_PASSWORD.'
    }
    return 'NotSigned (self-use build)'
  }

  $signTool = Find-SignTool
  if (-not $signTool) { throw 'signtool.exe is required for native code signing.' }
  & $signTool sign /fd SHA256 /td SHA256 /tr 'https://timestamp.digicert.com' /f $certificate /p $password $Path
  if ($LASTEXITCODE -ne 0) { throw "signtool sign failed with exit code $LASTEXITCODE." }
  & $signTool verify /pa /all /tw $Path
  if ($LASTEXITCODE -ne 0) { throw "signtool timestamp verification failed with exit code $LASTEXITCODE." }
  $signature = Get-AuthenticodeSignature -LiteralPath $Path
  if ($signature.Status -ne [System.Management.Automation.SignatureStatus]::Valid) {
    throw "Authenticode verification failed: $($signature.Status)"
  }
  return "Valid · $($signature.SignerCertificate.Subject)"
}

function Assert-Sha256([string] $Path, [string] $Expected) {
  $actual = Get-Sha256 $Path
  if (-not [string]::Equals($actual, $Expected, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "SHA-256 verification failed for $Path"
  }
}

function Assert-NoReparseAncestors([string] $Path, [string] $Label) {
  $cursor = [System.IO.Path]::GetFullPath($Path)
  while ($cursor) {
    try { $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop }
    catch [System.Management.Automation.ItemNotFoundException] { $item = $null }
    if ($item -and ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
      throw "$Label must not be or reside under a reparse point: $cursor"
    }
    $parent = [System.IO.Directory]::GetParent($cursor)
    $cursor = if ($parent) { $parent.FullName } else { $null }
  }
}

function Test-ExactPortableLayout([string] $DirPath) {
  if (-not (Test-Path -LiteralPath $DirPath -PathType Container)) { return $false }
  $expected = @('LICENSE', 'THIRD_PARTY_NOTICES.md', 'ZGSTokenBar.Cli.exe', 'ZGSTokenBar.exe')
  $entries = @(Get-ChildItem -LiteralPath $DirPath -Force | Sort-Object Name)
  if ($entries.Count -ne $expected.Count) { return $false }
  for ($i = 0; $i -lt $expected.Count; $i++) {
    $e = $entries[$i]
    if ($e.PSIsContainer -or ($e.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
      return $false
    }
    if (-not [string]::Equals($e.Name, $expected[$i], [System.StringComparison]::Ordinal)) {
      return $false
    }
  }
  return $true
}

function Test-CommittedReleaseValid {
  if (-not (Test-ExactPortableLayout $output)) { return $false }
  if (-not (Test-Path -LiteralPath $zip -PathType Leaf)) { return $false }
  if (-not (Test-Path -LiteralPath $checksums -PathType Leaf)) { return $false }
  try {
    $map = @{}
    foreach ($line in Get-Content -LiteralPath $checksums) {
      $trimmed = $line.Trim()
      if ([string]::IsNullOrWhiteSpace($trimmed)) { continue }
      $m = [regex]::Match($trimmed, '^([0-9a-fA-F]{64})\s+\*(.+)$')
      if (-not $m.Success) { return $false }
      $name = $m.Groups[2].Value.Trim()
      if ($map.ContainsKey($name)) { return $false }
      $map[$name] = $m.Groups[1].Value.ToLowerInvariant()
    }
    $zipName = [System.IO.Path]::GetFileName($zip)
    if ($map.Count -ne 3) { return $false }
    if (-not $map.ContainsKey('ZGSTokenBar.exe') -or
        -not $map.ContainsKey('ZGSTokenBar.Cli.exe') -or
        -not $map.ContainsKey($zipName)) { return $false }
    if ((Get-Sha256 (Join-Path $output 'ZGSTokenBar.exe')).ToLowerInvariant() -ne $map['ZGSTokenBar.exe']) { return $false }
    if ((Get-Sha256 (Join-Path $output 'ZGSTokenBar.Cli.exe')).ToLowerInvariant() -ne $map['ZGSTokenBar.Cli.exe']) { return $false }
    if ((Get-Sha256 $zip).ToLowerInvariant() -ne $map[$zipName]) { return $false }
    return $true
  } catch {
    return $false
  }
}

function Recover-StaleBackups {
  if (-not (Test-Path -LiteralPath $release -PathType Container)) { return }
  $pattern = ".backup-zgstokenbar-v$version-*"
  $staleDirs = @(Get-ChildItem -LiteralPath $release -Directory -Filter $pattern -Force -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTimeUtc -Descending)
  foreach ($backupRoot in $staleDirs) {
    $commitMarker = Join-Path $backupRoot.FullName '.committed'
    if ((Test-Path -LiteralPath $commitMarker -PathType Leaf) -or (Test-CommittedReleaseValid)) {
      # Release was already committed before interruption; never roll back an already-committed release.
      Remove-Item -LiteralPath $backupRoot.FullName -Recurse -Force
      continue
    }
    foreach ($item in @(
      @{ Name = 'output'; Final = $output },
      @{ Name = 'zip'; Final = $zip },
      @{ Name = 'checksums'; Final = $checksums }
    )) {
      $backup = Join-Path $backupRoot.FullName $item.Name
      if (-not (Test-Path -LiteralPath $backup)) { continue }
      if (Test-Path -LiteralPath $item.Final) {
        Remove-Item -LiteralPath $item.Final -Recurse -Force
      }
      Move-Item -LiteralPath $backup -Destination $item.Final
    }
    if (Test-Path -LiteralPath $backupRoot.FullName) {
      Remove-Item -LiteralPath $backupRoot.FullName -Recurse -Force
    }
  }
}

foreach ($checkPath in @($output, $zip, $checksums, $stagingRoot)) {
  if (-not $checkPath.StartsWith($releasePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Path escaped the release directory: $checkPath"
  }
}

Assert-NoReparseAncestors $release 'ReleaseDirectory'
Assert-NoReparseAncestors $output 'OutputDirectory'
Assert-NoReparseAncestors $zip 'PortableZip'
Assert-NoReparseAncestors $checksums 'ChecksumsFile'

New-Item -ItemType Directory -Path $release -Force | Out-Null
Recover-StaleBackups
New-Item -ItemType Directory -Path $outputStage -Force | Out-Null
New-Item -ItemType Directory -Path $artifactsPath -Force | Out-Null

try {
  Push-Location -LiteralPath $root
  $prevRustcWrapper = $env:RUSTC_WRAPPER
  $prevCargoIncremental = $env:CARGO_INCREMENTAL
  $setAutoSccache = $false
  try {
    if ($env:ZTB_NO_SCCACHE -ne '1' -and [string]::IsNullOrWhiteSpace($env:RUSTC_WRAPPER)) {
      $sccacheCmd = Get-Command sccache -ErrorAction SilentlyContinue
      if ($sccacheCmd) {
        $env:RUSTC_WRAPPER = $sccacheCmd.Source
        $env:CARGO_INCREMENTAL = '0'
        $setAutoSccache = $true
      }
    }
    & cargo build --release --workspace --locked --target-dir $artifactsPath
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  } finally {
    if ($setAutoSccache) {
      $env:RUSTC_WRAPPER = $prevRustcWrapper
      $env:CARGO_INCREMENTAL = $prevCargoIncremental
    }
    Pop-Location
  }

  $builtApp = Join-Path $artifactsPath 'release\ZGSTokenBar.exe'
  $builtCli = Join-Path $artifactsPath 'release\zgs-cli.exe'
  if (-not (Test-Path -LiteralPath $builtApp -PathType Leaf)) {
    throw "Expected compiled executable was not found: $builtApp"
  }
  if (-not (Test-Path -LiteralPath $builtCli -PathType Leaf)) {
    throw "Expected compiled CLI executable was not found: $builtCli"
  }

  $appExecutable = Join-Path $outputStage 'ZGSTokenBar.exe'
  $cliExecutable = Join-Path $outputStage 'ZGSTokenBar.Cli.exe'
  Copy-Item -LiteralPath $builtApp -Destination $appExecutable
  Copy-Item -LiteralPath $builtCli -Destination $cliExecutable
  $executable = Get-Item -LiteralPath $appExecutable

  foreach ($notice in @(
    @{ Source = $licensePath; Destination = (Join-Path $outputStage 'LICENSE') },
    @{ Source = $thirdPartyNoticesPath; Destination = (Join-Path $outputStage 'THIRD_PARTY_NOTICES.md') }
  )) {
    if (-not (Test-Path -LiteralPath $notice.Source -PathType Leaf)) {
      throw "Required release notice is missing: $($notice.Source)"
    }
    Copy-Item -LiteralPath $notice.Source -Destination $notice.Destination
  }

  $signature = Sign-And-Verify $executable.FullName
  $cliSignature = Sign-And-Verify $cliExecutable
  $expectedPackageFiles = @('LICENSE', 'THIRD_PARTY_NOTICES.md', 'ZGSTokenBar.Cli.exe', 'ZGSTokenBar.exe')
  if (-not (Test-ExactPortableLayout $outputStage)) {
    $packageEntries = @(Get-ChildItem -LiteralPath $outputStage -Force | Sort-Object Name | Select-Object -ExpandProperty Name)
    throw "Unexpected native package contents: $($packageEntries -join ', ')"
  }

  Add-Type -AssemblyName System.IO.Compression.FileSystem
  [System.IO.Compression.ZipFile]::CreateFromDirectory(
    $outputStage,
    $zipStage,
    [System.IO.Compression.CompressionLevel]::Optimal,
    $false
  )

  $archive = [System.IO.Compression.ZipFile]::OpenRead($zipStage)
  try {
    $entries = @($archive.Entries)
    if (($entries.Count -ne $expectedPackageFiles.Count) -or (Compare-Object $expectedPackageFiles ($entries.FullName | Sort-Object))) {
      throw "Unexpected ZIP entries: $($entries.FullName -join ', ')"
    }
    $executableEntry = @($entries | Where-Object FullName -eq 'ZGSTokenBar.exe')[0]
    if ($executableEntry.Length -ne $executable.Length) {
      throw "ZIP entry length does not match the published executable."
    }
    $cliEntry = @($entries | Where-Object FullName -eq 'ZGSTokenBar.Cli.exe')[0]
    if ($cliEntry.Length -ne (Get-Item -LiteralPath $cliExecutable).Length) {
      throw "ZIP entry length does not match the published CLI."
    }
  } finally {
    $archive.Dispose()
  }

  $executableHash = Get-Sha256 $executable.FullName
  $cliHash = Get-Sha256 $cliExecutable
  $zipHash = Get-Sha256 $zipStage
  [System.IO.File]::WriteAllLines(
    $checksumsStage,
    @(
      "$executableHash *ZGSTokenBar.exe",
      "$cliHash *ZGSTokenBar.Cli.exe",
      "$zipHash *$([System.IO.Path]::GetFileName($zip))"
    ),
    [System.Text.UTF8Encoding]::new($false))
  Assert-Sha256 $executable.FullName $executableHash
  Assert-Sha256 $cliExecutable $cliHash
  Assert-Sha256 $zipStage $zipHash

  $backupRoot = Join-Path $release ".backup-zgstokenbar-v$version-$([Guid]::NewGuid().ToString('N'))"
  $commitItems = @(
    @{ Stage = $outputStage; Final = $output; Name = 'output' },
    @{ Stage = $zipStage; Final = $zip; Name = 'zip' },
    @{ Stage = $checksumsStage; Final = $checksums; Name = 'checksums' }
  )
  $backedUp = @()
  $moved = @()
  $committed = $false
  try {
    New-Item -ItemType Directory -Path $backupRoot | Out-Null
    foreach ($item in $commitItems) {
      if (Test-Path -LiteralPath $item.Final) {
        $backup = Join-Path $backupRoot $item.Name
        Move-Item -LiteralPath $item.Final -Destination $backup
        $backedUp += @{ Item = $item; Path = $backup }
      }
    }
    foreach ($item in $commitItems) {
      Move-Item -LiteralPath $item.Stage -Destination $item.Final
      $moved += $item
    }
    [System.IO.File]::WriteAllText(
      (Join-Path $backupRoot '.committed'),
      "committed`n",
      [System.Text.UTF8Encoding]::new($false)
    )
    $committed = $true
  }
  catch {
    foreach ($item in @($moved | Sort-Object { $_.Name } -Descending)) {
      if (Test-Path -LiteralPath $item.Final) {
        Move-Item -LiteralPath $item.Final -Destination $item.Stage
      }
    }
    foreach ($entry in @($backedUp | Sort-Object { $_.Item.Name } -Descending)) {
      if (Test-Path -LiteralPath $entry.Path) {
        Move-Item -LiteralPath $entry.Path -Destination $entry.Item.Final
      }
    }
    throw
  }
  finally {
    if ($committed -and (Test-Path -LiteralPath $backupRoot)) {
      Remove-Item -LiteralPath $backupRoot -Recurse -Force
    }
  }
  $executable = Get-Item -LiteralPath (Join-Path $output 'ZGSTokenBar.exe')
  $cliExecutable = Join-Path $output 'ZGSTokenBar.Cli.exe'
} finally {
  $cleanupDirs = @($stagingRoot)
  if ($ownsTargetDir) { $cleanupDirs += $artifactsPath }
  foreach ($tempDir in $cleanupDirs) {
    if (Test-Path -LiteralPath $tempDir) {
      Remove-Item -LiteralPath $tempDir -Recurse -Force
    }
  }
}

[pscustomobject]@{
  Version = $version
  Executable = $executable.FullName
  ExecutableMB = [math]::Round($executable.Length / 1MB, 2)
  ExecutableSHA256 = $executableHash
  Signature = $signature
  CliSignature = $cliSignature
  Zip = $zip
  ZipMB = [math]::Round((Get-Item -LiteralPath $zip).Length / 1MB, 2)
  ZipSHA256 = $zipHash
  Checksums = $checksums
} | Format-List

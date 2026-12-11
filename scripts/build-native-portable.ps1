#Requires -Version 7.0

param(
  [string] $BundledPluginPackagePath,
  [string] $ReleaseDirectory,
  [switch] $ReuseCachedPlugin
)

$ErrorActionPreference = 'Stop'

$root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$release = if ([string]::IsNullOrWhiteSpace($ReleaseDirectory)) {
  [System.IO.Path]::GetFullPath((Join-Path $root 'release'))
} else {
  [System.IO.Path]::GetFullPath($ReleaseDirectory)
}
$projectPath = Join-Path $root 'src\ZGSTokenBar.App\ZGSTokenBar.App.csproj'
$cliProjectPath = Join-Path $root 'tools\ZGSTokenBar.Cli\ZGSTokenBar.Cli.csproj'
$buildPropsPath = Join-Path $root 'Directory.Build.props'
$licensePath = Join-Path $root 'LICENSE'
$thirdPartyNoticesPath = Join-Path $root 'src\ZGSTokenBar.App\Assets\THIRD_PARTY_NOTICES.md'
$pluginIdentityPath = Join-Path $root 'src\ProcessPlugins\ZGSTokenBar.Plugin.AiGatewayObserver\Program.cs'
[xml] $buildProps = Get-Content -LiteralPath $buildPropsPath
$version = @($buildProps.Project.PropertyGroup | ForEach-Object { $_.ZGSTokenBarVersion } | Where-Object { $_ })[0].Trim()
if ([string]::IsNullOrWhiteSpace($version)) { throw 'Directory.Build.props does not define ZGSTokenBarVersion.' }
$pluginIdentitySource = Get-Content -Raw -LiteralPath $pluginIdentityPath
$pluginVersion = [regex]::Match($pluginIdentitySource, 'public\s+const\s+string\s+Version\s*=\s*"([^"]+)"').Groups[1].Value
$parsedPluginVersion = $null
if ([string]::IsNullOrWhiteSpace($pluginVersion) -or -not [Version]::TryParse($pluginVersion, [ref]$parsedPluginVersion)) {
  throw 'Process plugin source does not define a valid PluginIdentity.Version.'
}
$output = [System.IO.Path]::GetFullPath((Join-Path $release "ZGSTokenBar-v$version"))
$zip = [System.IO.Path]::GetFullPath((Join-Path $release "ZGSTokenBar-Portable-v$version.zip"))
$checksums = [System.IO.Path]::GetFullPath((Join-Path $release "ZGSTokenBar-v$version-SHA256.txt"))
$cliOutput = [System.IO.Path]::GetFullPath((Join-Path $release ".zgstokenbar-cli-v$version"))
$stagingRoot = [System.IO.Path]::GetFullPath((Join-Path $release ".staging-zgstokenbar-v$version-$([Guid]::NewGuid().ToString('N'))"))
$outputStage = Join-Path $stagingRoot "ZGSTokenBar-v$version"
$zipStage = Join-Path $stagingRoot "ZGSTokenBar-Portable-v$version.zip"
$checksumsStage = Join-Path $stagingRoot "ZGSTokenBar-v$version-SHA256.txt"
$cliOutputStage = Join-Path $stagingRoot ".zgstokenbar-cli-v$version"
$artifactsPath = [System.IO.Path]::GetFullPath((Join-Path ([System.IO.Path]::GetTempPath()) "zgstokenbar-dist-$([Guid]::NewGuid().ToString('N'))"))
$cliArtifactsPath = [System.IO.Path]::GetFullPath((Join-Path ([System.IO.Path]::GetTempPath()) "zgstokenbar-dist-cli-$([Guid]::NewGuid().ToString('N'))"))
$bundledPluginPackage = Join-Path $artifactsPath "ZGSTokenBar.Plugin.AiGatewayObserver-v$pluginVersion.zgsplugin"
$reuseCachedPluginEnabled = $ReuseCachedPlugin.IsPresent -or [string]::Equals($env:ZTB_REUSE_PLUGIN_CACHE, '1', [System.StringComparison]::Ordinal)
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
  & $signTool sign /fd SHA256 /td SHA256 /tr 'http://timestamp.digicert.com' /f $certificate /p $password $Path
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

function Recover-StaleBackups {
  if (-not (Test-Path -LiteralPath $release -PathType Container)) { return }
  $pattern = ".backup-zgstokenbar-v$version-*"
  foreach ($backupRoot in @(Get-ChildItem -LiteralPath $release -Directory -Filter $pattern -ErrorAction SilentlyContinue)) {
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

if (-not $output.StartsWith($releasePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "Output path escaped the release directory: $output"
}
if (-not $zip.StartsWith($releasePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "ZIP path escaped the release directory: $zip"
}
if (-not $checksums.StartsWith($releasePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "Checksum path escaped the release directory: $checksums"
}
if (-not $cliOutput.StartsWith($releasePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "CLI output path escaped the release directory: $cliOutput"
}
if (-not $stagingRoot.StartsWith($releasePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
  throw "Staging path escaped the release directory: $stagingRoot"
}

function Get-PluginSourceFingerprint([string] $RepoRoot) {
  $roots = @(
    (Join-Path $RepoRoot 'src\ProcessPlugins\ZGSTokenBar.Plugin.AiGatewayObserver'),
    (Join-Path $RepoRoot 'src\ZGSTokenBar.PluginSdk')
  )
  $files = [System.Collections.Generic.List[string]]::new()
  foreach ($dir in $roots) {
    foreach ($file in @(Get-ChildItem -LiteralPath $dir -Recurse -File | Where-Object { $_.FullName -notmatch '[\\/](bin|obj)[\\/]' })) {
      $files.Add($file.FullName)
    }
  }
  foreach ($extra in @(
    (Join-Path $RepoRoot 'Directory.Build.props'),
    (Join-Path $RepoRoot 'global.json'),
    (Join-Path $RepoRoot 'scripts\build-ai-gateway-observer-plugin.ps1'),
    (Join-Path $RepoRoot 'src\Shared\ProcessFrameProtocol.cs'),
    (Join-Path $RepoRoot 'src\ZGSTokenBar.App\Assets\deepseek-whale-icon.png')
  )) {
    if (Test-Path -LiteralPath $extra -PathType Leaf) { $files.Add($extra) }
  }
  $sorted = $files | Sort-Object -Unique
  $sha = [System.Security.Cryptography.SHA256]::Create()
  try {
    foreach ($filePath in $sorted) {
      $rel = [System.IO.Path]::GetRelativePath($RepoRoot, $filePath).Replace('\', '/')
      $header = [System.Text.Encoding]::UTF8.GetBytes("$rel`n")
      $null = $sha.TransformBlock($header, 0, $header.Length, $null, 0)
      $bytes = [System.IO.File]::ReadAllBytes($filePath)
      $null = $sha.TransformBlock($bytes, 0, $bytes.Length, $null, 0)
    }
    $null = $sha.TransformFinalBlock([byte[]]::new(0), 0, 0)
    return ([System.BitConverter]::ToString($sha.Hash)).Replace('-', '').ToLowerInvariant().Substring(0, 16)
  } finally {
    $sha.Dispose()
  }
}

New-Item -ItemType Directory -Path $release -Force | Out-Null
Recover-StaleBackups
New-Item -ItemType Directory -Path $stagingRoot | Out-Null
New-Item -ItemType Directory -Path $artifactsPath | Out-Null
New-Item -ItemType Directory -Path $cliArtifactsPath | Out-Null
try {
if ([string]::IsNullOrWhiteSpace($BundledPluginPackagePath)) {
  $cachedPackagePath = $null
  $cachedShaPath = $null
  if ($reuseCachedPluginEnabled -and -not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
    $fingerprint = Get-PluginSourceFingerprint $root
    $cacheDir = Join-Path $env:LOCALAPPDATA 'ZGSTokenBar-build-cache'
    $cachedPackagePath = Join-Path $cacheDir "ZGSTokenBar.Plugin.AiGatewayObserver-v$pluginVersion-$fingerprint.zgsplugin"
    $cachedShaPath = "$cachedPackagePath.sha256"
  }
  if ($cachedPackagePath -and (Test-Path -LiteralPath $cachedPackagePath -PathType Leaf) -and (Test-Path -LiteralPath $cachedShaPath -PathType Leaf)) {
    try {
      $expectedCachedSha = (Get-Content -Raw -LiteralPath $cachedShaPath).Trim()
      if ([string]::Equals((Get-Sha256 $cachedPackagePath), $expectedCachedSha, [System.StringComparison]::OrdinalIgnoreCase)) {
        Copy-Item -LiteralPath $cachedPackagePath -Destination $bundledPluginPackage -Force
        if (-not [string]::Equals((Get-Sha256 $bundledPluginPackage), $expectedCachedSha, [System.StringComparison]::OrdinalIgnoreCase)) {
          Remove-Item -LiteralPath $bundledPluginPackage -Force -ErrorAction SilentlyContinue
          $cachedPackagePath = $null
        }
      } else {
        $cachedPackagePath = $null
      }
    } catch {
      Remove-Item -LiteralPath $bundledPluginPackage -Force -ErrorAction SilentlyContinue
      $cachedPackagePath = $null
    }
  }
  if (-not (Test-Path -LiteralPath $bundledPluginPackage -PathType Leaf)) {
    & (Join-Path $root 'scripts\build-ai-gateway-observer-plugin.ps1') -OutputPath $bundledPluginPackage
    if ($LASTEXITCODE -ne 0) {
      exit $LASTEXITCODE
    }
    if ($cachedPackagePath) {
      $tempCacheCopy = "$cachedPackagePath.$([Guid]::NewGuid().ToString('N')).tmp"
      $tempShaCopy = "$cachedShaPath.$([Guid]::NewGuid().ToString('N')).tmp"
      try {
        New-Item -ItemType Directory -Path (Split-Path $cachedPackagePath) -Force | Out-Null
        $builtSha = Get-Sha256 $bundledPluginPackage
        Copy-Item -LiteralPath $bundledPluginPackage -Destination $tempCacheCopy -Force
        [System.IO.File]::WriteAllText($tempShaCopy, $builtSha, [System.Text.UTF8Encoding]::new($false))
        Move-Item -LiteralPath $tempCacheCopy -Destination $cachedPackagePath -Force
        Move-Item -LiteralPath $tempShaCopy -Destination $cachedShaPath -Force
      } catch {
        # Cache population is best-effort; ignore contention with concurrent local builds.
      } finally {
        Remove-Item -LiteralPath $tempCacheCopy, $tempShaCopy -Force -ErrorAction SilentlyContinue
      }
    }
  }
} else {
  $resolvedBundledPluginPackage = [System.IO.Path]::GetFullPath($BundledPluginPackagePath)
  if (-not (Test-Path -LiteralPath $resolvedBundledPluginPackage -PathType Leaf)) {
    throw "Bundled plugin package was not found: $resolvedBundledPluginPackage"
  }
  Copy-Item -LiteralPath $resolvedBundledPluginPackage -Destination $bundledPluginPackage
}

try {
  $publishResults = @('app', 'cli') | ForEach-Object -ThrottleLimit 2 -Parallel {
    if ($_ -eq 'app') {
      $projectPath = $using:projectPath
      $output = & dotnet publish $projectPath `
        -c Release `
        -r win-x64 `
        --disable-build-servers `
        --artifacts-path $using:artifactsPath `
        "-p:BundledPluginPackage=$using:bundledPluginPackage" `
        -o $using:outputStage 2>&1
      [pscustomobject]@{ Target = 'app'; ExitCode = $LASTEXITCODE; Output = ($output -join [Environment]::NewLine) }
    } else {
      $cliProjectPath = $using:cliProjectPath
      $output = & dotnet publish $cliProjectPath `
        -c Release `
        -r win-x64 `
        --disable-build-servers `
        --artifacts-path $using:cliArtifactsPath `
        -o $using:cliOutputStage 2>&1
      [pscustomobject]@{ Target = 'cli'; ExitCode = $LASTEXITCODE; Output = ($output -join [Environment]::NewLine) }
    }
  }
  foreach ($result in @($publishResults | Sort-Object Target)) {
    if (-not [string]::IsNullOrWhiteSpace($result.Output)) {
      Write-Output $result.Output
    }
  }
  foreach ($result in $publishResults) {
    if ($null -eq $result.ExitCode -or $result.ExitCode -ne 0) {
      exit ($result.ExitCode ?? 1)
    }
  }

  $publishedFiles = @(Get-ChildItem -LiteralPath $outputStage -File)
  if ($publishedFiles.Count -ne 1 -or $publishedFiles[0].Name -ne 'ZGSTokenBar.exe') {
    throw "Expected a single portable executable, found: $($publishedFiles.Name -join ', ')"
  }
  $executable = $publishedFiles[0]

  $cliFiles = @(Get-ChildItem -LiteralPath $cliOutputStage -File)
  if ($cliFiles.Count -ne 1 -or $cliFiles[0].Name -ne 'ZGSTokenBar.Cli.exe') {
    throw "Expected one native CLI executable, found: $($cliFiles.Name -join ', ')"
  }
  $cliExecutable = Join-Path $outputStage 'ZGSTokenBar.Cli.exe'
  Copy-Item -LiteralPath $cliFiles[0].FullName -Destination $cliExecutable
} finally {
  if (Test-Path -LiteralPath $cliOutputStage) {
    Remove-Item -LiteralPath $cliOutputStage -Recurse -Force
  }
}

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
$packageFiles = @(Get-ChildItem -LiteralPath $outputStage -File | Sort-Object Name)
$expectedPackageFiles = @('LICENSE', 'THIRD_PARTY_NOTICES.md', 'ZGSTokenBar.Cli.exe', 'ZGSTokenBar.exe')
if (($packageFiles.Count -ne $expectedPackageFiles.Count) -or (Compare-Object $expectedPackageFiles $packageFiles.Name)) {
  throw "Unexpected native package contents: $($packageFiles.Name -join ', ')"
}

Compress-Archive -LiteralPath $packageFiles.FullName -DestinationPath $zipStage -CompressionLevel Optimal

Add-Type -AssemblyName System.IO.Compression.FileSystem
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

# Commit only after every build, signature, archive and checksum check passed.
# Existing release artifacts stay available if any earlier step fails.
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
  $committed = $true
}
catch {
  foreach ($item in @($moved | Sort-Object Name -Descending)) {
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
  if ($committed) {
    if (Test-Path -LiteralPath $backupRoot) {
      Remove-Item -LiteralPath $backupRoot -Recurse -Force
    }
  }
}
$executable = Get-Item -LiteralPath (Join-Path $output 'ZGSTokenBar.exe')
$cliExecutable = Join-Path $output 'ZGSTokenBar.Cli.exe'
} finally {
  if (Test-Path -LiteralPath $artifactsPath) {
    Remove-Item -LiteralPath $artifactsPath -Recurse -Force
  }
  if (Test-Path -LiteralPath $cliArtifactsPath) {
    Remove-Item -LiteralPath $cliArtifactsPath -Recurse -Force
  }
  if (Test-Path -LiteralPath $stagingRoot) {
    Remove-Item -LiteralPath $stagingRoot -Recurse -Force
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

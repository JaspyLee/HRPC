<#
.SYNOPSIS
  One-command Windows bootstrap installer for HRPC (Heterogeneous Remote Peer Control).
.DESCRIPTION
  Downloads signed release binaries for x86_64-pc-windows-msvc, verifies SHA-256 checksums,
  installs them into %LOCALAPPDATA%\HRPC\bin, creates a starter hrpc.toml ONLY if none exists,
  registers logon scheduled tasks for hrpc-edge & hrpc-tray, launches hrpc-edge, and opens /welcome.
#>
param(
  [string]$Repo = "JaspyLee/HRPC",
  [string]$Tag = "latest",
  [string]$InstallDir = "$env:LOCALAPPDATA\HRPC\bin",
  [switch]$NoStart,
  [switch]$NoOpenBrowser
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

function Get-ManifestUrl {
  if ($Tag -eq "latest") {
    return "https://github.com/$Repo/releases/latest/download/hrpc-release-manifest.json"
  }
  return "https://github.com/$Repo/releases/download/$Tag/hrpc-release-manifest.json"
}

Write-Host "==> Fetching HRPC release manifest ($Tag)..." -ForegroundColor Cyan
$manifestUrl = Get-ManifestUrl
$manifest = Invoke-RestMethod -Uri $manifestUrl -TimeoutSec 30
$target = "x86_64-pc-windows-msvc"
Write-Host "    Release tag: $($manifest.tag) ($($manifest.git_sha))"

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("hrpc-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

try {
  $want = @("hrpc-edge", "hrpcd", "hrpcctl", "hrpc-tray", "hrpc-ui-glass")
  $entries = @()
  if ($manifest.artifacts) {
    foreach ($a in $manifest.artifacts) {
      if ($a.target -eq $target -or $a.name -like "*$target*") {
        $entries += $a
      }
    }
  }
  if ($manifest.companions) {
    foreach ($c in $manifest.companions) {
      if ($c.target -eq $target -or $c.name -like "*$target*") {
        $entries += $c
      }
    }
  }

  foreach ($bin in $want) {
    $match = $entries | Where-Object {
      ($_.name -and $_.name -like "$bin*$target*") -or
      ($_.url -and $_.url -like "*/$bin-$target*")
    } | Select-Object -First 1

    if (-not $match) {
      Write-Host "    [skip] $bin not listed for $target in manifest" -ForegroundColor DarkGray
      continue
    }
    $url = if ($match.url) { $match.url } else {
      "https://github.com/$Repo/releases/download/$($manifest.tag)/$bin-$target.exe"
    }
    $dlPath = Join-Path $tmpDir "$bin.exe"
    Write-Host "==> Downloading $bin..." -ForegroundColor Cyan
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $dlPath -TimeoutSec 120

    if ($match.sha256) {
      $actual = (Get-FileHash -Path $dlPath -Algorithm SHA256).Hash.ToLowerInvariant()
      $expect = $match.sha256.ToLowerInvariant()
      if ($actual -ne $expect) {
        throw "SHA-256 mismatch for ${bin}: expected $expect, got $actual"
      }
      Write-Host "    SHA-256 verified." -ForegroundColor Green
    }

    $dest = Join-Path $InstallDir "$bin.exe"
    Copy-Item -Path $dlPath -Destination $dest -Force
  }
} finally {
  Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
}

# Seed starter config ONLY if absent (never overwrite existing config).
$cfgDir = Join-Path $env:APPDATA "HRPC"
$cfgPath = Join-Path $cfgDir "hrpc.toml"
if (-not (Test-Path $cfgPath)) {
  New-Item -ItemType Directory -Force -Path $cfgDir | Out-Null
  $hostName = $env:COMPUTERNAME
  @"
[node]
name = "$hostName"
tags = ["windows", "desktop"]

[mesh]
listen = "0.0.0.0:7472"

[mesh.discovery]
tailscale = true
mdns = true

[web]
enabled = true
hub_priority = 40
"@ | Set-Content -Path $cfgPath -Encoding UTF8
  Write-Host "==> Created starter config: $cfgPath" -ForegroundColor Green
} else {
  Write-Host "==> Existing config preserved: $cfgPath" -ForegroundColor Yellow
}

# Add InstallDir to User PATH if missing.
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not $userPath -or ($userPath -split ';' -notcontains $InstallDir)) {
  $newPath = if ($userPath) { "$userPath;$InstallDir" } else { $InstallDir }
  [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
  $env:Path = "$env:Path;$InstallDir"
  Write-Host "==> Added $InstallDir to user PATH." -ForegroundColor Green
}

$edgeExe = Join-Path $InstallDir "hrpc-edge.exe"
$trayExe = Join-Path $InstallDir "hrpc-tray.exe"
if (-not $NoStart -and (Test-Path $edgeExe)) {
  try {
    $actEdge = New-ScheduledTaskAction -Execute $edgeExe -WorkingDirectory $InstallDir
    $trigEdge = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
    Register-ScheduledTask -TaskName "HRPC-Edge" -Action $actEdge -Trigger $trigEdge -Force | Out-Null
    if (Test-Path $trayExe) {
      $actTray = New-ScheduledTaskAction -Execute $trayExe -WorkingDirectory $InstallDir
      Register-ScheduledTask -TaskName "HRPC-Tray" -Action $actTray -Trigger $trigEdge -Force | Out-Null
    }
    Write-Host "==> Registered HRPC-Edge & HRPC-Tray logon tasks." -ForegroundColor Green
  } catch {
    Write-Host "    [warn] Could not register scheduled tasks: $($_.Exception.Message)" -ForegroundColor Yellow
  }

  $running = Get-Process -Name "hrpc-edge" -ErrorAction SilentlyContinue
  if (-not $running) {
    Start-Process -FilePath $edgeExe -WorkingDirectory $InstallDir -WindowStyle Hidden
  }
  if ((Test-Path $trayExe) -and -not (Get-Process -Name "hrpc-tray" -ErrorAction SilentlyContinue)) {
    Start-Process -FilePath $trayExe -WorkingDirectory $InstallDir
  }

  $ready = $false
  for ($i = 0; $i -lt 25; $i++) {
    Start-Sleep -Milliseconds 500
    try {
      $r = Invoke-RestMethod -Uri "http://127.0.0.1:7472/edge/v1/status" -TimeoutSec 2
      if ($r) { $ready = $true; break }
    } catch {}
  }

  if ($ready) {
    Write-Host ""
    Write-Host "HRPC is running!" -ForegroundColor Green
    Write-Host "  Guided Setup : http://127.0.0.1:7472/welcome"
    Write-Host "  Fleet Hub    : http://127.0.0.1:7472/"
    Write-Host "  HTTPS Serve  : tailscale serve --bg --https=443 http://127.0.0.1:7472"
    if (-not $NoOpenBrowser) {
      Start-Process "http://127.0.0.1:7472/welcome"
    }
  } else {
    Write-Host "[warn] hrpc-edge did not answer on :7472 within 12s." -ForegroundColor Yellow
  }
}

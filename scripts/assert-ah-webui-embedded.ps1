# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Windows counterpart of scripts/assert-ah-webui-embedded.sh.
#
# Proves that a built/installed ah.exe actually SERVES the WebUI from its
# compile-time embedded assets (rust-embed) rather than the "WebUI not
# available" fallback page. The Windows Electron app spawns this exact binary
# as `ah webui`, so this is the post-build proof for the Windows channel.
#
# Usage:
#   pwsh -File scripts/assert-ah-webui-embedded.ps1 -AhBin target\x86_64-pc-windows-msvc\release\ah.exe
#
# Exits 0 when the embedded WebUI is served; non-zero otherwise.

param(
  [string]$AhBin = "ah.exe",
  [int]$Port = 18099,
  [int]$MaxWaitSecs = 30
)

$ErrorActionPreference = "Stop"
$host_ip = "127.0.0.1"
$base = "http://${host_ip}:${Port}"

if (-not (Get-Command $AhBin -ErrorAction SilentlyContinue) -and -not (Test-Path $AhBin)) {
  Write-Error "[assert-webui] FAIL: ah binary not found: $AhBin"
  exit 1
}

# Isolate runtime state so this never collides with a real install / daemon.
$testHome = Join-Path $env:TEMP ("ah-webui-assert-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $testHome | Out-Null

Write-Host "[assert-webui] Using ah binary: $AhBin"
Write-Host "[assert-webui] Starting 'ah webui' on ${base} (embedded assets; AH_WEBUI_DIR unset)..."

# Force embedded assets: clear any AH_WEBUI_DIR override for the child process.
$env:AH_WEBUI_DIR = $null
$env:AH_HOME = $testHome

$proc = Start-Process -FilePath $AhBin `
  -ArgumentList @("webui", "--port", "$Port", "--host", $host_ip) `
  -PassThru -WindowStyle Hidden `
  -RedirectStandardOutput (Join-Path $testHome "out.log") `
  -RedirectStandardError (Join-Path $testHome "err.log")

function Stop-Webui {
  try {
    $pidPath = Join-Path $testHome "server.pid"
    if (Test-Path $pidPath) {
      $json = Get-Content $pidPath -Raw -ErrorAction SilentlyContinue | ConvertFrom-Json -ErrorAction SilentlyContinue
      if ($json -and $json.pid) { Stop-Process -Id ([int]$json.pid) -Force -ErrorAction SilentlyContinue }
    }
  } catch {}
  try {
    $legacyPidPath = Join-Path $testHome "daemon.pid"
    if (Test-Path $legacyPidPath) {
      $json = Get-Content $legacyPidPath -Raw -ErrorAction SilentlyContinue | ConvertFrom-Json -ErrorAction SilentlyContinue
      if ($json -and $json.pid) { Stop-Process -Id ([int]$json.pid) -Force -ErrorAction SilentlyContinue }
    }
  } catch {}
  try { if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue } } catch {}
  try { Remove-Item -Recurse -Force $testHome -ErrorAction SilentlyContinue } catch {}
}

try {
  # Wait for the HTTP listener.
  $up = $false
  $deadline = (Get-Date).AddSeconds($MaxWaitSecs)
  while ((Get-Date) -lt $deadline) {
    foreach ($probe in @("/api/v1/healthz", "/health")) {
      try {
        Invoke-WebRequest -Uri "$base$probe" -TimeoutSec 5 -UseBasicParsing | Out-Null
        $up = $true; break
      } catch { }
    }
    if ($up) { break }
    Start-Sleep -Milliseconds 300
  }
  if (-not $up) {
    Get-Content (Join-Path $testHome "out.log"), (Join-Path $testHome "err.log") -ErrorAction SilentlyContinue | Write-Host
    Write-Error "[assert-webui] FAIL: server did not become reachable at $base within ${MaxWaitSecs}s"
    exit 1
  }

  # Fetch the SPA root. This is the load-bearing assertion.
  $code = 0
  $body = ""
  try {
    $resp = Invoke-WebRequest -Uri "$base/" -TimeoutSec 10 -UseBasicParsing
    $code = [int]$resp.StatusCode
    $body = [string]$resp.Content
  } catch {
    # Invoke-WebRequest throws on 4xx/5xx; capture the response body if present.
    if ($_.Exception.Response) {
      $code = [int]$_.Exception.Response.StatusCode
      try {
        $reader = New-Object System.IO.StreamReader($_.Exception.Response.GetResponseStream())
        $body = $reader.ReadToEnd()
      } catch { }
    }
  }

  if ($body -match "WebUI not available") {
    Write-Error "[assert-webui] FAIL: GET / served the 'WebUI not available' fallback - the CSR bundle was NOT embedded in this build (run 'just build-electron-windows-x64' which builds the CSR bundle first)"
    exit 1
  }
  if ($code -ne 200) {
    Write-Error "[assert-webui] FAIL: GET / returned HTTP $code (expected 200)"
    exit 1
  }
  if (($body -notmatch 'id="app"') -or ($body -notmatch 'type="module"')) {
    Write-Host ($body.Substring(0, [Math]::Min(1024, $body.Length)))
    Write-Error "[assert-webui] FAIL: GET / is missing real SPA markers (#app container / module script)"
    exit 1
  }

  Write-Host "[assert-webui] PASS: '$AhBin' serves the embedded WebUI (real CSR shell at $base/)."
  exit 0
}
finally {
  Stop-Webui
}

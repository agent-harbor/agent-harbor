$ErrorActionPreference = "Stop"

# Ensure Pixi-installed tools are available when Just runs on Windows.
$repoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$pixiRoot = $repoRoot
$pixiBin = Join-Path $pixiRoot ".pixi\\bin\\bin"
$pixiEnv = Join-Path $pixiRoot ".pixi\\envs\\default"

$pixiPaths = @(
  $pixiBin,
  $pixiEnv,
  (Join-Path $pixiEnv "Library\\bin"),
  (Join-Path $pixiEnv "Library\\usr\\bin"),
  (Join-Path $pixiEnv "Library\\mingw-w64\\bin"),
  (Join-Path $pixiEnv "Scripts"),
  (Join-Path $pixiEnv "bin")
)

$env:PATH = ($pixiPaths -join ";") + ";" + $env:PATH

if ($args.Count -eq 0) {
  exit 0
}

$command = $args -join " "
Invoke-Expression $command

if ($LASTEXITCODE -ne 0) {
  exit $LASTEXITCODE
}

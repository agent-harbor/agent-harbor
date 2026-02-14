$ErrorActionPreference = "Stop"

$clangCandidates = @(
  "C:\\msys64\\clangarm64\\bin\\clang.exe",
  "C:\\msys64\\mingw64\\bin\\clang.exe",
  "C:\\Program Files\\Git\\clangarm64\\bin\\clang.exe"
)

$clangPath = $clangCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $clangPath) {
  Write-Error @"
clang.exe was not found. On Windows ARM64, conda-forge does not provide clang/lld,
so install the MSYS2 clangarm64 toolchain:

  pacman -Suy
  pacman -S mingw-w64-clang-aarch64-clang

Then re-run: pixi run build-rust
"@
  exit 1
}

$clangDir = Split-Path -Parent $clangPath
$env:PATH = "$clangDir;" + $env:PATH
$env:CC = "clang"
$env:CXX = "clang++"

cargo build

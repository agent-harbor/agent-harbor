#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Generate Electron app icons from source assets
# Requires: ImageMagick (convert), librsvg (rsvg-convert)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Output directories
ELECTRON_ICONS_DIR="$PROJECT_ROOT/electron-app/assets/icons"
ELECTRON_ASSETS_DIR="$PROJECT_ROOT/electron-app/assets"

# Source files
FAVICON_ICO="$PROJECT_ROOT/apps/agent-harbor.com/app/favicon.ico"
LOGO_PNG="$PROJECT_ROOT/apps/agent-harbor.com/public/logo.png"
LOGO_SVG="$PROJECT_ROOT/webui/app/src/assets/agent-harbor-logo.svg"

# Colors
red() { echo -e "\033[0;31m$*\033[0m"; }
green() { echo -e "\033[0;32m$*\033[0m"; }
blue() { echo -e "\033[0;34m$*\033[0m"; }
yellow() { echo -e "\033[1;33m$*\033[0m"; }

# Check dependencies
check_deps() {
  local missing=()

  if ! command -v convert &>/dev/null; then
    missing+=("ImageMagick (convert)")
  fi

  if ! command -v rsvg-convert &>/dev/null; then
    missing+=("librsvg (rsvg-convert)")
  fi

  if [[ ${#missing[@]} -gt 0 ]]; then
    red "Missing dependencies:"
    for dep in "${missing[@]}"; do
      echo "  - $dep"
    done
    echo ""
    echo "Install via nix develop or:"
    echo "  brew install imagemagick librsvg  # macOS"
    echo "  apt install imagemagick librsvg2-bin  # Ubuntu/Debian"
    exit 1
  fi
}

# Create icon-only SVG by extracting just the dot pattern from the full logo
create_icon_svg() {
  local output="$1"

  blue "Creating icon-only SVG..."

  # The dot pattern in agent-harbor-logo.svg spans roughly 0-261 in both dimensions
  # Extract just that portion as a square icon
  cat >"$output" <<'ICONSVG'
<svg width="261" height="261" viewBox="0 0 261 261" fill="none" xmlns="http://www.w3.org/2000/svg">
<path d="M77.5 101C90.4787 101 101 90.4787 101 77.5C101 64.5213 90.4787 54 77.5 54C64.5213 54 54 64.5213 54 77.5C54 90.4787 64.5213 101 77.5 101Z" fill="#00FFF7"/>
<path d="M130.5 214C143.479 214 154 224.521 154 237.5C154 250.479 143.479 261 130.5 261C117.521 261 107 250.479 107 237.5C107 224.521 117.521 214 130.5 214ZM77.5 161C90.4787 161 101 171.521 101 184.5C101 197.479 90.4787 208 77.5 208C64.5213 208 54 197.479 54 184.5C54 171.521 64.5213 161 77.5 161ZM130.5 161C143.479 161 154 171.521 154 184.5C154 197.479 143.479 208 130.5 208C117.521 208 107 197.479 107 184.5C107 171.521 117.521 161 130.5 161ZM184.5 161C197.479 161 208 171.521 208 184.5C208 197.479 197.479 208 184.5 208C171.521 208 161 197.479 161 184.5C161 171.521 171.521 161 184.5 161ZM23.5 107C36.4787 107 47 117.521 47 130.5C47 143.479 36.4787 154 23.5 154C10.5213 154 0 143.479 0 130.5C3.09244e-06 117.521 10.5213 107 23.5 107ZM77.5 107C90.4787 107 101 117.521 101 130.5C101 143.479 90.4787 154 77.5 154C64.5213 154 54 143.479 54 130.5C54 117.521 64.5213 107 77.5 107ZM184.5 107C197.479 107 208 117.521 208 130.5C208 143.479 197.479 154 184.5 154C171.521 154 161 143.479 161 130.5C161 117.521 171.521 107 184.5 107ZM237.5 107C250.479 107 261 117.521 261 130.5C261 143.479 250.479 154 237.5 154C224.521 154 214 143.479 214 130.5C214 117.521 224.521 107 237.5 107ZM130.5 54C143.479 54 154 64.5213 154 77.5C154 90.4787 143.479 101 130.5 101C117.521 101 107 90.4787 107 77.5C107 64.5213 117.521 54 130.5 54ZM184.5 54C197.479 54 208 64.5213 208 77.5C208 90.4787 197.479 101 184.5 101C171.521 101 161 90.4787 161 77.5C161 64.5213 171.521 54 184.5 54ZM130.5 0C143.479 0 154 10.5213 154 23.5C154 36.4787 143.479 47 130.5 47C117.521 47 107 36.4787 107 23.5C107 10.5213 117.521 3.09264e-06 130.5 0Z" fill="url(#paint0_linear)"/>
<defs>
<linearGradient id="paint0_linear" x1="63" y1="69" x2="261" y2="195" gradientUnits="userSpaceOnUse">
<stop stop-color="#40C6FF"/>
<stop offset="1" stop-color="#D9D9FE"/>
</linearGradient>
</defs>
</svg>
ICONSVG

  green "  Created: $output"
}

# Generate PNG icons at various sizes from SVG
generate_png_icons() {
  local svg_source="$1"
  local output_dir="$2"

  blue "Generating PNG icons from SVG..."

  mkdir -p "$output_dir"

  # Sizes required for electron-builder Linux icons
  local sizes=(16 24 32 48 64 128 256 512 1024)

  for size in "${sizes[@]}"; do
    local output="$output_dir/${size}x${size}.png"
    echo "  Generating ${size}x${size}..."
    rsvg-convert -w "$size" -h "$size" "$svg_source" -o "$output"
  done

  green "  Generated ${#sizes[@]} PNG icons in $output_dir"
}

# Generate macOS .icns file
generate_icns() {
  local output_dir="$1"
  local icns_output="$2"

  blue "Generating macOS .icns file..."

  # Create iconset directory
  local iconset_dir="$output_dir/icon.iconset"
  mkdir -p "$iconset_dir"

  # macOS iconset requires specific naming: icon_NxN.png and icon_NxN@2x.png
  local sizes=(16 32 128 256 512)

  for size in "${sizes[@]}"; do
    local double=$((size * 2))

    # Standard resolution
    cp "$output_dir/${size}x${size}.png" "$iconset_dir/icon_${size}x${size}.png"

    # Retina (@2x) - use the next size up
    if [[ -f "$output_dir/${double}x${double}.png" ]]; then
      cp "$output_dir/${double}x${double}.png" "$iconset_dir/icon_${size}x${size}@2x.png"
    fi
  done

  # Generate .icns using iconutil (macOS only)
  if command -v iconutil &>/dev/null; then
    iconutil -c icns -o "$icns_output" "$iconset_dir"
    green "  Generated: $icns_output"
  else
    yellow "  Skipping .icns generation (iconutil not available - macOS only)"
  fi

  # Clean up iconset
  rm -rf "$iconset_dir"
}

# Generate Windows .ico file
generate_ico() {
  local output_dir="$1"
  local ico_output="$2"

  blue "Generating Windows .ico file..."

  # Windows .ico should include: 16, 24, 32, 48, 64, 128, 256
  convert \
    "$output_dir/16x16.png" \
    "$output_dir/24x24.png" \
    "$output_dir/32x32.png" \
    "$output_dir/48x48.png" \
    "$output_dir/64x64.png" \
    "$output_dir/128x128.png" \
    "$output_dir/256x256.png" \
    "$ico_output"

  green "  Generated: $ico_output"
}

# Copy favicon.ico as fallback
copy_favicon() {
  if [[ -f "$FAVICON_ICO" ]]; then
    blue "Copying existing favicon.ico..."
    cp "$FAVICON_ICO" "$ELECTRON_ASSETS_DIR/icon.ico"
    green "  Copied to: $ELECTRON_ASSETS_DIR/icon.ico"
  fi
}

main() {
  blue "====================================="
  blue " Electron Icon Generation"
  blue "====================================="
  echo ""

  check_deps

  # Create output directories
  mkdir -p "$ELECTRON_ICONS_DIR"
  mkdir -p "$ELECTRON_ASSETS_DIR"

  # Step 1: Create icon-only SVG
  local icon_svg="$ELECTRON_ASSETS_DIR/icon.svg"
  create_icon_svg "$icon_svg"

  # Step 2: Generate PNG icons at all sizes
  generate_png_icons "$icon_svg" "$ELECTRON_ICONS_DIR"

  # Step 3: Generate .icns for macOS
  generate_icns "$ELECTRON_ICONS_DIR" "$ELECTRON_ASSETS_DIR/icon.icns"

  # Step 4: Generate .ico for Windows
  generate_ico "$ELECTRON_ICONS_DIR" "$ELECTRON_ASSETS_DIR/icon.ico"

  # Step 5: Copy 512x512 as the main icon.png for electron-builder
  cp "$ELECTRON_ICONS_DIR/512x512.png" "$ELECTRON_ASSETS_DIR/icon.png"
  green "  Copied 512x512.png as icon.png"

  echo ""
  green "====================================="
  green " Icon generation complete!"
  green "====================================="
  echo ""
  echo "Generated files:"
  echo "  $ELECTRON_ASSETS_DIR/icon.svg    (source SVG)"
  echo "  $ELECTRON_ASSETS_DIR/icon.png    (512x512 PNG)"
  echo "  $ELECTRON_ASSETS_DIR/icon.ico    (Windows ICO)"
  echo "  $ELECTRON_ASSETS_DIR/icon.icns   (macOS ICNS)"
  echo "  $ELECTRON_ICONS_DIR/             (Linux PNGs: 16-1024px)"
  echo ""
  echo "electron-builder will automatically use these for:"
  echo "  - macOS: icon.icns"
  echo "  - Windows: icon.ico"
  echo "  - Linux: icons/ directory"
}

main "$@"

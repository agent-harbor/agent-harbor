#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# generate-background.sh - Generate DMG Background Image
# =============================================================================
#
# Generates a simple background image for the DMG installer with:
# - Gradient background
# - Arrow indicating drag direction
# - "Drag to Applications" text
#
# Requires ImageMagick (convert command) to be installed.
#
# Usage:
#   ./generate-background.sh [output.png]
#
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUTPUT="${1:-$SCRIPT_DIR/background.png}"

# DMG window dimensions (must match build-dmg.sh)
WIDTH=600
HEIGHT=400

# Icon positions (from build-dmg.sh)
APP_X=150
APP_Y=200
APPS_X=450
APPS_Y=200

# Arrow position (between the two icons)
ARROW_START_X=220
ARROW_END_X=380
ARROW_Y=200

# Check for ImageMagick
if ! command -v convert &>/dev/null; then
    echo "Error: ImageMagick (convert) is required but not installed."
    echo ""
    echo "Install with:"
    echo "  macOS:  brew install imagemagick"
    echo "  Ubuntu: sudo apt install imagemagick"
    echo "  Fedora: sudo dnf install ImageMagick"
    exit 1
fi

echo "Generating DMG background image..."

# Create a simple background with a gradient and instructional elements
# The design shows:
# - A subtle gradient background
# - An arrow pointing from left to right
# - Text instruction at the bottom

convert -size ${WIDTH}x${HEIGHT} \
    -define gradient:angle=135 \
    gradient:'#f5f5f7-#e8e8ed' \
    -fill '#666666' -font Helvetica -pointsize 16 \
    -gravity South -annotate +0+40 'Drag Agent Harbor to Applications to install' \
    -stroke '#007AFF' -strokewidth 3 \
    -draw "line $ARROW_START_X,$ARROW_Y $ARROW_END_X,$ARROW_Y" \
    -draw "line $((ARROW_END_X - 15)),$((ARROW_Y - 10)) $ARROW_END_X,$ARROW_Y" \
    -draw "line $((ARROW_END_X - 15)),$((ARROW_Y + 10)) $ARROW_END_X,$ARROW_Y" \
    "$OUTPUT"

echo "Generated: $OUTPUT"
echo "Dimensions: ${WIDTH}x${HEIGHT}"

# Verify the file was created
if [[ -f "$OUTPUT" ]]; then
    ls -la "$OUTPUT"
    echo ""
    echo "Background image created successfully!"
else
    echo "Error: Failed to create background image"
    exit 1
fi

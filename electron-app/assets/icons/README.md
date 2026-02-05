# Linux Desktop Icons

This directory should contain PNG icons at various sizes for the Linux desktop.
electron-builder expects icons named by their size (e.g., `16x16.png`, `512x512.png`).

## Required Sizes

For proper Linux desktop integration, provide the following sizes:

- `16x16.png`   - Small icon (menus, status bars)
- `24x24.png`   - XDG small icon
- `32x32.png`   - Default application icon
- `48x48.png`   - Large panel icon
- `64x64.png`   - Extra large icon
- `128x128.png` - High-DPI displays
- `256x256.png` - Very high-DPI displays
- `512x512.png` - Maximum resolution (scaled down as needed)

## Generation

You can generate these from a high-resolution source (1024x1024 PNG or SVG) using:

```bash
# Using ImageMagick
for size in 16 24 32 48 64 128 256 512; do
  convert source.png -resize ${size}x${size} ${size}x${size}.png
done
```

Or using the `scripts/generate-icons.sh` script (if available).

## electron-builder Behavior

When the `icon` field in `electron-builder.yml` points to a directory,
electron-builder will automatically use the appropriately sized PNG for:

- AppImage icon
- .deb package icon
- .rpm package icon
- .desktop file icon

## Fallback

If icons are not available, electron-builder will use a default Electron icon.
This is acceptable for development but not recommended for production releases.

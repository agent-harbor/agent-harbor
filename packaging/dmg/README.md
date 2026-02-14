# DMG Background Image

This directory contains assets for the macOS DMG installer appearance.

## Files

- `background.png` - The background image used in the DMG installer window
- `generate-background.sh` - Script to regenerate the background image

## Background Image Requirements

The background image should:

- Be 600x400 pixels (matching `DMG_WINDOW_WIDTH` and `DMG_WINDOW_HEIGHT` in build-dmg.sh)
- Include a visual indication of where to drag the app (left side) and Applications folder (right side)
- Use a clean, professional design consistent with Agent Harbor branding

## Icon Positions (configured in build-dmg.sh)

- AgentHarbor.app: X=150, Y=200
- Applications alias: X=450, Y=200

## Regenerating the Background

If you have ImageMagick installed, you can regenerate a simple placeholder:

```bash
./generate-background.sh
```

For a proper branded background, create a design in your preferred graphics tool
and export as PNG at 600x400 pixels.

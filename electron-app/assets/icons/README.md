# Linux Desktop Icons

PNG icons at each size electron-builder uses for the Linux desktop (AppImage,
.deb, .rpm and the .desktop file), named by size (`16x16.png` to
`1024x1024.png`). `electron-builder.yml` points its Linux `icon` at this
directory.

## Generation

These files, and every other app-icon asset, are generated from one master.
Do not edit them by hand:

```bash
python3 -m scripts.app_icon.generate   # or scripts/generate-electron-icons.sh
```

The master is `scripts/app_icon/master.json`, and its palette is BSG-AREQ1 in
`specs/Brand-Style-Guide.md`. `just test-app-icon` fails when a committed
icon differs from the master, or when the icon falls below the Dock-size
contrast that BSG-AREQ2 sets.

- Conceptualize the mark as a physical or diegetic artifact — a UI readout, a stamp, a
  hardware seal — rather than a flat graphic. Narrative-driven projects get their strongest
  marks this way.
- Build it from structural geometry, not overly complex SVG paths.
- Never present the SVG in isolation. `preview.html` must embed it at 16px, 24px, 48px,
  120px and 320px, in BOTH light and dark mode, and in realistic contexts: a mock nav bar,
  a footer stamp, an app icon.
- Vector only. No PNG, JPEG, or base64 raster.
- The mark must stay legible at 16px. Fine detail turns to mud at that size — strip
  gradients and drop shadows from the small-scale variants.
- Use `currentColor` or CSS custom properties so the logo can be themed externally.
- `logo.svg` must render correctly standalone in Inkscape, Illustrator, and a bare browser.
  Fall back to presentation attributes (`fill`, `stroke`) where `currentColor` is not
  supported in the target environment.
- Validate the SVG as well-formed XML and check that it scales without clipping or
  distortion.

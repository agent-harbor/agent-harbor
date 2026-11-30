# Agentic Logo Design

> Universal skill for generating, iterating, and presenting production-ready SVG logos using a multi-agent or screenshot-driven workflow.
> This skill codifies the successful iteration loop that avoids "blind" vector generation by enforcing contextual HTML previews.

## 1. The Core Philosophy (Diegetic Design)

When designing logos (especially for deep-tech or narrative-driven projects), agents should conceptualize the logo as a **physical or diegetic artifact** rather than a flat graphic.

- Does it represent a UI readout? A physical stamp? A hardware seal?
- Design with structural geometry instead of overly complex SVG paths.
- Ensure the logo uses `currentColor` or standard CSS custom properties so it can be themed externally.

## 2. The Recommended Stack

1. **Generation**: Use code-heavy models (e.g., Claude 3.5 Sonnet / Claude Opus / Codex) to generate the raw `logo.svg`.
2. **Contextual Presentation**: _Never_ generate an SVG in isolation. The agent must concurrently generate a `preview.html` file that embeds the SVG and displays it:
   - At multiple scales (e.g., 16px, 24px, 48px, 120px, 320px).
   - In both Light and Dark modes (using CSS media queries or class toggles).
   - In realistic contexts (e.g., a mock navigation bar, a footer stamp, or an app icon).
3. **Validation**: Validate the SVG as well-formed XML and ensure it scales correctly without clipping or distortion.

## 3. The Iteration Loop (Screenshot-Driven)

If visual refinement is necessary:

1. Generate the `logo.svg` and `preview.html`.
2. Use **Playwright MCP** or a Headless Chrome wrapper to take a screenshot of `preview.html` at specific viewport sizes.
3. Pass the screenshot to a **Visual Design Reviewer sub-agent**.
4. The reviewer critiques geometry, alignment, legibility at 16px, and contrast.
5. The generator model implements the fixes in the SVG coordinates and CSS.
6. Repeat until the stop conditions of `guides/Visual-Design-Iteration.md` § "When to Stop Iterating" are met.

_Note: If the Playwright server hangs or is unavailable in the environment, fallback to static structural validation (checking XML validity, CSS balance, and numerical geometry limits in the code)._

## 4. Multi-Agent Competitions

When exploring early concepts, rely on a multi-agent competition:

1. Spawn 3-5 subagents using Agent Harbor tooling (e.g., dispatching concurrent `ah <agent>` jobs with different models).
2. Provide open-ended prompts to foster maximum creativity (or constrain them to a specific shape).
3. Require each agent to output into isolated subdirectories (e.g., `logos/model-a/`, `logos/model-b/`).
4. Review the `preview.html` of all competitors manually or via an `ah review` pass to select the winning direction.

## 5. Guardrails

- **Avoid Base64/Raster**: Do not output PNGs or JPEGs. SVGs must be purely vector math.
- **Maintain Scale**: At 16px, fine details turn to mud. The mark must remain legible when reduced. Strip out complex gradients and drop shadows for the small-scale variants.
- **Standalone Integrity**: The `logo.svg` file must render correctly on its own in standard tools (Inkscape, Illustrator, native browser) without relying on external CSS stylesheets. Use inline styles or presentation attributes (`fill`, `stroke`) as a fallback if `currentColor` isn't supported in the target environment.

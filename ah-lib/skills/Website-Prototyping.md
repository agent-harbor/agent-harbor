# Website Prototyping

> Universal skill for generating and iterating on unconstrained website design concepts before migrating to a final implementation substrate.
> This skill codifies a 4-phase lifecycle that separates marketing architecture, maximally creative pure-HTML prototyping, and framework migration to avoid "framework-stifled" ideation.

## 1. Phase 1: Foundation (Information Architecture)

You cannot design without knowing what you are building. Before any code is written:

- Use marketing and research skills to prepare the **Information Architecture (IA)** and copy.
- Output a structured design brief (e.g., `Marketing/Website-IA.md`) that explicitly lists the claims, sections, and structural goals of the site.
- Do not let the UI generate fake lorem ipsum copy; the design must be built around the real content constraints.

## 2. Phase 2: Unconstrained Prototyping (Pure HTML/CSS)

When ideating, agents must generate prototypes using **pure, vanilla HTML and CSS**.

- **Why:** Bypassing frameworks (like React, Tailwind, Next.js) at the ideation stage prevents the model from getting bogged down in build tools, state management, or component boundaries. This forces the agent to focus 100% on maximum visual creativity and pushing the boundaries of what is possible in the DOM.
- **The Playbook:**
  1. Launch a multi-agent competition. Use `ah <agent> "..."` to spawn concurrent jobs using different models (e.g., Claude Code, Codex, Grok).
  2. Ask for wildly different, unprimed directions or specific diegetic themes.
  3. Require each agent to output into isolated subdirectories (e.g., `design-prototypes/concept-a/index.html`).

## 3. Phase 3: Visual Refinement (The Iteration Loop)

Once a winning prototype is selected from the unconstrained phase:

- Use the existing `guides/Visual-Design-Iteration.md` process to refine it.
- **Render to Image**: Open the HTML file via Playwright MCP or a Headless Chrome wrapper to capture deterministic screenshots.
- **Review**: Pass the screenshots to a Visual Reviewer subagent (via `ah review` or a direct prompt) for critique on typography, grid alignment, contrast, and spacing.
- **Fix**: Act on the reviewer's feedback directly in the CSS and repeat the loop until the stop conditions of `guides/Visual-Design-Iteration.md` § "When to Stop Iterating" are met.

## 4. Phase 4: Substrate Migration

Only after the visual design is locked in pure HTML/CSS should the agent migrate the code into the project's actual implementation substrate.

- **Deconstruct**: Break the monolithic HTML file down into the target framework's components (e.g., React components, Vue components, or Rust web framework components).
- **Make Dynamic**: Hook up dynamic state, routing, and interactivity that was stubbed out in the prototype phase.
- **Verify**: Ensure the migrated framework version perfectly matches the visual fidelity of the pure HTML/CSS prototype.

## Guardrails

- **No Frameworks in Phase 2**: Absolutely no Tailwind, React, or build steps during the unconstrained prototyping phase.
- **Claims Firewall**: The prototype must accurately reflect the copy generated in Phase 1. Do not invent new features or claims to fill empty space.

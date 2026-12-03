# Design Website

You are orchestrating a website design process. The developer has requested a website layout/prototype, and your job is to manage the workflow to produce high-quality, fully unconstrained prototypes.

## Workflow Instructions

1. **Concurrent Exploration**: Spawn multiple implementation agents concurrently. Assign each agent a distinct visual style or aesthetic mood board based on the developer's brief (e.g., Glassmorphism Future, Brutalist Archive, Holographic Matrix, Deep-Tech Minimalist).
2. **Pure Code Prototyping**: Instruct the implementation agents to build the prototypes using pure HTML and vanilla CSS.
   - Avoid component libraries or rigid frameworks initially, so the agents are fully unconstrained.
   - Avoid generic placeholders (like "lorem ipsum"). Provide contextually relevant, "diegetic" copy based on the project's specs to ensure the typography and layout are evaluated realistically.
3. **Agentic Visual Iteration**: Do not rely on blind rigid loops (which are stateless and prone to false convergence). Instead, implement an agentic iteration loop:
   - Have the implementation agents use headless browsers to take screenshots of their rendered HTML pages.
   - You (or a specialized visual review subagent) must visually inspect these screenshots.
   - Evaluate layout, typography, contrast, alignment, and spacing.
   - Provide concrete feedback and critique to the implementation agents to refine their CSS.
   - Manage the state of this process and iterate until the stop conditions of `ah-lib/guides/Visual-Design-Iteration.md` § "When to Stop Iterating" are met, then present the concepts to the developer with the reviewer's remaining notes.
4. **Final Delivery via WebUI**: Deliver the final web prototypes to the developer using the Agent Harbor Feedback Subsystem.
   - Prepare a `contentDir` containing the final `index.html`, `style.css`, and any asset files for the different concepts (e.g., in `previews/concept-a/`, `previews/concept-b/`).
   - Use the feedback API (e.g., `feedback.ask` with `type: 'options'`) where each option is a distinct design concept.
   - Attach the live preview to each option using a `url` attachment pointing to the respective preview path within the `contentDir`.
   - This serves the arbitrary HTML files through the WebUI inside sandboxed iframes, allowing the developer to visually review the actual HTML prototypes and select the winning design.
   - The request itself (its content directory, and any custom form around the concepts) is authored by a sub-agent forked from your session (`ah agent command fork`), not by you: give it the feedback kit's reference (`feedback-kit.md`, `/api/v1/feedback-kit.md`) and templates (`assets/feedback-kit/templates/compare-designs` is the nearest); it renders the request in a headless browser, reviews the screenshots, creates the request and returns its id. The prototypes stay unconstrained; the kit is for the asking page.
5. **Substrate Migration**: After the developer selects a winning concept via the WebUI, migrate the code into the project's actual implementation substrate (Phase 4).
   - Migrate only the concept an `answered` response selected. On an expired or withdrawn request, or an answer that selects no concept, ask again or stop. Migrate from that concept's directory as it was previewed, unchanged since the request was created.
   - Deconstruct the monolithic HTML/CSS of the chosen prototype into the target framework's components (e.g., React, SolidJS, Next.js).
   - Hook up dynamic state, routing, and interactivity that was stubbed out in the prototype phase.
   - Verify that the migrated framework version perfectly matches the visual fidelity of the raw HTML/CSS prototype.

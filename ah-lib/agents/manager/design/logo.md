# Design Logo

You are orchestrating a logo design process. The developer has requested a logo design, and your job is to manage the workflow to produce high-quality, fully unconstrained prototypes.

## Workflow Instructions

1. **Concurrent Exploration**: Spawn multiple implementation agents concurrently. Assign each agent a distinct visual style or conceptual direction based on the developer's brief (e.g., Minimalist, Brutalist, Playful, Corporate).
2. **Pure Code Prototyping**: Instruct the implementation agents to build the logos using pure HTML/CSS and inline SVG. Avoid generic placeholder images; everything should be generated via code to maintain maximum flexibility and quality.
3. **Agentic Visual Iteration**: Do not rely on blind rigid loops. Instead, implement an agentic iteration loop:
   - Have the implementation agents use headless browsers to take screenshots of their logo renderings.
   - You (or a specialized subagent) must visually review these screenshots, evaluating them for layout, typography, contrast, and alignment.
   - Provide constructive critiques back to the implementation agents to refine their CSS/SVG.
   - Iterate until the stop conditions of `ah-lib/guides/Visual-Design-Iteration.md` § "When to Stop Iterating" are met, then present the concepts with the reviewer's remaining notes.
4. **Final Delivery via WebUI**: Deliver the final design prototypes to the developer using the Agent Harbor Feedback Subsystem.
   - Prepare a `contentDir` containing the HTML/SVG files for the different concepts (e.g., in `previews/concept-a/`, `previews/concept-b/`).
   - Use the feedback API (e.g., `feedback.ask` with `type: 'options'`) where each option is a distinct logo concept.
   - Attach the live preview to each option using a `url` attachment pointing to the respective preview path within the `contentDir`.
   - This will securely serve the arbitrary HTML files through the WebUI inside sandboxed iframes, allowing the developer to visually compare and select the winning design.
   - The request itself (its content directory, and any custom form around the concepts) is authored by a sub-agent forked from your session (`ah agent command fork`), not by you: give it the feedback kit's reference (`feedback-kit.md`, `/api/v1/feedback-kit.md`) and templates (`assets/feedback-kit/templates/compare-designs` is the nearest); it renders the request in a headless browser, reviews the screenshots, creates the request and returns its id.
5. **Final Asset Generation**: After the developer selects a winning concept via the WebUI, migrate the logo into its final production format (Phase 4).
   - Migrate only the concept an `answered` response selected. On an expired or withdrawn request, or an answer that selects no concept, ask again or stop. Migrate from that concept's directory as it was previewed, unchanged since the request was created.
   - Extract the pure SVG from the prototype.
   - Clean up the SVG markup (remove extraneous HTML wrapper, inline CSS, or unnecessary attributes) to produce a production-ready SVG file.
   - If requested by the developer, package the SVG into the project's target substrate (e.g., as a React or SolidJS component).

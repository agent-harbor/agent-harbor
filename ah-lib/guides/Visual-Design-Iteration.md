# Visual Design Iteration with AI Agents

## The Core Loop

1. Make UI changes
2. Capture screenshots automatically (headless browser, test runner, or CLI tool)
3. Send screenshots to a review sub-agent with a design brief
4. Read the text summary (never raw images in main context)
5. Fix issues identified in the summary
6. Repeat until quality bar is met

## Why Sub-Agents for Visual Review

Screenshots consume thousands of context tokens. Loading them into the main
agent's context wastes budget and displaces code reasoning capacity.

Instead, delegate screenshot viewing to a disposable sub-agent:

- The sub-agent receives the screenshot + a brief describing the design intent
- It returns a concise text summary (200-300 words) with specific issues
- The main agent acts on the text summary without ever seeing the image
- Each review is independent — no accumulated visual context

## Automated Screenshot Capture

Set up screenshot automation early:

- Configure headless browser tests to save screenshots on assertion failure
- Add a "capture all screens" script that navigates key routes
- Store screenshots in a known directory with predictable names
- Include viewport size in the filename (e.g., `dashboard-1280x720.png`)

## Design System Tokens

Use semantic design tokens (CSS variables, theme objects) so sweeping
visual changes require modifying tokens, not hundreds of files:

```
--color-surface: #ffffff;
--color-text-primary: #1a1a1a;
--spacing-md: 16px;
--radius-card: 8px;
```

Benefits:

- Change one token to update the entire application
- Dark mode is a token swap, not a rewrite
- Agents can adjust design systematically instead of hunting through files

## Multi-Screen Consistency

Visual drift across screens is a common agent failure mode. Periodically:

- Capture ALL screens in a single batch
- Send the full set to a review sub-agent with "check for cross-page consistency"
- Look for: inconsistent spacing, mismatched colors, different button styles
- Fix at the token level when possible

## Component Isolation for Visual Testing

Use component isolation tools (Storybook, Ladle, or equivalent) to:

- Render each component in every meaningful state
- Catch visual regressions without running the full application
- Build a visual catalog that serves as living documentation
- Test edge cases (long text, empty state, error state, loading state)

## When to Stop Iterating

Stop visual iteration when:

- All screens pass the design brief criteria
- Cross-page consistency check finds no issues
- Edge cases (empty, error, loading) look intentional, not broken
- The review sub-agent's summary contains only minor or subjective notes

# Agent Harbor Website — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) first for shared brand identity.

## What You're Reviewing

The agent-harbor.com marketing website. A developer-facing landing page with feature demos, pricing, and documentation links. Uses Next.js + React with a distinct design language from the WebUI dashboard.

## Product-Specific Patterns

- Hero section with rotating AI model names and animated text
- Feature demo cards with interactive code/terminal previews
- Dark background (#05070d) with subtle gradients
- Material Design 3 inspired color tokens (see website globals.css)
- Motion animations via Framer Motion
- Responsive: mobile-first, breakpoints at sm/md/lg/xl

## Evaluation Priorities

1. Hero impact — immediately communicates what Agent Harbor does
2. Feature demos — interactive previews are engaging and functional
3. Animation quality — smooth, purposeful, not distracting
4. Mobile responsiveness — hero and features work on small screens
5. Performance — no layout shift, fast initial paint

## How to Report

Under 200 words. Rating 1-10.

**Consistency rule**: Brand identity (logo, name, cyan accent) must match Design-System.md. The website may use its own extended palette for marketing purposes.

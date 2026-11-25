<!-- cspell:words navigations -->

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

## Onboarding subset and the theme

> The operator, 2026-11-25: "The agent-harbor.com web-site can have a subset
> of the onboarding experience that includes the theme pick. A theme choice
> is one surface is remembered for the account and automatically chosen in
> the other surfaces."

Two sites answer on these names (`apps/agent-harbor.com/app/lib/constants.ts`):
the marketing site (this brief, `apps/agent-harbor.com`, Next.js) and the
hosted app on the apex `agent-harbor.com` (the WebUI behind the front-door
Worker, which sends anonymous navigations to the marketing site). Onboarding
needs an account, so the subset lives in the hosted app, not in the
marketing pages:

- **Where.** The hosted app, after sign-up: email verification and the
  organization wizard (`/onboarding`), then the theme step at `/welcome`
  ([Themes.md THM-9](Themes.md#thm-9-the-theme-step-of-first-run-onboarding),
  [User-Onboarding.md § Automatic Desktop App & WebUI Trigger](../User-Onboarding.md#automatic-desktop-app--webui-trigger)),
  then the portal. The steps that set up a machine are not on the web.
- **How the marketing site links in.** Its "Sign in" link (Navbar, CTA) goes
  to the app's `/auth/login`, and the sign-up path continues from there;
  the marketing site has no theme picker and stores nothing. A visitor who
  downloads the Desktop App picks the theme in its wizard instead (Step 3:
  Theme), and the hosted app then opens in it.
- **The marketing site's own look is not themed.** It keeps its own dark
  marketing palette (above) whatever the account's theme is: it is read
  anonymously, before there is an account to ask, and its tokens are not
  the WebUI's. It does not consume the WebUI theme tokens or `ThemePreview`
  (a React site, a SolidJS component); showing the themes there, for
  instance as a screenshot strip in a feature section, is a marketing
  decision, not part of onboarding.

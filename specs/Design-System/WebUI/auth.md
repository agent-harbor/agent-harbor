<!-- cspell:words deviceverification hostedunavailable inviteaccept inviteacceptpage loginpage onboardingwizard platformonly PLCS pressable resetpasswordpage signuppage upgradecta verifyemail verifyemailpage -->

# Sign-in, device verification, invitations, email verification, gates (AUTH)

Prefix `AUTH`. Review groups: `secondary-pages`, `states-auth`, `themes`,
`components` (inputs and buttons). Inherits
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md), and the shared controls of
[settings.md §2.1–§2.3](settings.md#21-the-secondary-page-frame-shared-by-every-secondary-brief)
(`SET-1` to `SET-35`), which this brief cites rather than repeats.

Surfaces (code checked 2026-11-21):

| Surface                                | Route / component                                                                                                                | Storybook title                                                                        |
| -------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| Password sign-in                       | `/auth/password`, `PasswordSignInPageView` (`pages/sign-in/`) over `PasswordSignInView` (`webui/shared/src/components/sign-in/`) | `Pages/Sign In` (`password*`); the view's states: `Sign In/Password`                   |
| Passkey sign-in                        | `/auth/passkey`, `PasskeySignInPageView` (`pages/sign-in/`) over `PasskeySignInView`                                             | `Pages/Sign In` (`passkey*`); the view's states: `Sign In/Password` (`passkey-page*`)  |
| Device verification                    | `/auth/device`, `DeviceVerificationPageView` (`pages/auth/`)                                                                     | `Pages/Auth/DeviceVerification`                                                        |
| Invitation accept                      | `/auth/invite/:token`, `InviteAcceptPageView` (`pages/auth/`)                                                                    | `Pages/Auth/InviteAccept`                                                              |
| Email verification                     | `/auth/verify-email`, `VerifyEmailPageView` (`pages/auth/`)                                                                      | `Pages/Auth/VerifyEmail`                                                               |
| Platform gate                          | `PlatformOnly` → `UpgradeCTA`                                                                                                    | `Platform/PlatformOnly`, `Platform/UpgradeCTA`                                         |
| Not available / forbidden              | `HostedOnlyRoute` → `HostedRouteUnavailable` ("Not available on this server")                                                    | none                                                                                   |
| Hosted platform auth (consistency set) | `/auth/login`, `/auth/signup`, `/auth/reset-password`: `AuthFormPageView` (`pages/auth/`) over `platform/src/auth/*`             | `Pages/Auth/Login`, `Pages/Auth/Signup`, `Pages/Auth/ResetPassword`; `Platform/Auth/*` |

There is **no Forbidden page**: a `403` on `/admin/*` or `/portal/*` in a
non-hosted deployment renders `HostedRouteUnavailable`; a hosted `403` has no
dedicated page (see the audit).

## 1. Purpose and top workflows

The signed-out visitor sees these pages first, so they carry the product's
first impression (operator, 2026-11-06: "The login page is still not designed
to match the style of the rest of agent harbor"). Workflows:

1. **Sign in** with a password (and optionally a passkey second factor), with
   "Keep me signed in", and land on the page originally requested
   ([WSIGN-AREQ1](../../WebUI-PRD.md#wsign-areq1-any-page-signed-out-leads-to-sign-in-and-back-statusproposed)).
2. **Recover from a refusal** without guessing: wrong password, throttled
   (countdown), no password set (the exact command), hub unreachable, plain
   HTTP warning.
3. **Approve or deny a device** (`ah login` device flow): compare the code
   with the one on the device, read the device name and key fingerprint,
   decide.
4. **Accept an invitation** to an organization, or create an account first.
5. **Verify an email address** from a link.
6. **Understand a gate**: a commercial feature in OSS (upgrade CTA), or an
   area this server does not offer.

## 2. Elements and states

### 2.1 One auth shell

Spec: [WSIGN-AREQ2](../../WebUI-PRD.md#wsign-areq2-the-sign-in-pages-look-like-agent-harbor-and-offer-keep-me-signed-in-statusproposed)
("one shared View, `SignInShell` … used by every sign-in page of the WebUI
(`/auth/password`, `/auth/passkey`, and the device page)"),
[PLCS-AREQ1](../../Platform-Login-and-Credential-Sync.md#plcs-areq1-an-unauthenticated-webui-session-sees-no-internal-page),
[Sign-in gate](../../WebUI-PRD.md#sign-in-gate-and-unauthenticated-behavior).

- **AUTH-1** Every auth page (password, passkey, device, invite, verify email)
  uses `SignInShell`: `bg-surface-page`, a centred card on `bg-surface-card`
  with `border-bdr`, 8 px radius, the dashboard-card shadow, 384 px (24 rem)
  wide at most, 16 px gutter on a phone. Today the device, invite and verify
  pages use their own frame (448 px, `p-8`, a mono brand-cyan "Agent Harbor"
  text instead of the mark): **fails** until migrated.
- **AUTH-2** Above the card: the Agent Harbor mark (36 px) and name (18 px,
  600, `--text-heading`), centred, 24 px above the card. Never the name as
  brand-coloured monospace text.
- **AUTH-3** Inside the card: `h1` heading (20 px, 600) naming the task ("Sign
  in", "Approve a device", "Join <organization>", "Verify your email"), one
  context line (14 px `--text-secondary`), 24 px to the body. The heading is
  in the card, not above it as a subtitle (today "Approve a Device" is a
  subtitle under the logo).
- **AUTH-4** No navigation, page title, breadcrumb or placeholder of the page
  that was asked for (WSIGN-AREQ1, PLCS-AREQ1). The browser tab title names
  the auth step only.
- **AUTH-5** Card vertical position: centred from `sm` up; top-aligned with
  40 px top padding on a phone (`phone-width` story).

### 2.2 Password sign-in (`Sign In/Password`)

- **AUTH-10 Field.** Visible "Password" label (14 px 500), 40 px input on the
  shared input surface with a ≥ 3:1 boundary (SET-11), focus on load, a
  show/hide toggle inside the right edge that is a 40×40 button with an
  accessible name and ≥ 3:1 icon, `autocomplete="current-password"`.
- **AUTH-11 Keep me signed in.** Checkbox (SET-18), unchecked by default,
  label "Keep me signed in on this device", hint "Not for shared computers"
  (12 px `--text-secondary`), 8 px under the field.
- **AUTH-12 Primary button.** Full width, 40 px, brand fill with a label at
  ≥ 4.5:1 in both themes (SET-20); busy: spinner + "Signing in…" or "Waiting
  for your passkey…", width unchanged, not pressable twice; disabled during a
  throttle countdown.
- **AUTH-13 Messages** (`SignInMessage`, the reference for SET-8): icon +
  text, tone border and tint, text `--text-primary`; one message at a time
  below the button (except the insecure-origin warning and the not-set notice,
  which sit above the form):
  - wrong password: error tone, no hub state named;
  - throttled: "Too many attempts. Try again in N s." counting down once a
    second, a second line "Your password was not changed.", and for ≥ 60 s the
    local end time; the countdown digits are tabular so the line does not
    jitter;
  - unreachable hub: error tone with the reason;
  - no password set: info tone, the exact command in a code block with a copy
    button (SET-24), and the `--server <name>` alternative;
  - plain-HTTP warning: warning tone, above the form, stays visible with the
    checkbox;
  - passkey-only notice: info tone with a link "Sign in with a passkey";
  - both factors: "Password accepted. Confirm with your passkey …" (info,
    `role="status"`).
- **AUTH-14 Alternative method.** "Use a passkey instead" / "Use a password
  instead" as a centred secondary link under the form, only when offered;
  link text ≥ 4.5:1 (light `#2881ff` fails at 14 px: SET-124).

### 2.3 Passkey sign-in (`passkey-page*` stories)

- **AUTH-20** Same shell; one primary "Sign in with a passkey" button; when
  enrolment is offered, a nickname field (visible label) and an "Add a
  passkey" secondary button; the Keep-me-signed-in checkbox.
- **AUTH-21** Insecure origin: a warning message that a passkey needs HTTPS or
  `localhost`, the primary button disabled with that reason visible (not only
  a disabled look).
- **AUTH-22** Both-factors page: the step is named ("Step 2 of 2: confirm with
  your passkey") so the user knows the password step succeeded.

### 2.4 Device verification (`Pages/Auth/DeviceVerification`)

Spec: WSIGN-AREQ2 (device page uses `SignInShell`),
[`ah login` device flow](../../Platform-Login-and-Credential-Sync.md#ah-login),
[device enrolment and trust](../../Platform-Login-and-Credential-Sync.md#device-enrollment-and-trust).

- **AUTH-30** Explanation line (14 px `--text-secondary`, ≤ 60 ch): a device
  is requesting access; compare the code.
- **AUTH-31 Code.** Label "Device code" (13 px 500 sentence case, not mono
  uppercase), the code in JetBrains Mono 20–24 px, letter-spacing 0.2–0.3 em,
  centred, in a 48 px input on the shared input surface (SET-11), editable;
  `autocomplete="one-time-code"`, `inputmode="text"`, uppercase transform.
- **AUTH-32 Requesting device panel.** On `--surface-inset`: "Requesting
  device" label (12 px `--text-secondary`), the device name (14 px mono
  `--text-primary`), the key fingerprint (12 px mono, `--text-secondary`,
  broken every 4–8 characters or wrapped with `overflow-wrap: anywhere`, with
  a copy button). The fingerprint is legible at ≥ 4.5:1.
- **AUTH-33 Actions.** Deny (secondary, turns danger on hover, SET-20) and
  Approve (primary) side by side, equal width, 40 px, Approve on the right;
  the primary label at ≥ 4.5:1 (today `text-white` on `--brand-primary`:
  1.26:1 in dark, 3.7:1 in light: **fails**). Busy: "Approving…" with a
  spinner; both disabled.
- **AUTH-34 Outcomes.** Approved: success message (SET-8) + "You can close
  this window" + a "Back to dashboard" link; denied: neutral message + link;
  expired / already decided: error message saying what to do ("Run `ah login`
  again on the device"); retryable error: error message above the actions,
  actions still enabled. Outcome banners use tokens (today `border-green-800
bg-green-900/20`, `border-red-800 bg-red-900/20`: dark-only tones that turn
  muddy in light).

### 2.5 Invitation accept (`Pages/Auth/InviteAccept`)

Spec: [Platform-Commercial §1.5](../../../platform/specs/Platform-Commercial.md#15-accept-invitation-authinvitetoken)
(the spec lives in the platform submodule): "Shows inviting organization name
and role".

- **AUTH-40** The card names the organization, the inviter and the role
  ("Jane Smith invited you to join **Acme Corp** as Member") and the invited
  email.
- **AUTH-41** Loading: a skeleton of the details lines (not a blank card).
- **AUTH-42** Primary "Accept invitation" (busy "Accepting…"); secondary
  links "Sign in to accept" and, when the server asks, "Create an account to
  accept", stacked and centred, 14 px, ≥ 4.5:1.
- **AUTH-43** Invalid link (no token, or a token the server does not know,
  404, as a mistyped or revoked invitation's is): an error message saying the
  link is incomplete or no longer valid and to ask the organization admin for a
  new one; the Accept button hidden, not merely disabled.
- **AUTH-44** Expired (410): error message with the server's reason ("ask the
  organization admin to send a new one"); no Accept button.
- **AUTH-45** Success: success message and redirect; if the redirect is
  delayed, a "Go to dashboard" link.
- **AUTH-46** Signed in as another account: when the signed-in account's
  email is not the invited email, the card says so and names both
  ("This invitation is for `alice@example.com`; you are signed in as
  `bob@example.com`"), and its primary action is "Sign in as
  `alice@example.com`", which signs out and returns to this invitation with
  its token. When the server refuses an acceptance because of the account,
  the card shows this state, not a generic error.
- **AUTH-47** Already accepted (`status` `accepted`): a message saying the
  invitation has been used, with a "Sign in" link; no Accept button.

### 2.6 Email verification (`Pages/Auth/VerifyEmail`)

Spec: [Platform-Commercial §1.4](../../../platform/specs/Platform-Commercial.md#14-email-verification-authverify-email).

- **AUTH-50** Loading: a 24–32 px spinner and "Verifying your email…" (14 px
  `--text-secondary`), centred; the spinner stops under reduced motion and is
  replaced by a static icon plus the words.
- **AUTH-51** Success: success message, a primary "Continue" button (not only
  a link).
- **AUTH-52** Error / expired: error message naming the cause, and the spec's
  "resend" action as a secondary button (missing today: audit).
- **AUTH-53** Missing token: an error message saying the link is incomplete.

### 2.7 Gates: upgrade CTA and not-available

Spec: [Platform-Commercial → feature slots](../../../platform/specs/Platform-Commercial.md#architectural-separation--feature-slots-pattern)
("No 404s. No broken links. Every URL renders something meaningful"),
[portal navigation gating](../../WebUI-PRD.md#portal-navigation-from-the-home-screen).

- **AUTH-60 UpgradeCTA.** Inside the page's shell (portal or app), a card
  (one bordered level, SET-4) centred in the content area, max 560 px: a
  40–48 px icon in a brand-tinted circle, heading "This feature requires Agent
  Harbor Platform" (18–20 px 600), one sentence naming the feature in bold
  (≤ 65 ch), a primary "Learn more" button with an external-link icon (label
  ≥ 4.5:1, SET-20). Vertical padding ≤ 96 px total: today `p-8` + `py-12` +
  `mt-8` leaves ~200 px of empty card.
- **AUTH-61** The CTA never appears as a surprise: a nav link that leads to it
  is labelled (a "Platform" badge in the nav, per the gating rule); the CTA is
  not used where the nav would hide the page.
- **AUTH-62 PlatformOnly.** Platform-enabled renders the child unchanged;
  local fallback renders AUTH-60 in the same container size the child would
  have, so the page layout does not jump.
- **AUTH-63 Not available on this server.** `HostedRouteUnavailable` uses
  `SignInShell`-like centring but **keeps** the app's way home: heading "Not
  available on this server", one sentence naming the area and why, a primary
  "Back to Agent Harbor" button. Its button label is `text-black` on
  `bg-brand` today: use `--text-inverse` (SET-20).
- **AUTH-64 Forbidden (403).** A hosted user who lacks a role sees the same
  card with heading "You don't have access to <area>", who can grant it
  (organization admin), and a link back; never a blank page or a raw JSON
  error. No page exists: "needs a page and a story" (audit).

### 2.8 Hosted platform auth pages (consistency set)

`Platform/Auth/LoginPage`, `SignupPage`, `ResetPasswordPage`,
`VerifyEmailPage`, `InviteAcceptPage` and `Platform/Onboarding/OnboardingWizard`
are stories in the platform repository and follow
[Platform-Design-Brief.md](../Platform-Design-Brief.md). They render the OSS
routes themselves (`routes/auth/*`, `routes/onboarding`: the same
`AuthFormPageView`, `VerifyEmailPageView`, `InviteAcceptPageView` and
`OnboardingPageView` as the `Pages/Auth/*` and `Pages/Onboarding` stories,
with the platform's view models when the submodule is present), so they are
a second set of stories of the same pages, not a separate implementation;
the platform owner is to remove them in favour of the `Pages/*` stories
(2026-11-26 audit). Until then findings on them go to the platform owner.

- **AUTH-70** The hosted login, signup and reset pages match AUTH-1 to AUTH-3
  (WSIGN-AREQ2 says `LoginPage` "can adopt `SignInShell`"); a reviewer notes
  every visible difference (card width, logo, button height, input style).
- **AUTH-71** Signup's password-strength meter is a `role="meter"` with a word
  ("weak / fair / strong") and tones meeting SET-32.

## 3. Layout and density

- **AUTH-80** At every width the card is 384 px (sign-in shell) and centred;
  at 1920 px the page is calm background with no decoration competing with
  the card (no grid pattern behind auth pages in dark, no gradient blobs).
- **AUTH-81** Card internal rhythm: 16 px between fields and messages, 24 px
  between heading block and body, 24–32 px card padding (`p-6 sm:p-8`).
- **AUTH-82** The card never scrolls internally; at 1000 px height the
  longest state (no password set + insecure warning + form) fits without the
  page scrolling at 1280 px; on a phone the page scrolls, not the card.
- **AUTH-83** The device page's fingerprint and code never overflow the card
  at 320 px width.

## 4. Typography

- **AUTH-90** Manrope for headings, labels, messages; JetBrains Mono only for
  the device code, fingerprints, device names and commands. Buttons and links
  are sans (today the device, invite and verify pages set buttons and links in
  mono: fails).
- **AUTH-91** Sizes: heading 20 px / 1.3; context and messages 14 px / 1.45;
  hint 12 px; minimum 12 px. Messages ≤ 60 ch per line inside the card.

## 5. Colour and contrast

- **AUTH-100** Text ≥ 4.5:1 on the card; field boundaries ≥ 3:1 (SET-11);
  focus ring ≥ 3:1 on both the field and the card (SET-14).
- **AUTH-101** Primary-button labels ≥ 4.5:1 in both themes (SET-20); the
  device page's `text-white` and the not-available page's `text-black` both
  move to `--text-inverse` with a light brand fill that passes.
- **AUTH-102** Message tones from `--status-*` tokens, never dark-only
  Tailwind shades; colour always paired with an icon and words.
- **AUTH-103** The card is the shared card surface (`SESSION_CARD_SURFACE`:
  the structural hairline `border-bdr` on `bg-surface-elevated`) plus
  `shadow-md` in light, as `SignInShell` does; the fields inside it carry the
  only strong (≥ 3:1) edges (the device code is an editable field, so it
  keeps its edge). An info box on the card (the requesting device and its
  key fingerprint) is a tonal inset without an edge (Design-System.md,
  "Borders").

## 6. Interaction states

- **AUTH-110** Tab order: field, show/hide toggle, checkbox, primary button,
  alternative link (WSIGN-AREQ2). Enter submits. Focus starts in the first
  field (device page: on Approve when the code is pre-filled from the link,
  else on the code field).
- **AUTH-111** Busy states block double submission and keep focus on the
  pressed button; after an error, focus moves to the message or back to the
  field, and the message is announced (`role="alert"`).
- **AUTH-112** Targets: inputs and buttons 40 px; links 24 px tall at least
  (padding); the copy and show/hide buttons 32–40 px.
- **AUTH-113** Motion: only the focus ring, the busy spinner and the
  countdown tick (R26: nothing infinite besides an in-flight spinner);
  reduced motion replaces the spinner with a static icon and the words.

## 7. Themes

- **AUTH-120** Dark: no neon glow on the button or logo; the brand cyan only
  on the primary button, focus ring, links and checkbox.
- **AUTH-121** Light: the card boundary visible (AUTH-103); links and the
  primary button pass contrast (AUTH-101, AUTH-14); message tints legible.
- **AUTH-122** Each story captured in both themes shows the same hierarchy;
  the phone-width story in both themes.

## 8. Anti-patterns that fail the review

- A different frame on the device, invite or verify page than on sign-in.
- The product name as monospace brand-cyan text instead of the mark.
- White text on the cyan or blue primary button.
- Uppercase mono labels ("DEVICE CODE") on a sans form.
- A message that names hub state (whether an account exists, how many tries
  remain) beyond what the spec allows.
- A spinner with no words; an infinite animation on an idle page.
- An invitation page that does not say who invited you to what.
- Stories named for a state that render a different one (see §9).
- A dead end: an outcome with no next step (link or button).
- An upgrade CTA with ~200 px of empty padding, or appearing under a nav link
  that gave no hint.

## 9. Review groups and captures

Sizes 900, 1280, 1600, 1920 (height 1000; auth pages also at 390×844 through
the `phone-width` story); themes dark and light.

### `states-auth`

| Story id                                      | Sizes           | Notes                   |
| --------------------------------------------- | --------------- | ----------------------- |
| `pages-sign-in--password`                     | 900, 1280, 1920 |                         |
| `pages-sign-in--password-busy`                | 1280            |                         |
| `pages-sign-in--password-wrong`               | 1280            |                         |
| `pages-sign-in--password-throttled`           | 1280            |                         |
| `pages-sign-in--password-throttled-long`      | 1280            |                         |
| `pages-sign-in--password-not-set`             | 1280            | longest state (AUTH-82) |
| `pages-sign-in--password-unreachable`         | 1280            |                         |
| `pages-sign-in--password-insecure-origin`     | 1280            |                         |
| `pages-sign-in--passkey-only-notice`          | 1280            |                         |
| `pages-sign-in--password-then-passkey-prompt` | 1280            |                         |
| `pages-sign-in--password-phone-width`         | as authored     |                         |
| `pages-sign-in--passkey`                      | 1280            |                         |
| `pages-sign-in--passkey-both-factors`         | 1280            |                         |
| `pages-sign-in--passkey-insecure-origin`      | 1280            |                         |
| `pages-auth-deviceverification--default`      | 900, 1280       |                         |
| `pages-auth-deviceverification--approved`     | 1280            | needs play (below)      |
| `pages-auth-deviceverification--expired`      | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--valid-invitation`   | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--loading`            | 1280            |                         |
| `pages-auth-inviteaccept--expired-invitation` | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--invalid-link`       | 1280            |                         |
| `pages-auth-inviteaccept--loading-details`    | 1280            |                         |
| `pages-auth-inviteaccept--expired-details`    | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--no-longer-valid`    | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--already-used`       | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--used-signed-in`     | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--sign-out-fails`     | 1280            | needs play (below)      |
| `pages-auth-inviteaccept--another-account`    | 900, 1280       | needs play (below)      |
| `pages-auth-verifyemail--loading`             | 1280            |                         |
| `pages-auth-verifyemail--success`             | 1280            |                         |
| `pages-auth-verifyemail--error`               | 1280            |                         |
| `pages-auth-verifyemail--missing-token`       | 1280            |                         |
| `platform-upgradecta--default`                | 1280, 1920      |                         |
| `platform-upgradecta--auth`                   | 1280            |                         |
| `platform-platformonly--local-fallback`       | 1280            |                         |
| `platform-platformonly--platform-enabled`     | 1280            |                         |

Story defects to fix before the baseline (the capture-tooling agent):

- (Done 2026-11-24: the three pages are Views over page ViewModels whose
  stories run on the stand-in auth services, `stand-ins/auth.ts`, on a
  hosted deployment; `--approved`, `--expired`, `--loading` and
  `--expired-invitation` press Approve or Accept in their play functions.)
- `pages-auth-deviceverification--*`: add `--denied`
  (play clicks Deny), `--submitting` (a never-resolving response),
  `--error-retryable` (500) and `--no-device-details` (no `device_name`).
- `pages-auth-inviteaccept--*`: add `--needs-account` and `--success`. The
  details stories wait in their play functions for the details or the state
  they name (`--valid-invitation` for the details lines).
- Missing: `pages-auth-hostedunavailable--default` (HostedRouteUnavailable)
  and `pages-auth-forbidden--default` (needs a page first, AUTH-64).

### `secondary-pages`

`pages-sign-in--password`, `pages-auth-deviceverification--default`,
`pages-auth-inviteaccept--valid-invitation`, `pages-auth-verifyemail--success`,
`platform-upgradecta--default` at 1280 and 1600, both themes, beside the
other secondary briefs' representatives.

### Hosted consistency set (`secondary-pages`, informational)

`platform-auth-loginpage--default`, `--with-validation-errors`,
`--with-server-error`, `--submitting`; `platform-auth-signuppage--default`,
`--password-strength-weak`, `--with-validation-errors`;
`platform-auth-resetpasswordpage--request-mode`, `--confirm-with-error`;
`platform-auth-verifyemailpage--success`;
`platform-auth-inviteacceptpage--default`, `--needs-account`;
`platform-onboarding-onboardingwizard--step-1-create-organization`,
`--step-2-choose-plan` at 1280, both themes. Findings go to the platform
owner (AUTH-70, AUTH-71).

### Target and stop criteria

- Target ≥ 8/10 for `states-auth` with only minor notes.
- Stop when: every OSS auth page uses one shell (AUTH-1–AUTH-3); every
  primary button passes contrast in both themes; every named story renders
  its named state; the invite page names organization, inviter and role; the
  gates have stories and a way back; and the hosted set's divergences are
  listed for the platform owner.
- Escalate after 4 rounds below 8.

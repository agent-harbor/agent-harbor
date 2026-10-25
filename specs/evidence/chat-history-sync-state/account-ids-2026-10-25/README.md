# Stable provider account ids: read-only live check (2026-10-25)

Evidence for keying chat-history accounts by a provider-issued account id
instead of by email (operator decision: the id is the key, the email is a
display label). It covers ChatGPT, Claude, Gemini and Grok.
[Chat-History-Sync-State.md](../../../Chat-History-Sync-State.md) §4.1,
§4.1.2 and §10 (questions 6 and 10) are the spec context.

## Method

- **Binary and environment.** The debug `ah` 0.6.16-dev at `agents`
  `9ab4047412`, run through the HBR6 wrapper inside the agent-harbor dev
  shell, with dev mode off and `AH_CHAT_HISTORY_KEY_FILE` set to the host key
  file. No build was run.
- **Read path.** `ah browser eval --profile <p> --url <u> --js <fn> --json`.
  This uses the automation host's own instance (`sessionOpen` and
  `sessionEvalScript` in `automation-rpc.ts`), which opens the managed
  profile the same way a backfill does. The instance was killed after each
  probe (`ah browser instance kill`). No product code was changed. No
  login-session, cookie import, copy or clear was run, and no backfill.
  Nothing was written to any chat-history database: the
  `hbr5-history/daemon.sqlite` store was opened only `immutable=1`, to
  count its emails.
- **Pages loaded.**
  - ChatGPT: `https://chatgpt.com/`.
  - Gemini: `https://gemini.google.com/app`. Pass 1 also loaded `/u/1/app`
    on each Gemini profile, to see what multi-login does.
  - Grok: `https://grok.com/`.
  - Claude: the document `https://claude.ai/api/bootstrap`, not the app.
    The automation host has no logout guard. In the HBR6 check, claude.ai's
    app POSTed `/api/auth/logout` after a 403 on its own listing. Loading
    the JSON document keeps the app's JavaScript from starting, so the app
    cannot sign the profile out.
- **Requests.** Only GETs, sent from the page with the page's credentials,
  one at a time, at least 2 s plus 0–50 % jitter apart. All of them are
  endpoints the web app or the backfill already calls:
  - ChatGPT: `/api/auth/session`, then `/backend-api/me` and
    `/backend-api/accounts/check/v4-2023-04-27` with the session's bearer
    token, which never left the page.
  - Claude: `/api/organizations`, plus `/api/bootstrap` as the document.
  - Grok: `/api/auth/session`, which the app calls on load
    (`hbr6-live-checks-2026-10-22/P1-grok-discover.json`).
  - Gemini: no request at all. The probe only read `window.WIZ_global_data`
    and the account control's label.

  A 429 for a provider would have stopped that provider. None occurred.
- **Privacy.** Each run picked a random 32-byte salt, which lived only in
  the driver's process environment and was never stored. In the page, every
  id is reduced to `HMAC-SHA256(salt, value)` truncated to 12 hex
  characters. Emails are lowercased and HMACed the same way, but only to
  group them: in this directory each email appears only as a group letter
  (`EA`, `EB`, …) and a domain class. The classes are `gmail`, `public`
  (outlook, yahoo, icloud, proton), `org` (the operator's work and dev
  domains) and `custom`. Names, tokens and cookie values are never read
  out. The id shapes are recorded as follows:
  - `user-<24>`: the literal prefix plus 24 characters;
  - `uuid`;
  - `digitsN`: N decimal digits;
  - `strN`: an opaque string of length N.
- **Two passes, two salts.** Pass 1 ran at 09:16–09:24Z on every probe.
  Pass 2 ran at 09:24–09:26Z: a Claude error-type diagnostic and Gemini on
  more profiles. Tags are comparable only within a pass.
- **Profile labels.**

  | Label | Profile |
  | --- | --- |
  | P1 | `default` |
  | P2–P11 | `profile-1` … `profile-10` |
  | P12–P22 | `profile-12` … `profile-22` |
  | P23 | `claude-minted` (not probed) |
  | P24 | the one profile whose directory name is an email |

`results.json` holds the per-probe results after scrubbing: shapes,
HMAC tags, enum literals and email groups. `SHA256SUMS` covers both files.

## Results

### ChatGPT: `user.id` of `/api/auth/session`

| Profile | Email group | `user.id` | `account.id` (session) | Structure / plan | JWT `user_id` = `chatgpt_user_id` = `user.id` | JWT `chatgpt_account_id` = `account.id` |
| --- | --- | --- | --- | --- | --- | --- |
| P1 | EA gmail | `b5972b33af02` | `cefb6f4859e1` | personal / pro | yes | yes |
| P2 | EB org | `bd6a9557e18a` | `a8be9dd6c045` | personal / promax | yes | yes |
| P24 | EB org | `bd6a9557e18a` | `a8be9dd6c045` | personal / promax | yes | yes |
| P3 | EC org | `7d2d1a0cf6cb` | `09fbdbf71935` | workspace / team | yes | yes |
| P9 | EE custom | `b2046718f8ea` | `53ea754af010` | workspace / team | yes | yes |
| P6 | none | none | none | signed out (session JSON with no `user`) | | |

- **Same account, same id.** P2 and P24 are signed in to one account
  (email group EB), and they report the same `user.id`. The other accounts
  each report a distinct `user.id`.
- **The id survives a failed session.** For P1 and P3 the session JSON
  carried an `error` string of 23 characters (a token-refresh failure), and
  the bearer GETs then answered 401 or 403. `user.id` was still reported.
- **The JWT's `sub`** (a `str35`) is not `user.id`. It is the identity
  provider's subject for the login method, so it is not usable as the
  account id.
- **Each entry of `accounts/check`** carries an `account_user_id` (a
  `str67`). It differs from `user.id` and identifies the user within that
  one account.
- **`/backend-api/me`** answered 200 only on P2 and P24, 402 on P9 and 401
  on P1 and P3. It is not needed.

### Claude: `account.uuid` of `/api/bootstrap`

- **P19** (email group EG, public) was the only Claude session that
  answered:
  - `account.uuid` is a `uuid`.
  - There is one membership: role `admin`, billing `none`, capabilities
    `chat`.
  - Its organization uuid is **not** the account uuid.
  - `/api/organizations` lists the same single organization.
- **Every other profile was signed out.** On P1–P7, P9, P11–P14, P16–P18,
  P21, P22 and P24:
  - `/api/bootstrap` answered with its normal keys, but `account` was null.
  - `/api/organizations` answered 403
    `error/permission_error/account_session_invalid` (pass 2, P1 and P2).

  These Claude sessions have expired. There is no Cloudflare mitigation
  (`cf-mitigated` was absent).
- **What this pass cannot show.** With one live account, the check cannot
  show that the uuid is equal across profiles or differs between accounts.

### Gemini: `WIZ_global_data.S06Grb`

| Profile | Signed in (`SNlM0e` present) | `S06Grb` | `W3Yyqf`, `qDCSke` | `oPEP7c` | Login-label email |
| --- | --- | --- | --- | --- | --- |
| P17, pass 1, `/app` | yes | `digits21` `58f6fdf5cdce` | same value as `S06Grb` | EF gmail | EF (same as `oPEP7c`) |
| P17, pass 1, `/u/1/app` | redirected to `/u/0/` | `58f6fdf5cdce` | same | EF | EF |
| P17, pass 2, `/app` | yes | `digits21` (pass-2 tag) | same value as `S06Grb` | EF | EF |
| P1, P24 (pass 1); P2, P3, P5, P6, P9 (pass 2) | no | empty | absent | absent | none |

- **The id is in three keys.** `S06Grb`, `W3Yyqf` and `qDCSke` hold one
  21-digit value, the shape of a Google account (Gaia) id.
- **`oPEP7c` is the account email.** It equals the email in the login
  control's label.
- **Other email-shaped keys are not the account.** `bTPVLd`, `gnD3ee` and
  `mBsHc` also hold email-shaped values. They are the same on every
  profile, signed in or not, so they are static configuration (not
  recorded).
- **`FdrFJe`** is a per-load session id: it changed between loads.
- **Multi-login.** `/u/1/` on a single-login profile redirects to `/u/0/`
  with the same account. No probed profile had a second Google account
  signed in, so the case where multi-login really changes the account was
  not observed.
- **What this pass cannot show.** With one signed-in Gemini profile, the
  check cannot show that the id differs between accounts.

### Grok: `session.userId` of `/api/auth/session`

| Profile | Email group | `session.userId` | `x-userid` cookie = `userId` | Linked X id (`xUserId`) | Organization |
| --- | --- | --- | --- | --- | --- |
| P1 | EA gmail | `uuid` `c083c6b77002` | yes | `digits8` | none (`organizationId` empty, kind 0) |
| P3 | ED org | `uuid` `cf1005d53c8d` | yes | `digits19` | none |
| P5 | ED org | `uuid` `cf1005d53c8d` | yes | `digits19` | none |

- **Same account, same id.** P3 and P5 are signed in to one account (email
  group ED), and they report the same `userId`. P1 is a different account
  with a different `userId`.
- **The session object contains:**
  - `userId` and `email`;
  - `sessionId`, which is not `userId`;
  - `xUserId` and `xUsername`, which describe the linked X account;
  - the organization fields `organizationId`, `organizationRole`,
    `organizationType` and `organizationKind`;
  - `googleEmail`, empty here, and `signInMethod`, which was 3 here.

### The existing store (`hbr5-history/daemon.sqlite`, read with `immutable=1`)

`chat_sync_accounts` holds one row, a Grok row with
`provider_user_id` NULL. **No ChatGPT or Claude user id is recorded.** The
store has the following accounts, by `chat_sessions.account_email`, and
this is what the probe of pass 1 found for each:

| Provider | Email group (sessions) | Signed-in profile that reports it now | Id obtainable read-only now |
| --- | --- | --- | --- |
| ChatGPT | EA (978) | P1 | yes |
| ChatGPT | EB (37) | P2, P24 | yes |
| ChatGPT | EC (331) | P3 | yes (session in refresh error, `user.id` still given) |
| Claude | EA (17) | none: P1 signed out | no |
| Claude | EB (8) | none: P2 and P24 signed out | no |
| Claude | EC (2) | none: P3 signed out | no |
| Claude | EH (1) | none: P6 signed out | no |
| Claude | EI (2) | none: P4 signed out | no |
| Gemini | EB (33) | none: P2 and P24 signed out of Gemini | no |
| Gemini | EC (33) | none: P3 signed out of Gemini | no |
| Grok | EA (399) | P1 | yes |
| Grok | EC (5) | none (P3 now reports account ED) | no |

Two profiles' recorded Grok email does not match what the session reports
now:

- P3's `metadata.json` records EC for Grok, but the session reports ED.
- P5 records a third email for Grok, and its session also reports ED.

The probe cannot tell whether that is an email change or a different
account signed in later.

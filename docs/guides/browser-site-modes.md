# Setting per-site modes on a browser profile

An agent that drives a browser profile can be told, site by site, how far it
may go: use the site fully, only read it, or stay away from it altogether.
You set this once, in the profile's `metadata.json`, and every agent-driven
use of the profile enforces it: `ah browser`, `ah ask`, `ah threads`, the
chat-history backfill, the sign-in checks and the forwarding-setup window.
Your own use of the profile is not restricted: `operator-only` means you may
use the site and an agent may not.

For the format's full definition and matching rules, see
[`specs/Agent-Browsers/Agent-Browser-Profiles.md` § Site modes](../../specs/Agent-Browsers/Agent-Browser-Profiles.md#site-modes).
For how `ah browser` enforces it, see
[`specs/Browser-Automation/Browser-Command.md` § Site modes](../../specs/Browser-Automation/Browser-Command.md#site-modes).

## The three modes

| Mode            | What an agent may do                                                                                                                                                                                                                                         |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `agent`         | Everything (the default for a site you do not list).                                                                                                                                                                                                         |
| `read-only`     | Only requests with a safe method (`GET`, `HEAD`, `OPTIONS`): open pages, follow links, `GET` forms, fetch. No `POST` forms, no `POST`/`PUT`/`PATCH`/`DELETE` requests, no beacons, no WebSockets. A site that changes something on a `GET` is not protected. |
| `operator-only` | Nothing: no page, no request. Use it for a site whose terms forbid agents.                                                                                                                                                                                   |

## Setting them

Find the profile's directory (`ah browser-profiles show <profile>` prints it; on macOS it
is under `~/Library/Application Support/agent-browser-profiles/<profile>/`, on
Linux under `~/.local/share/agent-browser-profiles/<profile>/`) and add a
`siteModes` block to its `metadata.json`:

```json
{
  "schemaVersion": 2,
  "profileName": "purchasing",
  "createdAt": "2026-11-13T09:00:00Z",
  "updatedAt": "2026-11-13T09:00:00Z",
  "createdBy": ["ah-cli"],
  "siteModes": {
    "sites": [
      { "site": "shop.example", "mode": "read-only" },
      { "site": "auction.example.net", "mode": "operator-only", "note": "terms forbid agents" }
    ]
  }
}
```

To let agents only read everywhere except a few sites, set a default:

```json
"siteModes": {
  "default": "read-only",
  "sites": [{ "site": "portal.example", "mode": "agent" }]
}
```

## How a site is named

- Write the **host**, not a URL: `shop.example`, not `https://shop.example/`.
  No port, path or `*`.
- A site includes its subdomains: `shop.example` also covers
  `www.shop.example`. List a subdomain separately to give it another mode; the
  most specific entry wins.
- Case, a trailing dot and the Unicode or `xn--` spelling of a name do not
  matter.
- An IP address covers exactly that address.
- Modes follow host names, not DNS: a site that also answers under another
  domain or on its IP address is covered only under the names you list, so
  list each of them.

## What a refusal looks like

A script that tries something the mode forbids gets an error with
`code: "SITE_MODE_REFUSED"`, and the site never receives the request:

```sh
ah browser eval --profile purchasing --url https://auction.example.net/ --js document.title --json
```

```json
"error": {
  "code": "SITE_MODE_REFUSED",
  "message": "refused GET https://auction.example.net/: site auction.example.net is operator-only in this profile; agents may not load it",
  "refusal": {
    "url": "https://auction.example.net/",
    "method": "GET",
    "mode": "operator-only",
    "site": "auction.example.net",
    "host": "auction.example.net"
  }
}
```

Commands other than `ah browser` report the same refusal in their error, as
a message starting `SITE_MODE_REFUSED:`.

## Which uses are bound

| Use                                                                                     | Bound?                                                                                                           |
| --------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `ah browser`, `ah ask`, `ah threads`, the chat-history backfill, sign-in checks         | Yes: every request is checked in the app's browser.                                                              |
| `ah ask --browser chromium`, the browser voice turn                                     | Yes: they run a separate Chromium that cannot check requests, so they refuse a profile that restricts any site.  |
| The forwarding-setup window (`--browser-profile`)                                       | Yes: the mail provider's settings (and dialog) sites it works on must be `agent` sites, or setup will not start. |
| The sign-in window you complete yourself (a login request), `ah browser-profiles login` | No: you drive it.                                                                                                |

## When the block has a mistake

No agent-driven command will drive a profile whose `siteModes` it cannot
read, so a typo never lifts a restriction. The error names the entry:

```text
browser profile 'purchasing' has an invalid siteModes block in …/metadata.json:
siteModes.sites[1].mode 'operator_only' is not one of: agent, read-only, operator-only
```

`ah browser doctor --profile purchasing` reports the same problem under its
`profile_metadata` check, and `ah browser-profiles show purchasing` prints the
modes as `ah browser` reads them (or the error).

## Limits

- The modes are enforced by the Agent Harbor app's browser (the Electron
  automation host), which reads them from `metadata.json` itself each time
  it opens the profile. A change therefore applies to browsers opened after
  it: an instance already open keeps the modes it opened with until you close
  it (`ah browser instance kill <instance>`) and open a new one. The `AH_BROWSER_SCRIPT_BACKEND=local|playwright` test
  backends refuse a profile that restricts any site rather than ignore the
  modes, and `ah browser` refuses an older app that does not enforce them.
- `ah browser run-script --os linux` runs inside a guest VM with the guest's
  own profiles; the modes of the host profile do not travel with it.
- In the forwarding-setup window you also sign in yourself; the pages you
  reach there are yours and are not restricted.

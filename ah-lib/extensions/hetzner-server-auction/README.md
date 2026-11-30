<!-- SPDX-License-Identifier: Apache-2.0 -->

# hetzner-server-auction — bundled site pack

Hetzner's public [server auction](https://www.hetzner.com/sb/) as a
[site pack](../../../specs/Extensions.md#site-packs-site-areq1site-areq6),
bundled with Agent Harbor and **disabled until a person enables it**
(`ah extensions enable hetzner-server-auction`).

It has one read-only script, `list-lots`: from the auction page it makes one
GET, of the JSON the page's own script loads to render its lots
(`/_resources/app/data/app/live_data_sb.json`), and returns each lot's id, CPU,
RAM, disks, monthly and setup price in EUR, and datacenter. It needs no
account and no login, fills in no form and never orders. Renting a lot goes
through the approval and prepared-order flows
([Interactive-Login-Requests](../../../specs/Interactive-Login-Requests.md)),
never through a pack script.

## Terms posture: read-only

Read on 2026-11-26:

- Hetzner Online's [General Terms and Conditions](https://www.hetzner.com/legal/terms-and-conditions/)
  (version 2.0.1, last updated 2026-11-17) and its
  [System Policies](https://www.hetzner.com/legal/system-policies/) say nothing
  about automated reading of the public website. Their only automation clause,
  section 5.2, forbids using Hetzner's servers for (d)DoS attacks; section 1.7
  concerns the Inference API.
- [robots.txt](https://www.hetzner.com/robots.txt) allows `/` for every user
  agent and disallows only search-parameter URLs.

The terms do not clearly allow automated reading, so the pack declares no more
than reading: `terms_posture = "allows-reading"` with
`default_mode = "read-only"` stated explicitly. Enabling the pack writes
`read-only` for `www.hetzner.com` into every Agent Browser Profile that has no
rule of its own for it (`source = "site-pack:hetzner-server-auction/server-auction"`);
an agent may then read the auction's public pages and data but send nothing
that is not a safe request. The operator can change the mode per profile.

## Health check

`list-lots` on `https://www.hetzner.com/sb/`, run by the real-site suite on its
schedule once the pack is enabled (SITE-AREQ5). It reports `broken` with a
reason (`auction_data_changed`, `auction_lot_changed`,
`auction_data_http_<status>`, `auction_data_not_json`) when the data no longer
has the shape it reads.

## Fixtures

`fixtures/www.hetzner.com/` holds a synthetic auction page and data file (two
made-up lots), laid out by host and path. The pack's tests serve them on a
loopback host through the test-only redirect of the suite
(`AH_TEST_SITE_PACK_REDIRECT`) and never contact Hetzner.

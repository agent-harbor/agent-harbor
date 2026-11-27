<!-- SPDX-License-Identifier: Apache-2.0 -->

# ebay — bundled site pack

eBay as a [site pack](../../../specs/Extensions.md#site-packs-site-areq1site-areq6),
bundled with Agent Harbor and **disabled until a person enables it**
(`ah extensions enable ebay`).

## Why it is operator-only

eBay's User Agreement forbids agents. Section 3, "Using eBay", bars using "any
robot, spider, scraper, data mining tools, data gathering and extraction tools,
or other automated means (including, without limitation buy-for-me agents,
LLM-driven bots, or any end-to-end flow that attempts to place orders without
human review) to access our Services for any purpose, except with the prior
express permission of eBay"
([User Agreement](https://www.ebay.com/help/policies/member-behaviour-policies/user-agreement?id=4259),
effective 2026-06-28; read on 2026-11-26).

So the pack declares `terms_posture = "forbids-agents"`, which makes every eBay
domain it lists `operator-only` (SITE-AREQ4). Enabling the pack writes that
mode into every Agent Browser Profile that has no rule of its own for the
domain, with `source = "site-pack:ebay/ebay"` as the stated reason; a profile
created later gets it too, and disabling the pack removes exactly those rules.
An agent's browser then sends eBay no request at all. The person keeps using
eBay in the same profile: the modes bind agents, not the person's own browsing.

Its health check does not run while eBay is `operator-only` (the real-site
suite lists it as skipped).

## What agents do instead: read the alert mail

An agent watching eBay for listings (an acquisition agent looking for used
servers, say) works from the mail eBay sends to the organization's mailbox,
which needs no browser:

- **Saved-search alerts** — the person saves a search on eBay and turns on its
  email alerts; each alert lists new listings matching it, each with a link to
  its listing page (`https://www.ebay.<tld>/itm/<item number>`).
- **Watched-item mail** — price drops, offers and endings of items the person
  watches.
- **Order and message mail** — the person's purchases and messages; an agent
  reads them only as the mailbox's rules allow.

Recognize the mail by its **authenticated sender domain**, not by its wording:
eBay's mail comes from eBay's own domains (`ebay.com` and the country domains
this pack lists), with SPF and DKIM aligned to them. Subject lines and layouts
vary by country and change over time; a message that only looks like eBay's
(a lookalike domain, a failing DKIM signature) is phishing and must not be
acted on. From an alert an agent may extract the item number, title, price
and ending time, and record the listing for the person; it never opens the
link in a browser and never contacts a seller through eBay.

## The script

`read-item` reads one listing page (title, price, condition). It is refused
for every agent while eBay is `operator-only`, which is how the pack ships. It
runs only on a profile whose operator deliberately set eBay to `read-only` or
`agent` (SITE-AREQ4: the operator can change the mode per profile, and takes
responsibility for doing so against eBay's terms).

## Fixtures

`fixtures/www.ebay.com/` holds synthetic pages (no real listing, seller or
account) in the markup the script reads, laid out by host and path
(`itm/1234567890.html` is served as `/itm/1234567890`). The pack's tests serve
them on a loopback host and never contact eBay.

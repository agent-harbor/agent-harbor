// SPDX-License-Identifier: Apache-2.0
//
// Read one eBay listing page: its title, price and condition, and the URL it
// was read from. Read-only: it loads nothing and submits nothing.
//
// eBay's terms forbid agents, so this pack ships `operator-only` and every
// agent run of this script is refused by the browser before any request
// reaches eBay. It runs only on a profile whose operator deliberately set
// eBay to `read-only` or `agent` (SITE-AREQ4: the operator can change the
// mode per profile). Agents otherwise learn about eBay listings from the
// alert mail eBay sends (README.md).
//
// On a page that is not a listing it returns `{ item: null }`, so the health
// check (were it ever run) judges only whether eBay serves its pages.
const read = selectors =>
  browser.evaluate(
    `(() => { for (const s of ${JSON.stringify(selectors)}) {
       const el = document.querySelector(s);
       if (el && el.textContent.trim()) return el.textContent.replace(/\\s+/g, ' ').trim();
     } return null; })()`,
  );
const url = await browser.evaluate('location.href');
const title = await read(['h1.x-item-title__mainTitle', '[data-testid="x-item-title"] h1']);
if (!title) return { item: null, url };
return {
  item: {
    title,
    price: await read(['.x-price-primary', '[itemprop="price"]']),
    condition: await read(['.x-item-condition-text', '[data-testid="x-item-condition"]']),
  },
  url,
};

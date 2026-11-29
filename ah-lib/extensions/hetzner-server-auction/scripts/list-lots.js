// SPDX-License-Identifier: Apache-2.0
//
// List the lots of Hetzner's public server auction. The script starts on the
// auction page (`https://www.hetzner.com/sb/`) and makes one GET: the JSON the
// page's own script loads to render its lots
// (`/_resources/app/data/app/live_data_sb.json`, seen on 2026-11-26). It
// posts nothing, needs no login and never orders: renting a lot goes through
// the approval and prepared-order flows, not through this pack.
//
// As a health check (SITE-AREQ5) it is healthy when the data still has the
// shape it reads; when the site changed under it, it returns
// `{ healthy: false, reason }` instead of guessing.
//
// The GET is made from the page, as the page's own script makes it, so it is
// the same same-origin request and the profile's site modes decide it like
// any other (a `read-only` site allows it).
const response = await browser.evaluate(
  `fetch('/_resources/app/data/app/live_data_sb.json', { method: 'GET', credentials: 'omit' })
     .then(async r => ({ status: r.status, text: await r.text() }))`,
);
if (response.status !== 200) {
  return { healthy: false, reason: `auction_data_http_${response.status}` };
}
let data;
try {
  data = JSON.parse(response.text);
} catch {
  return { healthy: false, reason: 'auction_data_not_json' };
}
if (!data || !Array.isArray(data.server)) {
  return { healthy: false, reason: 'auction_data_changed' };
}
const lots = data.server.map(lot => ({
  id: lot?.Id ?? null,
  cpu: lot?.Hardware?.CPU?.Name ?? null,
  ramGb: lot?.Hardware?.RAM?.Size ?? null,
  disks: Array.isArray(lot?.Hardware?.Storage?.Disks) ? lot.Hardware.Storage.Disks : [],
  monthlyEur: lot?.Prices?.monthly?.EUR ?? null,
  setupEur: lot?.Prices?.setup?.EUR ?? null,
  datacenter: lot?.Details?.Datacenter?.Name ?? null,
}));
if (lots.some(lot => typeof lot.id !== 'number' || typeof lot.monthlyEur !== 'number')) {
  return { healthy: false, reason: 'auction_lot_changed' };
}
return { lots };

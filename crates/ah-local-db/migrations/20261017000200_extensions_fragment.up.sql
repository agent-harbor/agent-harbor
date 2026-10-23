-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The `extras` configuration fragment becomes the `extensions` fragment
-- (specs/Extensions.md "Configuration-Backed Enablement"; Enabled-Practices
-- milestone EP1). Its per-Extension keys move from `extras.<name>.*` to
-- `extensions.<name>.*`, beside the `[extensions]` section's own keys.
--
-- Every reader looks the fragment up as `extensions` now, so a row still
-- named `extras` is invisible: an Extension an administrator enabled, pinned
-- or disabled there would silently lose that state. Each row is therefore
-- rewritten in place, on both engines (the PostgreSQL file is this one's
-- twin):
--
-- * `fragment_name` becomes `extensions`;
-- * the document's `extras` subtree moves to `extensions`, merged per Extension
--   name into an `extensions` subtree the document already holds (an entry
--   already there wins whole, as `fragment::migrate_legacy_document` and the
--   PostgreSQL twin's `||` decide), and every other top-level key is kept;
-- * every pin `extras.<rest>` becomes `extensions.<rest>`, in order;
-- * `version`, `updated_by` and `updated_at` are kept: nobody edited the
--   values, only their spelling changed.
--
-- A row whose (org, scope, scope key) already has an `extensions` fragment is
-- left exactly as it is, never merged across rows or overwritten; the
-- PostgreSQL twin reports how many it left.
--
-- `json(...)` keeps a moved subtree a JSON value rather than a quoted string
-- (https://www.sqlite.org/json1.html#jset); `->` reads a value as JSON text, so
-- a boolean or string entry stays one (https://www.sqlite.org/json1.html#jptr).
-- Pins are compared with `substr`, not `LIKE`, because SQLite's LIKE folds ASCII case.

UPDATE config_fragments
   SET fragment_name = 'extensions',
       document = CASE
           WHEN json_type(document, '$.extras') IS NULL THEN document
           WHEN json_type(document, '$.extras') = 'object' THEN json_set(
               json_remove(document, '$.extras'),
               '$.extensions',
               (SELECT json_group_object(merged.key, json(merged.value))
                  FROM (SELECT legacy.key AS key,
                               config_fragments.document -> legacy.fullkey AS value
                          FROM json_each(config_fragments.document, '$.extras') AS legacy
                         WHERE NOT EXISTS (
                                   SELECT 1
                                     FROM json_each(config_fragments.document, '$.extensions') AS cur
                                    WHERE json_type(config_fragments.document, '$.extensions') = 'object'
                                      AND cur.key = legacy.key)
                        UNION ALL
                        SELECT cur.key, config_fragments.document -> cur.fullkey
                          FROM json_each(config_fragments.document, '$.extensions') AS cur
                         WHERE json_type(config_fragments.document, '$.extensions') = 'object')
                       AS merged))
           ELSE json_set(
               json_remove(document, '$.extras'),
               '$.extensions',
               CASE
                   WHEN json_type(document, '$.extensions') IS NOT NULL
                       THEN json(document -> '$.extensions')
                   ELSE json('{}')
               END)
       END,
       enforced = (SELECT json_group_array(
                       CASE
                           WHEN substr(pin.value, 1, 7) = 'extras.'
                               THEN 'extensions.' || substr(pin.value, 8)
                           WHEN pin.value = 'extras' THEN 'extensions'
                           ELSE pin.value
                       END)
                     FROM json_each(config_fragments.enforced) AS pin)
 WHERE fragment_name = 'extras'
   AND NOT EXISTS (SELECT 1 FROM config_fragments AS taken
                    WHERE taken.org_id = config_fragments.org_id
                      AND taken.scope = config_fragments.scope
                      AND taken.scope_key = config_fragments.scope_key
                      AND taken.fragment_name = 'extensions');

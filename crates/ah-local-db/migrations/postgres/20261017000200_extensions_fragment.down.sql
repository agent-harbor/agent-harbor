-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261017000200_extensions_fragment on PostgreSQL: the twin of the
-- SQLite revert. Every `extensions` fragment is named `extras` again, with
-- its subtree and pins respelled; a row whose key already has an `extras`
-- fragment is left as it is.

DO $ah_extensions_fragment_down$
DECLARE
    fragments_forced boolean;
BEGIN
    SELECT relforcerowsecurity INTO fragments_forced
      FROM pg_catalog.pg_class WHERE oid = 'config_fragments'::regclass;
    ALTER TABLE config_fragments NO FORCE ROW LEVEL SECURITY;

    UPDATE config_fragments AS f
       SET fragment_name = 'extras',
           document = CASE
               WHEN (f.document -> 'extensions') IS NULL THEN f.document
               ELSE (f.document - 'extensions')
                    || jsonb_build_object('extras', f.document -> 'extensions')
           END,
           enforced = COALESCE(
               (SELECT jsonb_agg(
                           CASE
                               WHEN left(pin.value, 11) = 'extensions.'
                                   THEN 'extras.' || substr(pin.value, 12)
                               WHEN pin.value = 'extensions' THEN 'extras'
                               ELSE pin.value
                           END
                           ORDER BY pin.ordinality)
                  FROM jsonb_array_elements_text(f.enforced)
                       WITH ORDINALITY AS pin(value, ordinality)),
               '[]'::jsonb)
     WHERE f.fragment_name = 'extensions'
       AND NOT EXISTS (SELECT 1 FROM config_fragments AS taken
                        WHERE taken.org_id = f.org_id
                          AND taken.scope = f.scope
                          AND taken.scope_key = f.scope_key
                          AND taken.fragment_name = 'extras');

    IF fragments_forced THEN
        ALTER TABLE config_fragments FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_extensions_fragment_down$;

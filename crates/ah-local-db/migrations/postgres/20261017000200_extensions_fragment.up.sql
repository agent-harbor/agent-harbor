-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The `extras` configuration fragment becomes the `extensions` fragment
-- (specs/Extensions.md "Configuration-Backed Enablement"; Enabled-Practices
-- milestone EP1). The PostgreSQL twin of the SQLite migration of the same
-- name, which states the rules: each `extras` row is renamed in place, its
-- `extras` subtree moved to `extensions` and its `extras.<rest>` pins to
-- `extensions.<rest>`, keeping every other column. A row whose key already
-- has an `extensions` fragment is left unchanged, and how many were left is
-- reported.
--
-- `config_fragments` forces row-level security on the hosted plane, so the
-- migration lifts FORCE for its own statement and restores it, as the
-- workspace configuration keys migration does.

DO $ah_extensions_fragment$
DECLARE
    fragments_forced boolean;
    left_behind bigint;
BEGIN
    SELECT relforcerowsecurity INTO fragments_forced
      FROM pg_catalog.pg_class WHERE oid = 'config_fragments'::regclass;
    ALTER TABLE config_fragments NO FORCE ROW LEVEL SECURITY;

    UPDATE config_fragments AS f
       SET fragment_name = 'extensions',
           document = CASE
               WHEN (f.document -> 'extras') IS NULL THEN f.document
               ELSE (f.document - 'extras') || jsonb_build_object(
                   'extensions',
                   CASE
                       WHEN jsonb_typeof(f.document -> 'extras') = 'object' THEN
                           (f.document -> 'extras') || CASE
                               WHEN jsonb_typeof(f.document -> 'extensions') = 'object'
                                   THEN f.document -> 'extensions'
                               ELSE '{}'::jsonb
                           END
                       ELSE COALESCE(f.document -> 'extensions', '{}'::jsonb)
                   END)
           END,
           enforced = COALESCE(
               (SELECT jsonb_agg(
                           CASE
                               WHEN left(pin.value, 7) = 'extras.'
                                   THEN 'extensions.' || substr(pin.value, 8)
                               WHEN pin.value = 'extras' THEN 'extensions'
                               ELSE pin.value
                           END
                           ORDER BY pin.ordinality)
                  FROM jsonb_array_elements_text(f.enforced)
                       WITH ORDINALITY AS pin(value, ordinality)),
               '[]'::jsonb)
     WHERE f.fragment_name = 'extras'
       AND NOT EXISTS (SELECT 1 FROM config_fragments AS taken
                        WHERE taken.org_id = f.org_id
                          AND taken.scope = f.scope
                          AND taken.scope_key = f.scope_key
                          AND taken.fragment_name = 'extensions');

    SELECT count(*) INTO left_behind FROM config_fragments WHERE fragment_name = 'extras';
    IF left_behind > 0 THEN
        RAISE WARNING 'extensions fragment: % legacy extras fragment(s) were left unchanged because their scope already has an extensions fragment; they are not read',
            left_behind;
    END IF;

    IF fragments_forced THEN
        ALTER TABLE config_fragments FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_extensions_fragment$;

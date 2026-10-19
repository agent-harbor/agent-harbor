-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261017000200_extensions_fragment: every `extensions` fragment is
-- named `extras` again, its `extensions` subtree moves back to `extras` and
-- its `extensions.<rest>` pins back to `extras.<rest>`. A row whose key
-- already has an `extras` fragment is left as it is. Keys the section owns
-- (`extensions.default`, `extensions.trust.*`) are never stored in this
-- fragment, so nothing that belongs to the `[extensions]` section moves.

UPDATE config_fragments
   SET fragment_name = 'extras',
       document = CASE
           WHEN json_type(document, '$.extensions') IS NULL THEN document
           ELSE json_set(
               json_remove(document, '$.extensions'),
               '$.extras',
               json(document -> '$.extensions'))
       END,
       enforced = (SELECT json_group_array(
                       CASE
                           WHEN substr(pin.value, 1, 11) = 'extensions.'
                               THEN 'extras.' || substr(pin.value, 12)
                           WHEN pin.value = 'extensions' THEN 'extras'
                           ELSE pin.value
                       END)
                     FROM json_each(config_fragments.enforced) AS pin)
 WHERE fragment_name = 'extensions'
   AND NOT EXISTS (SELECT 1 FROM config_fragments AS taken
                    WHERE taken.org_id = config_fragments.org_id
                      AND taken.scope = config_fragments.scope
                      AND taken.scope_key = config_fragments.scope_key
                      AND taken.fragment_name = 'extras');

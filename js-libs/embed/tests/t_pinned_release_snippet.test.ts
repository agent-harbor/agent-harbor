/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M13** deliverables 3-5, the **site's** half: `latest` is banned for
 * production, the `<script>` tag must carry a well-formed `integrity`, and
 * self-hosting is supported.
 *
 * The authoritative refusal is the platform's, at client registration
 * (`t_sdk_release_manifest_enforced`). This is the same rule computed locally,
 * so a site's own build fails before a deploy rather than after one — and the
 * `latest` ban is probed on the **degrade axis**, because an exact comparison
 * against the lower-case literal would accept five of these six spellings.
 */

import { describe, expect, it } from 'vitest';

import {
  MAX_SDK_URL_LENGTH,
  SRI_ALGORITHMS,
  checkIntegrityAttribute,
  checkPinnedSdkUrl,
  isContentAddressed,
  isMutableSegment,
  isProductionAdmissible,
} from '../src/index.js';

const HASH = 'a'.repeat(64);
const PINNED = `https://static.agent-harbor.com/sdk/ah-embed.${HASH}.js`;
const INTEGRITY = `sha384-${'A'.repeat(64)}`;

describe('the pinned-release checks a site runs on itself', () => {
  it('accepts the generated integration snippet (positive control)', () => {
    expect(checkPinnedSdkUrl(PINNED, 'ah_immutable')).toEqual([]);
    expect(checkIntegrityAttribute(INTEGRITY)).toEqual([]);
    expect(
      isProductionAdmissible({
        sdkReleaseId: 'ah-embed@1.0.0',
        url: PINNED,
        integrity: INTEGRITY,
        hosting: 'ah_immutable',
      }),
    ).toBe(true);
  });

  it('bans `latest` in every segment, in every spelling', () => {
    for (const mutable of ['latest', 'LATEST', 'Latest', 'v-latest', 'latest-rc', '3-latest']) {
      expect(isMutableSegment(mutable), mutable).toBe(true);
      expect(
        checkPinnedSdkUrl(
          `https://static.agent-harbor.com/sdk/${mutable}/ah-embed.${HASH}.js`,
          'ah_immutable',
        ),
      ).toContainEqual({ kind: 'mutable_version_segment', segment: mutable });
    }
    // In the filename too, not only in a directory.
    expect(
      checkPinnedSdkUrl('https://static.agent-harbor.com/sdk/ah-embed.latest.js', 'ah_immutable'),
    ).toContainEqual({ kind: 'mutable_version_segment', segment: 'ah-embed.latest.js' });

    // NEGATIVE CONTROL for the degrade axis: segments that merely look adjacent
    // are fine, so the rule is containment of `latest` rather than a blanket
    // refusal of version-shaped segments — and a hex content hash, which cannot
    // contain `l`, `s` or `t`, is never caught.
    for (const immutable of ['v1', 'v1.2.3', 'release', 'lat', 'est', 'lastest', HASH]) {
      expect(isMutableSegment(immutable), immutable).toBe(false);
    }
  });

  it('refuses an unpinned URL', () => {
    expect(checkPinnedSdkUrl('http://static.agent-harbor.com/sdk/x.js', 'ah_immutable')).toEqual([
      { kind: 'not_https' },
    ]);
    expect(
      checkPinnedSdkUrl('https://static.agent-harbor.com/sdk/ah-embed.js', 'ah_immutable'),
    ).toContainEqual({ kind: 'not_content_addressed', path: '/sdk/ah-embed.js' });
    expect(checkPinnedSdkUrl('https://static.agent-harbor.com', 'ah_immutable')).toEqual([
      { kind: 'malformed_url' },
    ]);
    // A pathological URL costs O(1): the bound is checked before the segments
    // are split.
    const huge = `https://static.agent-harbor.com/${'a/'.repeat(MAX_SDK_URL_LENGTH)}x.js`;
    expect(checkPinnedSdkUrl(huge, 'ah_immutable')).toEqual([
      { kind: 'url_too_long', length: huge.length },
    ]);

    // A 31-hex segment is one character short of a 128-bit content hash.
    expect(isContentAddressed('/sdk/ah-embed.' + 'a'.repeat(31) + '.js')).toBe(false);
    expect(isContentAddressed('/sdk/ah-embed.' + 'a'.repeat(32) + '.js')).toBe(true);
  });

  it('supports self-hosting, and still bans `latest` there', () => {
    // The site's own URL shape is the site's; what pins the bytes is the
    // `integrity` attribute (spec line 3092).
    expect(checkPinnedSdkUrl('https://app.acme.example/vendor/ah-embed.js', 'self_hosted')).toEqual(
      [],
    );
    expect(
      checkPinnedSdkUrl('https://app.acme.example/vendor/latest/ah-embed.js', 'self_hosted'),
    ).toContainEqual({ kind: 'mutable_version_segment', segment: 'latest' });
    // ...and the same URL is refused for an AH-immutable pin, which is the one
    // variable that differs.
    expect(
      checkPinnedSdkUrl('https://app.acme.example/vendor/ah-embed.js', 'ah_immutable'),
    ).toContainEqual({ kind: 'not_content_addressed', path: '/vendor/ah-embed.js' });
  });

  it('the integrity algorithm is an exact allowlist', () => {
    expect(SRI_ALGORITHMS).toEqual(['sha256', 'sha384', 'sha512']);
    expect(checkIntegrityAttribute('')).toEqual([{ kind: 'missing' }]);
    expect(checkIntegrityAttribute('nodash')).toEqual([{ kind: 'malformed' }]);
    for (const weak of ['sha1', 'md5', 'SHA384', 'sha3841', 'sha38']) {
      expect(checkIntegrityAttribute(`${weak}-${'A'.repeat(44)}`), weak).toEqual([
        { kind: 'unsupported_algorithm', algorithm: weak },
      ]);
    }
    // All three listed algorithms really are accepted, so the allowlist is a
    // list rather than one value spelled long-hand.
    for (const algorithm of SRI_ALGORITHMS) {
      expect(checkIntegrityAttribute(`${algorithm}-${'A'.repeat(44)}`)).toEqual([]);
    }
    // Base64url is NOT SRI's encoding; `-` and `_` are refused.
    expect(checkIntegrityAttribute(`sha384-${'A'.repeat(43)}_`)).toEqual([{ kind: 'malformed' }]);
  });
});

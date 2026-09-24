/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The **site-side half** of the immutable release contract (TPWI M13
 * deliverables 3-5; spec lines 3084-3111).
 *
 * The platform enforces which release a production client may pin — that is
 * `third_party::sdk::release::admit_sdk_release` in the commercial repository,
 * and it is what refuses a `latest`-tagged or unpinned URL at registration. What
 * lives *here* is the same rule as the **site's** own check, because a site that
 * self-hosts (spec line 3092) has removed AH's live delivery from the loop
 * entirely and should not have to ask AH whether its own `<script>` tag is
 * pinned.
 *
 * Two functions, and both are deliberately synchronous and dependency-free so a
 * site can call them from its own build step:
 *
 * * {@link checkPinnedSdkUrl} — the URL is `https:`, carries no mutable version
 *   segment, and is content-addressed unless the site is self-hosting.
 * * {@link checkIntegrityAttribute} — the `integrity` value names an accepted
 *   algorithm and is well-formed.
 *
 * `docs/Embed-SDK-Self-Hosting.md` is the operator-facing companion.
 */

/** Where the site loads the bundle from. */
export type SdkHosting = 'ah_immutable' | 'self_hosted';

/** Why a pin is not an immutable release. */
export type PinDefect =
  | { readonly kind: 'not_https' }
  | { readonly kind: 'url_too_long'; readonly length: number }
  | { readonly kind: 'mutable_version_segment'; readonly segment: string }
  | { readonly kind: 'not_content_addressed'; readonly path: string }
  | { readonly kind: 'malformed_url' };

/** Why an `integrity` attribute does not pin anything. */
export type IntegrityDefect =
  | { readonly kind: 'missing' }
  | { readonly kind: 'malformed' }
  | { readonly kind: 'unsupported_algorithm'; readonly algorithm: string };

/**
 * The accepted subresource-integrity algorithms.
 *
 * An **allowlist**, matched exactly and case-sensitively, because SRI's
 * algorithm agility means the weakest accepted algorithm is what an attacker
 * gets to attack. `sha1` and `md5` are absent, which is the point of having a
 * list at all. The same list, and the same reasoning, as the platform's
 * `SRI_ALGORITHMS`.
 */
export const SRI_ALGORITHMS: readonly string[] = ['sha256', 'sha384', 'sha512'];

/** The longest SDK URL this checker will walk. */
export const MAX_SDK_URL_LENGTH = 2048;

/** The literal a mutable release URL is spelled with. */
export const MUTABLE_TAG = 'latest';

/**
 * Whether a path segment names a mutable release.
 *
 * ASCII-case-insensitive **containment**, not equality: `latest-rc`,
 * `v-latest`, `3-latest` and `LATEST` are all mutable directories. A hex content
 * hash cannot contain `l`, `s` or `t`, so the rule cannot reject a legitimate
 * hashed segment.
 */
export function isMutableSegment(segment: string): boolean {
  return segment.toLowerCase().includes(MUTABLE_TAG);
}

/** Whether a path carries a content hash of at least 128 bits. */
export function isContentAddressed(path: string): boolean {
  const file = path.split('/').pop() ?? '';
  return file.split('.').some(segment => segment.length >= 32 && /^[0-9a-fA-F]+$/.test(segment));
}

/**
 * Check the `src` a site's `<script>` tag carries.
 *
 * Returns every defect rather than the first, so a site fixing its integration
 * sees the whole list.
 */
export function checkPinnedSdkUrl(url: string, hosting: SdkHosting): PinDefect[] {
  // Bound first, so a pathological URL costs O(1) rather than O(segments).
  if (url.length > MAX_SDK_URL_LENGTH) {
    return [{ kind: 'url_too_long', length: url.length }];
  }
  if (!url.startsWith('https://')) return [{ kind: 'not_https' }];

  const afterScheme = url.slice('https://'.length);
  const slash = afterScheme.indexOf('/');
  if (slash < 0) return [{ kind: 'malformed_url' }];
  const path = afterScheme.slice(slash);

  const defects: PinDefect[] = [];
  // Every segment, not only the filename: a content-hashed file under a mutable
  // directory is still a mutable URL, and the next asset under it need carry no
  // hash at all.
  for (const segment of path.split('/')) {
    if (isMutableSegment(segment)) {
      defects.push({ kind: 'mutable_version_segment', segment });
    }
  }
  // A self-hosted URL's shape is the SITE's; what pins the bytes there is the
  // `integrity` attribute. AH's own URLs are content-addressed by construction,
  // so requiring it is what stops a pin naming an AH path that is not one of
  // ours.
  if (hosting === 'ah_immutable' && !isContentAddressed(path)) {
    defects.push({ kind: 'not_content_addressed', path });
  }
  return defects;
}

/** Check an `integrity` attribute value. */
export function checkIntegrityAttribute(integrity: string): IntegrityDefect[] {
  if (integrity.length === 0) return [{ kind: 'missing' }];
  const dash = integrity.indexOf('-');
  if (dash <= 0) return [{ kind: 'malformed' }];
  const algorithm = integrity.slice(0, dash);
  const encoded = integrity.slice(dash + 1);
  if (!SRI_ALGORITHMS.includes(algorithm)) {
    return [{ kind: 'unsupported_algorithm', algorithm }];
  }
  // Base64 with padding, which is SRI's encoding.
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(encoded)) return [{ kind: 'malformed' }];
  return [];
}

/** A release, as the generated integration snippet describes it. */
export interface SdkReleasePin {
  readonly sdkReleaseId: string;
  readonly url: string;
  readonly integrity: string;
  readonly hosting: SdkHosting;
}

/**
 * Whether a pin is admissible for **production**.
 *
 * The same answer the platform gives at registration, computed locally so a
 * site's own build can fail before a deploy rather than after one.
 */
export function isProductionAdmissible(pin: SdkReleasePin): boolean {
  return (
    checkPinnedSdkUrl(pin.url, pin.hosting).length === 0 &&
    checkIntegrityAttribute(pin.integrity).length === 0
  );
}

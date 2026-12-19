/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed's marks (activity-feed-gui.md §1.2): the model
 * mark (FST-6..9), an 18 px circle with the provider's glyph, and the person
 * mark (FST-10), the same circle with a human's initials. Both add no height
 * when a style floats them in the row's top-right corner (absolute, or a
 * fixed 18 px box on the first line).
 */

import { Match, Show, Switch, createContext, useContext, type JSX } from 'solid-js';

import { format, t } from '../../l10n';
import {
  modelTooltip,
  type FeedAuthor,
  type FeedModel,
} from '../../lib/activity-feed/feed-items.js';

/**
 * The model mark's two interchangeable variants (FST-7): `glyph`, the plain
 * geometric provider glyph (or monogram); `logo`, a neutral placeholder logo
 * slot (a filled roundel with the provider's initial — not brand artwork) in
 * the same 16 px box, ring, tooltip and size: zero layout difference.
 */
export type MarkVariant = 'glyph' | 'logo';

/** The variant every `ModelMark` below uses unless its `variant` prop says otherwise (the story's `markVariant`). */
export const MarkVariantContext = createContext<MarkVariant>('glyph');

/** The provider's initial for the logo slot. */
const PROVIDER_INITIAL: Record<FeedModel['provider'], string> = {
  anthropic: 'A',
  openai: 'O',
  google: 'G',
  xai: 'X',
  unknown: '',
};

/** The logo variant: a filled 14 px roundel with the provider's initial, inside the 16 px box. */
function LogoSlot(props: { model: FeedModel }) {
  const initial = () =>
    PROVIDER_INITIAL[props.model.provider] ||
    (props.model.friendly || props.model.id).charAt(0).toUpperCase();
  return (
    <span
      aria-hidden="true"
      data-testid="activity-model-logo-slot"
      style={{
        width: '14px',
        height: '14px',
        'border-radius': '9999px',
        background: 'var(--af-mark-glyph)',
        color: 'var(--surface-page)',
        display: 'inline-flex',
        'align-items': 'center',
        'justify-content': 'center',
        'font-size': '11px',
        'font-weight': '700',
        'line-height': '1',
      }}
    >
      {initial()}
    </span>
  );
}

/** The CSS variable of an author's colour (FST-2). */
export function authorColor(author: Pick<FeedAuthor, 'role' | 'operatorIndex'>): string {
  if (author.role === 'operator') return `var(--author-operator-${author.operatorIndex ?? 0})`;
  return `var(--author-${author.role})`;
}

/** An author's colour at `percent` % over transparent: tints (≤ 8 % behind text), rings, edges. */
export function authorTint(
  author: Pick<FeedAuthor, 'role' | 'operatorIndex'>,
  percent: number,
): string {
  return `color-mix(in oklch, ${authorColor(author)} ${percent}%, transparent)`;
}

/** The mark's box: 18 px, a 1 px ring, the glyph centred. */
const MARK_STYLE = (ring: string, fill = 'transparent'): JSX.CSSProperties => ({
  width: '18px',
  height: '18px',
  'min-width': '18px',
  'border-radius': '9999px',
  border: `1px solid ${ring}`,
  background: fill,
  display: 'inline-flex',
  'align-items': 'center',
  'justify-content': 'center',
  'box-sizing': 'border-box',
  'line-height': '1',
  'flex-shrink': '0',
});

/** A model's tier (FST-7, FEED-11/15): encoded in the mark's ring. */
export type ModelTier = 'large' | 'standard' | 'small';

/** The tier a model id names: small (Haiku, mini…), large (Opus, Fable, max, pro…), else standard. */
export function modelTier(id: string): ModelTier {
  const name = id.toLowerCase();
  if (/haiku|mini|nano|flash|lite|small/.test(name)) return 'small';
  if (/opus|fable|max|ultra|(^|[-_.\s/])pro($|[-_.\s])/.test(name)) return 'large';
  return 'standard';
}

/**
 * The ring of a tier, at the same 1 px width and 18 px box: solid
 * (standard), dashed (small), or solid with a second ring 1 px outside it,
 * drawn as a box-shadow so it adds no layout (large; the 1 px gap is the
 * page colour).
 */
function tierRing(tier: ModelTier, ring: string): JSX.CSSProperties {
  if (tier === 'small') return { 'border-style': 'dashed' };
  if (tier === 'large') {
    return { 'box-shadow': `0 0 0 1px var(--surface-page), 0 0 0 2px ${ring}` };
  }
  return {};
}

/** The provider glyphs (FST-7): plain geometric signifiers in a 16 px box, 1.5 px strokes. */
function ProviderGlyph(props: { model: FeedModel }) {
  const stroke = {
    stroke: 'currentColor',
    'stroke-width': '1.5',
    'stroke-linecap': 'round' as const,
    'stroke-linejoin': 'round' as const,
    fill: 'none',
  };
  return (
    <Switch
      fallback={
        <span
          aria-hidden="true"
          style={{ 'font-size': '11px', 'font-weight': '600', 'letter-spacing': '0' }}
        >
          {(props.model.friendly || props.model.id).charAt(0).toUpperCase()}
        </span>
      }
    >
      <Match when={props.model.provider === 'anthropic'}>
        {/* An eight-ray asterisk. */}
        <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true" {...stroke}>
          <path d="M8 2v12M2 8h12M3.76 3.76l8.48 8.48M12.24 3.76l-8.48 8.48" />
        </svg>
      </Match>
      <Match when={props.model.provider === 'openai'}>
        {/* A hexagon. */}
        <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true" {...stroke}>
          <path d="M8 1.75 13.4 4.88v6.24L8 14.25 2.6 11.12V4.88Z" />
        </svg>
      </Match>
      <Match when={props.model.provider === 'google'}>
        {/* A four-point star. */}
        <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true" {...stroke}>
          <path d="M8 1.5C8.6 5.6 10.4 7.4 14.5 8 10.4 8.6 8.6 10.4 8 14.5 7.4 10.4 5.6 8.6 1.5 8 5.6 7.4 7.4 5.6 8 1.5Z" />
        </svg>
      </Match>
      <Match when={props.model.provider === 'xai'}>
        {/* A diagonal cross. */}
        <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true" {...stroke}>
          <path d="M3 3l10 10M13 3 3 13" />
        </svg>
      </Match>
    </Switch>
  );
}

export interface ModelMarkProps {
  model: FeedModel;
  /** The row's author: the ring's colour (40 %) and the tooltip's sub-agent prefix. */
  author?: FeedAuthor;
  /** `glyph` or `logo` (FST-7); default: `MarkVariantContext` (itself `glyph` by default). */
  variant?: MarkVariant;
  class?: string;
  style?: JSX.CSSProperties;
}

/**
 * The model mark (FST-6): 18 px, the provider glyph in `--af-mark-glyph`,
 * a 1 px ring in the author colour at 40 %, its style the model's tier
 * (FST-7: double large, solid standard, dashed small). Tooltip (FST-8): the friendly
 * name, then the raw id ("Explore · Haiku 4.5" for a sub-agent); accessible
 * name: the friendly name.
 */
export function ModelMark(props: ModelMarkProps) {
  const author = () =>
    props.author ?? {
      role: 'agent' as const,
      name: format(t({ ctx: 'author name' })`Agent`),
      initials: 'A',
    };
  const contextVariant = useContext(MarkVariantContext);
  const variant = () => props.variant ?? contextVariant;
  const tier = () => modelTier(props.model.id);
  return (
    <span
      role="img"
      aria-label={props.model.friendly}
      title={modelTooltip({ author: author(), model: props.model })}
      data-testid="activity-model-mark"
      data-provider={props.model.provider}
      data-mark-variant={variant()}
      data-tier={tier()}
      class={props.class}
      style={{
        ...MARK_STYLE(authorTint(author(), 40)),
        ...tierRing(tier(), authorTint(author(), 40)),
        color: 'var(--af-mark-glyph)',
        ...props.style,
      }}
    >
      <Show when={variant() === 'logo'} fallback={<ProviderGlyph model={props.model} />}>
        <LogoSlot model={props.model} />
      </Show>
    </span>
  );
}

export interface PersonMarkProps {
  author: FeedAuthor;
  /** Show the name beside the mark ("You" for `self`, FST-10). */
  label?: boolean;
  class?: string;
  style?: JSX.CSSProperties;
}

/**
 * The person mark (FST-10, FST-B-42): the human's initials on a 14 % tint
 * of their colour, in their colour, in an 18 px tall rounded box as wide as
 * two initials need; "You" beside it for `self` when `label`.
 */
export function PersonMark(props: PersonMarkProps) {
  const color = () => authorColor(props.author);
  const mark = (
    <span
      role="img"
      aria-label={props.author.name}
      title={props.author.id ? `${props.author.name}\n${props.author.id}` : props.author.name}
      data-testid="activity-person-mark"
      data-author={props.author.role}
      class={props.label ? undefined : props.class}
      style={{
        ...MARK_STYLE(authorTint(props.author, 40), authorTint(props.author, 14)),
        // FST-B-42: a rounded box sized for two initials (11 px, FEED-66's
        // floor): at least square, 3 px of padding beside the letters, so
        // "ZM" or "WW" never touch the ring (a circle cannot hold them).
        width: 'auto',
        padding: '0 3px',
        'border-radius': '5px',
        color: color(),
        'font-size': '11px',
        'letter-spacing': '0',
        'font-weight': '600',
        ...(props.label ? {} : props.style),
      }}
    >
      {props.author.initials}
    </span>
  );
  return (
    <Show when={props.label} fallback={mark}>
      <span
        class={props.class}
        style={{
          display: 'inline-flex',
          'align-items': 'center',
          gap: '6px',
          ...props.style,
        }}
      >
        {mark}
        <span style={{ color: color(), 'font-size': '12px', 'font-weight': '600' }}>
          {props.author.name}
        </span>
      </span>
    </Show>
  );
}

/** The mark an item's author gets: a model mark for agents, a person mark for humans, none for system. */
export function AuthorMark(props: {
  author: FeedAuthor;
  model?: FeedModel | undefined;
  label?: boolean;
  class?: string;
  style?: JSX.CSSProperties;
}) {
  return (
    <Switch>
      <Match when={props.author.role === 'self' || props.author.role === 'operator'}>
        <PersonMark
          author={props.author}
          {...(props.label !== undefined ? { label: props.label } : {})}
          {...(props.class !== undefined ? { class: props.class } : {})}
          {...(props.style !== undefined ? { style: props.style } : {})}
        />
      </Match>
      <Match when={props.model}>
        {model => (
          <ModelMark
            model={model()}
            author={props.author}
            {...(props.class !== undefined ? { class: props.class } : {})}
            {...(props.style !== undefined ? { style: props.style } : {})}
          />
        )}
      </Match>
    </Switch>
  );
}

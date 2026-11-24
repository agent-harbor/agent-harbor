/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { JSX } from 'solid-js';
import { splitProps, Switch, Match, mergeProps } from 'solid-js';
import { Dynamic } from 'solid-js/web';

import { barIconButtonClass, barIconToneClass } from '../../task-details/bar-icon-button.js';
import { iconsSources, type IconVariant } from './iconsSources.js';

const wrapperSizes = {
  xs: 'w-3 h-3',
  sm: 'w-4 h-4',
  md: 'w-6 h-6',
  lg: 'w-8 h-8',
};
type WrapperSize = keyof typeof wrapperSizes;

// Every glyph in assets/icons is a square viewBox with no intrinsic
// width/height, so the box below is the glyph's size (12/14/16/20 px).
const sizes = {
  xs: 'size-3',
  sm: 'size-3.5',
  md: 'size-4',
  lg: 'size-5',
};
type Size = keyof typeof sizes;

// The glyph size that fits a wrapper when the caller gives only `wrapperSize`.
const glyphForWrapper: Record<WrapperSize, Size> = {
  xs: 'xs',
  sm: 'xs',
  md: 'md',
  lg: 'lg',
};

type IconBaseProps = {
  variant: IconVariant;
  class?: JSX.IntrinsicElements['svg']['class'];
  classList?: JSX.IntrinsicElements['svg']['classList'];
  size?: Size;
};

type IconSvgElementProps = JSX.IntrinsicElements['svg'];
type IconInnerSvgProps = Omit<IconSvgElementProps, 'class' | 'classList'>;

type IconStandaloneProps = IconBaseProps & {
  as?: undefined;
  wrapperSize?: never;
  wrapperClass?: never;
  wrapperClassList?: never;
  iconProps?: never;
} & IconSvgElementProps;

type IconWrapperBase<TTag extends keyof JSX.IntrinsicElements, TProps> = IconBaseProps & {
  as: TTag;
  wrapperSize?: WrapperSize;
  wrapperClass?: JSX.IntrinsicElements[TTag]['class'];
  wrapperClassList?: JSX.IntrinsicElements[TTag]['classList'];
  iconProps?: IconInnerSvgProps;
} & Omit<TProps, 'children' | 'class' | 'classList'>;

type IconDivWrapperProps = IconWrapperBase<'div', JSX.IntrinsicElements['div']>;
type IconButtonWrapperProps = IconWrapperBase<'button', JSX.IntrinsicElements['button']>;
type IconLinkWrapperProps = IconWrapperBase<'a', JSX.IntrinsicElements['a']>;

export type IconProps =
  | IconStandaloneProps
  | IconDivWrapperProps
  | IconButtonWrapperProps
  | IconLinkWrapperProps;

export const Icon = (props: IconProps) => {
  const mergedProps = mergeProps({ class: '', wrapperClass: '' }, props);
  const [local, others] = splitProps(mergedProps, [
    'variant',
    'class',
    'classList',
    'size',
    'as',
    'wrapperSize',
    'wrapperClass',
    'wrapperClassList',
    'iconProps',
  ]);

  const iconComponent = () => iconsSources[local.variant];
  const glyphSize = (): Size =>
    local.size ?? (local.wrapperSize ? glyphForWrapper[local.wrapperSize] : 'md');
  const iconClass = () => `block shrink-0 ${sizes[glyphSize()]} ${local.class}`;
  const wrapperClass = () =>
    `inline-flex shrink-0 items-center justify-center ${local.wrapperSize ? wrapperSizes[local.wrapperSize] : ''} ${local.wrapperClass}`;
  // An icon button is the app's one icon button (bar-icon-button.ts): 28 px
  // unless the caller sizes it, transparent at rest, hover fill, focus ring.
  const buttonClass = () =>
    local.wrapperSize
      ? `rounded-md ${barIconToneClass()} ${wrapperClass()}`
      : `${barIconButtonClass()} ${local.wrapperClass}`;

  return (
    <Switch>
      <Match when={!local.as}>
        <Dynamic
          component={iconComponent()}
          class={iconClass()}
          classList={local.classList}
          {...(others as IconSvgElementProps)}
        />
      </Match>

      <Match when={local.as === 'button'}>
        <button
          class={buttonClass()}
          classList={local.wrapperClassList}
          {...(others as IconButtonWrapperProps)}
        >
          <Dynamic
            component={iconComponent()}
            class={iconClass()}
            classList={local.classList}
            {...local.iconProps}
          />
        </button>
      </Match>

      <Match when={local.as === 'a'}>
        <a
          class={wrapperClass()}
          classList={local.wrapperClassList}
          {...(others as IconLinkWrapperProps)}
        >
          <Dynamic
            component={iconComponent()}
            class={iconClass()}
            classList={local.classList}
            {...local.iconProps}
          />
        </a>
      </Match>

      <Match when={local.as === 'div'}>
        <div
          class={wrapperClass()}
          classList={local.wrapperClassList}
          {...(others as IconDivWrapperProps)}
        >
          <Dynamic
            component={iconComponent()}
            class={iconClass()}
            classList={local.classList}
            {...local.iconProps}
          />
        </div>
      </Match>
    </Switch>
  );
};

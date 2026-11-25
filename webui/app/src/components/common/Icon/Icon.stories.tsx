/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Meta } from 'storybook-solidjs-vite';

import { Icon, type IconProps } from '@agent-harbor/webui-shared/components/common/Icon/Icon';
import { icon_variants } from '@agent-harbor/webui-shared/components/common/Icon/iconManifest';

export default {
  title: 'Components/Icon',
  component: Icon,
  args: {
    variant: 'plus',
    size: 'md',
  },
  argTypes: {
    variant: {
      control: 'select',
      options: icon_variants,
      description: 'The icon variant to display',
    },
    size: {
      control: 'select',
      options: ['xs', 'sm', 'md', 'lg'],
      description: 'The size of the icon',
    },
    as: {
      control: 'select',
      options: [undefined, 'button', 'div', 'a'],
      description: 'Render the icon as a wrapper element',
    },
    wrapperSize: {
      control: 'select',
      options: ['xs', 'sm', 'md', 'lg'],
      description: 'The size of the wrapper element (only applies when `as` is set)',
    },
    wrapperClass: {
      control: 'text',
      description: 'Additional CSS classes for the wrapper element',
    },
    class: {
      control: 'text',
      description: 'Additional CSS classes for the icon SVG element',
    },
    href: {
      control: 'text',
      description: 'Link URL (only applies when `as` is "a")',
    },
  },
} satisfies Meta<typeof Icon>;

export const Default = {};

export const AllVariants = {
  argTypes: {
    variant: {
      control: false,
    },
  },
  render: (args: IconProps) => (
    <div class="flex flex-wrap gap-4">
      {icon_variants.map(variant => (
        <div class="flex flex-col items-center gap-2">
          <Icon variant={variant} size={args.size!} />
          <span class="text-xs text-muted">{variant}</span>
        </div>
      ))}
    </div>
  ),
};

export const AllSizes = {
  render: (args: IconProps) => (
    <div class="flex items-end gap-4">
      <div class="flex flex-col items-center gap-2">
        <Icon variant={args.variant} size="xs" />
        <span class="text-xs text-muted">xs</span>
      </div>
      <div class="flex flex-col items-center gap-2">
        <Icon variant={args.variant} size="sm" />
        <span class="text-xs text-muted">sm</span>
      </div>
      <div class="flex flex-col items-center gap-2">
        <Icon variant={args.variant} size="md" />
        <span class="text-xs text-muted">md</span>
      </div>
      <div class="flex flex-col items-center gap-2">
        <Icon variant={args.variant} size="lg" />
        <span class="text-xs text-muted">lg</span>
      </div>
    </div>
  ),
};

export const AsButton = {
  args: {
    as: 'button',
    'aria-label': 'Add',
  },
};

export const AsDiv = {
  args: {
    variant: 'models',
    as: 'div',
    wrapperSize: 'md',
    wrapperClass: 'text-secondary',
  },
};

export const AsLink = {
  args: {
    variant: 'arrow-down',
    as: 'a',
    href: '/',
    wrapperSize: 'md',
  },
};

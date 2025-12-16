/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Meta } from 'storybook-solidjs-vite';
import { Icon } from './Icon';
import { icon_variants } from './iconManifest';

export default {
  title: 'Components/Icon',
  component: Icon,
} satisfies Meta<typeof Icon>;

// TODO: Fix colors and sizes after icons are ready

export const Default = () => <Icon variant="plus" size="md" />;

export const AllVariants = () => (
  <div class="flex flex-wrap gap-4">
    {icon_variants.map(variant => (
      <div class="flex flex-col items-center gap-2">
        <Icon variant={variant} size="md" />
        <span class="text-xs text-gray-600">{variant}</span>
      </div>
    ))}
  </div>
);

export const AllSizes = () => (
  <div class="flex items-end gap-4">
    <div class="flex flex-col items-center gap-2">
      <Icon variant="plus" size="xs" />
      <span class="text-xs text-gray-600">xs</span>
    </div>
    <div class="flex flex-col items-center gap-2">
      <Icon variant="plus" size="sm" />
      <span class="text-xs text-gray-600">sm</span>
    </div>
    <div class="flex flex-col items-center gap-2">
      <Icon variant="plus" size="md" />
      <span class="text-xs text-gray-600">md</span>
    </div>
    <div class="flex flex-col items-center gap-2">
      <Icon variant="plus" size="lg" />
      <span class="text-xs text-gray-600">lg</span>
    </div>
  </div>
);

export const AsButton = () => (
  <Icon variant="plus" as="button" wrapperSize="md" wrapperClass="bg-gray-200" />
);

export const AsDiv = () => (
  <Icon variant="models" as="div" wrapperSize="md" wrapperClass="bg-gray-100" />
);

export const AsLink = () => (
  <Icon variant="arrow-down" size="md" as="a" href="/" wrapperSize="md" />
);

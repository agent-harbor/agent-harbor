/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { JSX } from 'solid-js';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';

import { orgToMarkdown, prepareProse } from '../../../lib/org-to-markdown';

/** Org or Markdown prose, rendered (the plain view, and the renderers' prose sections). */
export function SpecProse(props: { source: string; org: boolean; testId?: string }): JSX.Element {
  const markdown = () => (props.org ? orgToMarkdown(props.source) : prepareProse(props.source));
  return (
    <Markdown
      source={markdown()}
      reflow
      class="[--content-prose-size:0.8125rem]"
      testId={props.testId ?? 'spec-prose'}
    />
  );
}

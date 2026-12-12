/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM traffic view over its view model. The `/traffic/{id}` page and the
 * task page's LLM view (TDP-AREQ24) both render it; the task page adds
 * the GUI and TUI links (LTV-AREQ7).
 */

import type { JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { LlmTrafficExchangeDetail } from '@agent-harbor/rest-client';

import { copyText, type CopyKind } from './traffic-copy';
import { LlmTrafficView } from './LlmTrafficView';
import type { LlmTrafficPageVM } from '~/viewmodel/llm-traffic-page-vm';

export interface LlmTrafficPanelProps {
  vm: LlmTrafficPageVM;
  /** The feed at a moment (the task page's GUI view). */
  onGui?: ((atMs: number) => void) | undefined;
  /** The terminal at a moment (the task page's TUI view). */
  onTui?: ((atMs: number) => void) | undefined;
  /** A link to an exchange, for Copy link. */
  linkTo?: ((exchangeId: string) => string) | undefined;
  utc?: boolean;
}

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === 'string') return error;
  return format(t`the server did not answer`);
}

export function LlmTrafficPanel(props: LlmTrafficPanelProps): JSX.Element {
  const vm = () => props.vm;
  const copy = (kind: CopyKind, detail: LlmTrafficExchangeDetail) => {
    const link =
      props.linkTo?.(detail.summary.id) ??
      (typeof location !== 'undefined' ? location.href : detail.summary.id);
    void navigator.clipboard?.writeText(copyText(kind, detail, link));
  };
  return (
    <LlmTrafficView
      sessionId={vm().sessionId()}
      list={vm().list()}
      loadError={vm().loadError()}
      onRetryLoad={() => vm().retryLoad()}
      qMatches={vm().qMatches()}
      query={vm().query()}
      onQuery={query => vm().setQuery(query)}
      selectedId={vm().selectedId()}
      onSelect={id => vm().select(id)}
      detail={vm().detail.error ? undefined : vm().detail.latest}
      detailLoading={vm().detail.loading}
      detailError={vm().detail.error ? errorText(vm().detail.error) : undefined}
      onRetryDetail={() => vm().retryDetail()}
      previous={vm().previous.error ? undefined : vm().previous.latest}
      compare={vm().compare.error ? undefined : vm().compare.latest}
      compareLoading={vm().compare.loading}
      comparePicked={vm().comparePicked()}
      onCompare={id => vm().setCompare(id)}
      live={vm().live()}
      follow={vm().follow()}
      onFollow={follow => vm().setFollow(follow)}
      newCount={vm().newCount()}
      harUrl={vm().harUrl()}
      jsonlUrl={vm().jsonlUrl()}
      onGui={props.onGui}
      onTui={props.onTui}
      onCopy={copy}
      {...(props.utc !== undefined ? { utc: props.utc } : {})}
    />
  );
}

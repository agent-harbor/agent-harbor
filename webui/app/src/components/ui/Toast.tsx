/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import { createSignal, onMount, onCleanup, For } from 'solid-js';
import { Effect } from 'effect';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { getLiveClock } from '@agent-harbor/webui-shared/services/clock';

export type ToastType = 'success' | 'error' | 'info' | 'warning';

export type ToastAction = {
  label: string;
  onClick: () => void;
  variant?: 'primary' | 'secondary' | 'danger';
};

export type Toast = {
  id: string;
  type: ToastType;
  message: string;
  duration?: number;
  actions?: ToastAction[];
};

type ToastItemProps = {
  toast: Toast;
  onRemove: (id: string) => void;
};

const ToastItem = (props: ToastItemProps) => {
  const [isVisible, setIsVisible] = createSignal(true);

  onMount(() => {
    const clock = getLiveClock();
    const duration = props.toast.duration ?? 5000;
    const timer = Effect.runSync(
      clock.setTimeout(() => {
        setIsVisible(false);
        Effect.runSync(clock.setTimeout(() => props.onRemove(props.toast.id), 300));
      }, duration),
    );

    onCleanup(() => {
      Effect.runSync(clock.clearTimeout(timer));
    });
  });

  const getToastStyles = (type: ToastType) => {
    const baseStyles = 'flex items-center p-4 mb-4 text-sm rounded-lg transition-all duration-slow';

    switch (type) {
      case 'success':
        return `${baseStyles} bg-status-success-bg text-status-success-text border border-status-success/50`;
      case 'error':
        return `${baseStyles} bg-status-error-bg text-status-error-text border border-status-error/50`;
      case 'warning':
        return `${baseStyles} bg-status-waiting-bg text-status-waiting-text border border-status-waiting/50`;
      case 'info':
      default:
        return `${baseStyles} bg-brand-light text-brand border border-bdr-active`;
    }
  };

  const getIcon = (type: ToastType) => {
    switch (type) {
      case 'success':
        return '✓';
      case 'error':
        return '✕';
      case 'warning':
        return '⚠';
      case 'info':
      default:
        return 'ℹ';
    }
  };

  return (
    <div
      data-toast
      class={`
        ${getToastStyles(props.toast.type)}
        ${isVisible() ? 'translate-x-0 opacity-100' : `translate-x-full rtl:-translate-x-full opacity-0`}
      `}
      role="alert"
      aria-live="assertive"
    >
      <div class="me-3 flex-shrink-0">
        <span class="text-lg" aria-hidden="true">
          {getIcon(props.toast.type)}
        </span>
      </div>
      <div class="flex-1 font-medium">{props.toast.message}</div>
      <div class="ms-3 flex items-center space-x-2">
        <For each={props.toast.actions}>
          {action => {
            const variant = action.variant ?? 'primary';
            const baseClasses = 'btn btn-sm';
            const variantClasses: Record<typeof variant, string> = {
              danger: 'btn-danger',
              secondary: 'btn-secondary',
              primary: 'btn-primary',
            };

            return (
              <button
                onClick={() => {
                  action.onClick();
                  props.onRemove(props.toast.id);
                }}
                class={`
                  ${baseClasses}
                  ${variantClasses[variant]}
                `}
              >
                {action.label}
              </button>
            );
          }}
        </For>
        <button
          onClick={() => props.onRemove(props.toast.id)}
          class={`
            flex-shrink-0 rounded p-1 text-current transition-opacity
            hover:opacity-75
            focus-ring
            focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
          `}
          aria-label={format(t`Dismiss notification`)}
        >
          <span class="text-lg" aria-hidden="true">
            ×
          </span>
        </button>
      </div>
    </div>
  );
};

type ToastContainerProps = {
  toasts: Toast[];
  onRemove: (id: string) => void;
};

export const ToastContainer = (props: ToastContainerProps) => {
  return (
    <div
      class="fixed top-4 end-4 z-50 max-w-sm"
      role="region"
      aria-label={format(t`Notifications`)}
    >
      <For each={props.toasts}>
        {toast => <ToastItem toast={toast} onRemove={props.onRemove} />}
      </For>
    </div>
  );
};

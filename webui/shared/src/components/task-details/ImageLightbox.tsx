/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A full-screen view of a set of images (the operator, 2026-11-19: mockups
 * and screenshots of a feedback request "can be viewed full screen"): the
 * image as large as the window allows, its caption and its place in the set.
 * Escape, the close button or a click on the backdrop closes it; the arrow
 * keys and the ‹ › buttons move between the images, wrapping. A pure view.
 */

import { Show, onCleanup, onMount, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

export interface LightboxImage {
  src: string;
  caption?: string | undefined;
}

export interface ImageLightboxProps {
  images: readonly LightboxImage[];
  /** The image shown. */
  index: number;
  onIndex: (index: number) => void;
  onClose: () => void;
}

export function ImageLightbox(props: ImageLightboxProps): JSX.Element {
  const count = () => props.images.length;
  const current = () => props.images[props.index];
  const step = (delta: number) => {
    if (count() < 2) return;
    props.onIndex((props.index + delta + count()) % count());
  };
  let closeButton: HTMLButtonElement | undefined;
  onMount(() => {
    const previous = document.activeElement as HTMLElement | null;
    closeButton?.focus();
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        props.onClose();
      } else if (event.key === 'ArrowRight') {
        event.preventDefault();
        step(1);
      } else if (event.key === 'ArrowLeft') {
        event.preventDefault();
        step(-1);
      }
    };
    // Capture: the lightbox answers before the page's own Escape (a widened
    // sidebar's narrowing) and arrow keys.
    document.addEventListener('keydown', onKey, true);
    onCleanup(() => {
      document.removeEventListener('keydown', onKey, true);
      previous?.focus?.();
    });
  });
  const navButton =
    'absolute top-1/2 -translate-y-1/2 flex h-10 w-10 cursor-pointer items-center justify-center rounded-full bg-black/50 text-2xl text-white transition-colors hover:bg-black/70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400';
  return (
    <Portal>
      <div
        class="fixed inset-0 z-[70] flex flex-col items-center justify-center bg-black/85 px-16 py-6"
        role="dialog"
        aria-modal="true"
        aria-label="Image viewer"
        data-testid="image-lightbox"
        onClick={event => {
          if (event.target === event.currentTarget) props.onClose();
        }}
      >
        <Show when={current()}>
          {image => (
            <figure class="m-0 flex h-full w-full flex-col items-center gap-2">
              {/* As large as the window allows, small pictures scaled up too. */}
              <img
                src={image().src}
                alt={image().caption ?? ''}
                class="min-h-0 w-full flex-1 object-contain drop-shadow-2xl"
                data-testid="image-lightbox-image"
              />
              <figcaption class="text-center text-sm text-gray-200">
                <Show when={image().caption}>{caption => <span>{caption()} · </span>}</Show>
                <span class="text-gray-400" data-testid="image-lightbox-position">
                  {props.index + 1} / {count()}
                </span>
              </figcaption>
            </figure>
          )}
        </Show>
        <Show when={count() > 1}>
          <button
            type="button"
            class={`${navButton} left-4`}
            aria-label="Previous image"
            data-testid="image-lightbox-prev"
            onClick={() => step(-1)}
          >
            ‹
          </button>
          <button
            type="button"
            class={`${navButton} right-4`}
            aria-label="Next image"
            data-testid="image-lightbox-next"
            onClick={() => step(1)}
          >
            ›
          </button>
        </Show>
        <button
          ref={closeButton}
          type="button"
          class="absolute right-4 top-4 flex h-9 w-9 cursor-pointer items-center justify-center rounded-full bg-black/50 text-lg text-white hover:bg-black/70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
          aria-label="Close the image viewer"
          data-testid="image-lightbox-close"
          onClick={() => props.onClose()}
        >
          ✕
        </button>
      </div>
    </Portal>
  );
}

export default ImageLightbox;

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Hook to detect when the HeroCard scrolls out of view and should dock.
 * Uses IntersectionObserver for efficient scroll detection.
 */

import { createSignal, onCleanup } from 'solid-js';

export function useHeroCardDocking() {
  const [isDocked, setIsDocked] = createSignal(false);
  let heroRef: HTMLDivElement | undefined;
  let observer: IntersectionObserver | undefined;

  const registerHeroRef = (el: HTMLDivElement) => {
    heroRef = el;
    setupObserver();
  };

  const setupObserver = () => {
    if (!heroRef || typeof IntersectionObserver === 'undefined') return;

    observer = new IntersectionObserver(
      ([entry]) => {
        if (entry) {
          // Dock when hero is not visible (scrolled out of view)
          setIsDocked(!entry.isIntersecting);
        }
      },
      { threshold: 0.1 },
    );

    observer.observe(heroRef);
  };

  const undock = () => {
    setIsDocked(false);
    // Scroll the hero card back into view
    heroRef?.scrollIntoView({ behavior: 'smooth', block: 'center' });
  };

  onCleanup(() => {
    observer?.disconnect();
  });

  return { isDocked, registerHeroRef, undock };
}

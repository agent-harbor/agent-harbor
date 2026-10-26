/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import * as React from 'react';
import Icon from '../ui/Icon';
import { capabilities } from './capabilities-data';

const VH_PER_PANEL = 30;
const MOBILE_CARD_REVEAL_OFFSET_PX = 56;
const MOBILE_CARD_REVEAL_START = 0.92;
const MOBILE_CARD_REVEAL_END = 0.24;

type LayoutMode = 'responsive' | 'mobile' | 'desktop';

interface CapabilitiesProps {
  layoutMode?: LayoutMode;
}

function MobileCapabilityReveal({ index, children }: React.PropsWithChildren<{ index: number }>) {
  const cardRef = React.useRef<HTMLDivElement>(null);
  const [progress, setProgress] = React.useState(0);

  React.useEffect(() => {
    if (typeof window === 'undefined') return;

    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
      setProgress(1);
      return;
    }

    let frameId = 0;

    const updateProgress = () => {
      frameId = 0;

      const card = cardRef.current;
      if (!card) return;

      const rect = card.getBoundingClientRect();
      const viewportHeight = window.innerHeight || 1;
      const start = viewportHeight * MOBILE_CARD_REVEAL_START;
      const end = viewportHeight * MOBILE_CARD_REVEAL_END;
      const nextProgress = Math.max(0, Math.min(1, (start - rect.top) / (start - end)));

      setProgress(current => (Math.abs(current - nextProgress) < 0.01 ? current : nextProgress));
    };

    const scheduleUpdate = () => {
      if (frameId !== 0) return;
      frameId = window.requestAnimationFrame(updateProgress);
    };

    scheduleUpdate();
    window.addEventListener('scroll', scheduleUpdate, { passive: true });
    window.addEventListener('resize', scheduleUpdate);

    return () => {
      if (frameId !== 0) window.cancelAnimationFrame(frameId);
      window.removeEventListener('scroll', scheduleUpdate);
      window.removeEventListener('resize', scheduleUpdate);
    };
  }, []);

  const opacity = progress;
  const translateY = (1 - progress) * (MOBILE_CARD_REVEAL_OFFSET_PX + index * 6);
  const scale = 0.965 + progress * 0.035;
  const revealState = progress <= 0.01 ? 'hidden' : progress >= 0.99 ? 'settled' : 'revealing';

  return (
    <div
      ref={cardRef}
      data-capability-reveal={revealState}
      className="will-change-[opacity,transform]"
      style={{
        opacity,
        transform: `translate3d(0, ${translateY}px, 0) scale(${scale})`,
      }}
    >
      {children}
    </div>
  );
}

function CapabilityCard({
  label,
  title,
  description,
  checks,
  image,
  imageAlt,
  badge,
}: (typeof capabilities)[number]) {
  return (
    <article className="bg-surface-container-low rounded-xl border-l-4 border-primary px-6 py-7 sm:px-8 sm:py-8 lg:px-7 lg:py-7 xl:px-8 xl:py-8 shadow-2xl">
      <div className="grid grid-cols-1 xl:grid-cols-12 gap-6 xl:gap-8 items-center">
        <div className="xl:col-span-5">
          <div className="text-primary font-label text-xs tracking-[0.24em] uppercase mb-3">
            {label}
          </div>
          <h3 className="font-headline text-2xl sm:text-3xl lg:text-2xl xl:text-[2rem] font-bold leading-tight mb-4">
            {title}
          </h3>
          <p className="text-on-surface-variant text-base leading-relaxed mb-6">{description}</p>
          <ul className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-1 gap-3">
            {checks.map(check => (
              <li key={check} className="flex items-center gap-2.5 text-on-surface">
                <Icon name="check_circle" className="w-4 h-4 text-primary shrink-0" />
                <span className="font-body text-sm">{check}</span>
              </li>
            ))}
          </ul>
        </div>

        <div className="xl:col-span-7">
          <div className="rounded-xl border border-outline-variant/35 bg-[#05080f] overflow-hidden shadow-[0_20px_50px_-15px_rgba(0,0,0,0.85)]">
            <div className="flex items-center justify-between px-3.5 py-2 bg-[#0c1220] border-b border-outline-variant/20">
              <div className="flex items-center gap-1.5">
                <span className="w-2.5 h-2.5 rounded-full bg-[#ff5f56]/75" />
                <span className="w-2.5 h-2.5 rounded-full bg-[#ffbd2e]/75" />
                <span className="w-2.5 h-2.5 rounded-full bg-[#27c93f]/75" />
              </div>
              <span className="font-mono text-[11px] text-primary/90">{badge}</span>
            </div>
            <img
              src={image}
              alt={imageAlt}
              className="w-full h-auto block object-cover"
              loading="lazy"
            />
          </div>
        </div>
      </div>
    </article>
  );
}

function MobileCapabilities() {
  return (
    <section
      className="lg:hidden max-w-7xl mx-auto px-6 pt-20 pb-14"
      data-capabilities-layout="mobile"
      data-no-matrix-hover
    >
      <h2 className="font-headline text-3xl font-bold mb-8">Capabilities</h2>
      <div className="space-y-5">
        {capabilities.map((capability, index) => (
          <MobileCapabilityReveal key={capability.title} index={index}>
            <CapabilityCard {...capability} />
          </MobileCapabilityReveal>
        ))}
      </div>
    </section>
  );
}

function DesktopCapabilities({
  sectionRef,
  activeIndex,
  onPanelClick,
}: {
  sectionRef: React.RefObject<HTMLDivElement | null>;
  activeIndex: number;
  onPanelClick: (index: number) => void;
}) {
  const active = capabilities[activeIndex];

  return (
    <section
      ref={sectionRef}
      style={{ height: `${capabilities.length * VH_PER_PANEL}vh` }}
      className="relative hidden lg:block"
      data-capabilities-layout="desktop"
    >
      <div className="sticky top-0 flex h-[60vh] items-start pt-[15vh]">
        <div
          className="max-w-7xl mx-auto px-8 w-full grid grid-cols-1 md:grid-cols-12 gap-10 xl:gap-12"
          data-no-matrix-hover
        >
          <div className="md:col-span-3">
            <h2 className="font-headline text-2xl xl:text-3xl font-bold mb-6 xl:mb-8">
              Capabilities
            </h2>
            <ul className="space-y-5 xl:space-y-6 font-label">
              {capabilities.map((cap, i) => (
                <li
                  key={cap.title}
                  onClick={() => onPanelClick(i)}
                  className={`flex items-center gap-4 transition-colors cursor-pointer ${
                    i === activeIndex
                      ? 'text-primary'
                      : 'text-on-surface-variant hover:text-on-surface'
                  }`}
                >
                  <div
                    className={`w-1 h-8 transition-colors shrink-0 ${
                      i === activeIndex ? 'bg-primary' : 'bg-outline-variant/20'
                    }`}
                  />
                  <span className={`text-base xl:text-lg ${i === activeIndex ? 'font-bold' : ''}`}>
                    {cap.label}
                  </span>
                </li>
              ))}
            </ul>
          </div>

          <div className="md:col-span-9 flex items-start">
            <div key={activeIndex} className="w-full animate-fade-in">
              <CapabilityCard {...active} />
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}

export default function Capabilities({ layoutMode = 'responsive' }: CapabilitiesProps) {
  const sectionRef = React.useRef<HTMLDivElement>(null);
  const [activeIndex, setActiveIndex] = React.useState(0);
  const scrollLockRef = React.useRef(false);
  const showMobile = layoutMode !== 'desktop';
  const showDesktop = layoutMode !== 'mobile';

  React.useEffect(() => {
    if (!showDesktop) return;

    const section = sectionRef.current;
    if (!section) return;

    const handleScroll = () => {
      if (scrollLockRef.current) return;

      const rect = section.getBoundingClientRect();
      const sectionHeight = section.offsetHeight;
      const viewportHeight = window.innerHeight;
      const scrolled = -rect.top;
      const scrollableRange = sectionHeight - viewportHeight;

      if (scrollableRange <= 0) return;

      const progress = Math.max(0, Math.min(1, scrolled / scrollableRange));
      const index = Math.min(capabilities.length - 1, Math.floor(progress * capabilities.length));
      setActiveIndex(index);
    };

    window.addEventListener('scroll', handleScroll, { passive: true });
    handleScroll();
    return () => window.removeEventListener('scroll', handleScroll);
  }, [showDesktop]);

  const scrollToPanel = React.useCallback(
    (index: number) => {
      if (!showDesktop) return;

      const section = sectionRef.current;
      if (!section) return;

      // Immediately show the target panel, suppress scroll handler during animation
      setActiveIndex(index);
      scrollLockRef.current = true;

      const sectionTop = section.offsetTop;
      const sectionHeight = section.offsetHeight;
      const viewportHeight = window.innerHeight;
      const scrollableRange = sectionHeight - viewportHeight;

      const targetScroll = sectionTop + (index / capabilities.length) * scrollableRange;
      window.scrollTo({ top: targetScroll, behavior: 'smooth' });

      // Re-enable scroll handler after animation settles
      setTimeout(() => {
        scrollLockRef.current = false;
      }, 600);
    },
    [showDesktop],
  );

  return (
    <div id="capabilities" className="relative">
      {showMobile ? <MobileCapabilities /> : null}
      {showDesktop ? (
        <DesktopCapabilities
          sectionRef={sectionRef}
          activeIndex={activeIndex}
          onPanelClick={scrollToPanel}
        />
      ) : null}
    </div>
  );
}

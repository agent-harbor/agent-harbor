/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import * as React from 'react';
import InstallCommand from '../ui/InstallCommand';
import { docsUrl, linuxPortableUrl, macosDmgUrl } from '../../lib/constants';

interface ShowcaseSlide {
  id: string;
  label: string;
  badge: string;
  caption: string;
  image: string;
  video?: string;
}

const SHOWCASE_SLIDES: ShowcaseSlide[] = [
  {
    id: 'dashboard',
    label: 'Executive Fleet Overview',
    badge: '8 Active Agents · 4 Departments',
    caption:
      'Brief your executive Manager Agent once — monitor hundreds of concurrent agents executing across Engineering, Marketing, Finance, and Legal.',
    image: '/showcase/webui-dashboard.png',
  },
  {
    id: 'review',
    label: 'Multi-Agent Review & Diffs',
    badge: '4 LIVE · 18 Review Lenses',
    caption:
      'Adversarial multi-vendor review (Claude Opus, Codex, Gemini) with live Unified Diff inspection, integrated terminal, and Manager intervention.',
    image: '/showcase/webui-manager.png',
  },
  {
    id: 'branching',
    label: 'Time-Travel & CoW Forking',
    badge: '<10ms Copy-on-Write Clone',
    caption:
      'Hover any step in an agent timeline to fork the entire filesystem state in <10ms on APFS, Btrfs, ZFS, or ReFS without duplicating disk blocks.',
    image: '/showcase/webui-branch-here.png',
  },
  {
    id: 'orchestration',
    label: 'Full Orchestration & TUI',
    badge: 'WebUI + Native Terminal TUI',
    caption:
      'Switch seamlessly between the full WebUI control plane and the native terminal TUI (`ah tui` or `ah <agent>`) attached to the same live session.',
    image: '/showcase/webui-orchestration.png',
    video: '/demo-web.mp4',
  },
];

export default function Hero() {
  const [activeTab, setActiveTab] = React.useState<string>(SHOWCASE_SLIDES[0].id);
  const videoRef = React.useRef<HTMLVideoElement>(null);
  const currentSlide = SHOWCASE_SLIDES.find(slide => slide.id === activeTab) ?? SHOWCASE_SLIDES[0];

  React.useEffect(() => {
    const video = videoRef.current;
    if (!video) return;

    const observer = new IntersectionObserver(
      ([entry]) => {
        if (entry.isIntersecting) {
          video.play();
        } else {
          video.pause();
        }
      },
      { threshold: 0.1 },
    );

    observer.observe(video);
    return () => observer.disconnect();
  }, [activeTab]);

  return (
    <section className="pt-28 pb-12 px-6 sm:px-8 max-w-7xl mx-auto flex flex-col items-center text-center">
      <h1
        className="font-headline text-3xl sm:text-4xl lg:text-[3.25rem] font-bold tracking-tight mb-5 text-on-surface max-w-4xl leading-[1.16] text-balance"
        data-no-matrix-hover
      >
        <span>Efficiently manage hundreds of concurrent agents on tasks across </span>
        <span className="text-primary">development, marketing, finance and legal.</span>
      </h1>

      <p
        className="font-body text-xl sm:text-2xl text-on-surface-variant max-w-3xl mb-10 leading-relaxed text-balance"
        data-no-matrix-hover
      >
        A one stop solution for building fully agentic companies.
      </p>

      <div className="flex w-full flex-col items-center gap-5 mb-14">
        <InstallCommand />
        {/* Platform wording tracks what actually ships (PKG-AREQ4): the shell
            installer detects Linux and macOS, macOS builds are Apple Silicon
            only, and every link below is readable without an account. */}
        <div className="flex flex-wrap items-center justify-center gap-x-8 gap-y-3">
          <span className="font-label text-xs uppercase tracking-widest text-on-surface-variant">
            Linux x86_64 and macOS (Apple Silicon only)
          </span>
          <a
            href={macosDmgUrl}
            className="font-label text-sm font-bold text-primary hover:underline"
          >
            Download for macOS (Apple Silicon) →
          </a>
          <a
            href={linuxPortableUrl}
            className="font-label text-sm font-bold text-primary hover:underline"
          >
            Download for Linux (x86_64) →
          </a>
          <a
            href={docsUrl}
            className="font-label text-sm font-medium text-on-surface-variant hover:text-primary transition-colors duration-300"
          >
            Read the docs
          </a>
        </div>
      </div>

      {/* Interactive WebUI & Terminal Showcase */}
      <div className="relative w-full max-w-6xl" data-no-matrix-hover>
        {/* Ambient cyan radial glow behind the product frame */}
        <div
          aria-hidden="true"
          className="pointer-events-none absolute -inset-x-6 -top-8 bottom-8 -z-10 rounded-3xl bg-gradient-to-b from-primary/15 via-primary/5 to-transparent blur-3xl"
        />

        {/* Interactive surface selector tabs */}
        <div
          role="tablist"
          aria-label="Agent Harbor control plane views"
          className="flex flex-wrap items-center justify-center gap-2 mb-4"
        >
          {SHOWCASE_SLIDES.map(slide => {
            const isSelected = slide.id === currentSlide.id;
            return (
              <button
                key={slide.id}
                role="tab"
                type="button"
                aria-selected={isSelected}
                onClick={() => setActiveTab(slide.id)}
                className={`px-4 py-2 rounded-lg font-label text-xs sm:text-sm transition-all cursor-pointer border ${
                  isSelected
                    ? 'bg-primary/15 border-primary text-primary font-bold shadow-[0_0_20px_-4px_rgba(0,218,243,0.45)]'
                    : 'bg-surface-container-low/80 border-outline-variant/30 text-on-surface-variant hover:text-on-surface hover:border-outline-variant/60'
                }`}
              >
                {slide.label}
              </button>
            );
          })}
        </div>

        {/* Browser / Control Plane Window Chrome */}
        <div className="rounded-2xl border border-outline-variant/40 bg-[#05080f] shadow-[0_30px_90px_-20px_rgba(0,0,0,0.95)] overflow-hidden">
          <div className="flex items-center justify-between px-4 py-3 bg-[#0c1220] border-b border-outline-variant/25">
            <div className="flex items-center gap-2">
              <span className="w-3 h-3 rounded-full bg-[#ff5f56]/80" />
              <span className="w-3 h-3 rounded-full bg-[#ffbd2e]/80" />
              <span className="w-3 h-3 rounded-full bg-[#27c93f]/80" />
              <span className="ml-3 font-mono text-xs text-on-surface-variant/80 hidden sm:inline">
                agent-harbor.com — {currentSlide.label}
              </span>
            </div>
            <div className="inline-flex items-center gap-2 px-2.5 py-0.5 rounded-full bg-primary/10 border border-primary/30">
              <span className="w-1.5 h-1.5 rounded-full bg-emerald-400 animate-pulse" />
              <span className="font-label text-[11px] text-primary font-semibold tracking-wide">
                {currentSlide.badge}
              </span>
            </div>
          </div>

          <div className="relative bg-[#05070b]">
            <img
              src={currentSlide.image}
              alt={currentSlide.caption}
              className="w-full h-auto block select-none"
              loading="eager"
            />

            {currentSlide.video ? (
              <div className="border-t border-outline-variant/30 bg-[#070b12] p-4 sm:p-6">
                <div className="text-left font-label text-xs uppercase tracking-widest text-primary mb-3">
                  Live Terminal TUI (`ah tui`)
                </div>
                <video
                  ref={videoRef}
                  loop
                  muted
                  playsInline
                  preload="none"
                  className="w-full max-w-4xl mx-auto rounded-lg border border-outline-variant/30 shadow-xl block"
                  src={currentSlide.video}
                />
              </div>
            ) : null}
          </div>

          <div className="px-6 py-3.5 bg-[#0a101d] border-t border-outline-variant/20 text-left flex flex-col sm:flex-row sm:items-center sm:justify-between gap-2">
            <p className="font-body text-xs sm:text-sm text-on-surface-variant">
              {currentSlide.caption}
            </p>
            <span className="font-mono text-[11px] text-primary/80 shrink-0">
              ah tui · WebUI · Telegram · Slack
            </span>
          </div>
        </div>
      </div>
    </section>
  );
}

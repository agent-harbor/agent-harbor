/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useRef } from 'react';

export default function Hero() {
  const videoRef = useRef<HTMLVideoElement>(null);

  useEffect(() => {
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
  }, []);

  return (
    <section className="pt-24 pb-0 px-8 max-w-7xl mx-auto flex flex-col items-center text-center">
      <div className="inline-block px-4 py-1.5 mb-6 border border-outline-variant/40 rounded-full bg-surface-container-low">
        <span className="font-label text-xs tracking-widest uppercase text-on-surface-variant">
          Long horizon agent orchestration layer
        </span>
      </div>

      <h1 className="font-headline text-5xl md:text-7xl font-bold tracking-tight mb-8 text-on-surface max-w-4xl">
        Deploy Fleets of <span className="text-primary">Agents</span>
      </h1>

      <p className="font-body text-xl text-on-surface-variant max-w-2xl mb-8" data-no-matrix-hover>
        Deploy, observe, and debug complex engineering workflows in sandboxed environments 10x more
        performant than git worktrees.
      </p>

      <video
        ref={videoRef}
        loop
        muted
        playsInline
        preload="none"
        className="w-full max-w-3xl rounded-xl shadow-2xl block"
        src="/demo-web.mp4"
      />
    </section>
  );
}

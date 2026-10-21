/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useRef } from 'react';
import InstallCommand from '../ui/InstallCommand';
import { docsUrl, releasesUrl } from '../../lib/constants';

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
          The Control Plane for Agentic Organisations
        </span>
      </div>

      <h1 className="font-headline text-5xl md:text-7xl font-bold tracking-tight mb-6 text-on-surface max-w-4xl">
        Deploy Fleets of <span className="text-primary">Agents</span>
      </h1>

      <p
        className="font-body text-xl md:text-2xl text-on-surface-variant max-w-3xl mb-6 leading-relaxed"
        data-no-matrix-hover
      >
        Efficiently manage hundreds of concurrent agents on tasks across development, marketing,
        finance and legal. A one stop solution for building fully agentic companies.
      </p>

      <p
        className="font-body text-sm md:text-base text-on-surface-variant/80 max-w-2xl mb-8"
        data-no-matrix-hover
      >
        Brief an executive Manager Agent or prefix any CLI agent with{' '}
        <code className="font-mono text-primary">ah</code> — backed by copy-on-write filesystem
        sandboxes, self-healing anti-halting supervision, and fleet orchestration across macOS,
        Linux, Windows, and your cloud.
      </p>

      <div className="flex w-full flex-col items-center gap-5 mb-12">
        <InstallCommand />
        {/* Platform wording tracks what actually ships: the shell installer
            detects Linux and macOS, while the release page carries the Windows
            installer and the distro packages. */}
        <div className="flex flex-wrap items-center justify-center gap-x-8 gap-y-3">
          <span className="font-label text-xs uppercase tracking-widest text-on-surface-variant">
            Linux and macOS
          </span>
          <a
            href={releasesUrl}
            className="font-label text-sm font-bold text-primary hover:underline"
          >
            Windows installer and distro packages →
          </a>
          <a
            href={docsUrl}
            className="font-label text-sm font-medium text-on-surface-variant hover:text-primary transition-colors duration-300"
          >
            Read the docs
          </a>
        </div>
      </div>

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

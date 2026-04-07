/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useState, useRef, useEffect } from 'react';

type Phase = 'idle' | 'sent' | 'spawning' | 'result';

const USER_MESSAGE =
  'Find and fix bugs in the latest release on MacOS and Windows. Spawn agents in copy on write sandbox locally';

export default function Workflow() {
  const [phase, setPhase] = useState<Phase>('idle');
  const chatBodyRef = useRef<HTMLDivElement>(null);

  const scrollToBottom = () => {
    const el = chatBodyRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  };

  useEffect(scrollToBottom, [phase]);

  const handleSend = () => {
    if (phase !== 'idle') return;
    setPhase('sent');
    setTimeout(() => setPhase('spawning'), 600);
    setTimeout(() => setPhase('result'), 1800);
  };

  return (
    <section className="max-w-7xl mx-auto px-8 py-40" data-no-matrix-hover>
      <div className="text-center mb-24" data-no-matrix-hover>
        <h2 className="font-headline text-4xl md:text-5xl font-bold mb-4">Command &amp; Control</h2>
        <p className="text-on-surface-variant max-w-xl mx-auto">
          Interact with your agents via your favorite channels. Monitor their findings in the Harbor
          dashboard.
        </p>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-2 gap-20 items-center">
        {/* Mobile Phone UI */}
        <div className="relative mx-auto lg:mx-0">
          <div className="w-[300px] h-[600px] bg-black rounded-[3rem] border-[8px] border-surface-container-high shadow-2xl relative overflow-hidden">
            {/* Screen Header */}
            <div className="bg-surface-container py-6 px-4 flex items-center gap-3 border-b border-outline-variant/10">
              <div className="w-8 h-8 rounded-full bg-primary/20 flex items-center justify-center">
                <span className="material-symbols-outlined text-primary text-lg">robot_2</span>
              </div>
              <div>
                <div className="text-xs font-bold text-on-surface">Agent Harbor Bot</div>
                <div className="text-[10px] text-emerald-400">Online</div>
              </div>
            </div>

            {/* Chat Body */}
            <div
              ref={chatBodyRef}
              className="p-4 space-y-4 font-body text-xs overflow-y-auto h-[480px] scrollbar-hide"
            >
              {/* Bot greeting */}
              <div className="bg-surface-container-high p-3 rounded-2xl rounded-tl-none mr-8">
                Hello! I&apos;m ready to monitor your deployment. Send me a command.
              </div>

              {/* User message — appears after send */}
              {phase !== 'idle' && (
                <div className="bg-primary text-on-primary p-3 rounded-2xl rounded-tr-none ml-8 animate-fade-in">
                  {USER_MESSAGE}
                </div>
              )}

              {/* Spawning message */}
              {(phase === 'spawning' || phase === 'result') && (
                <div className="bg-surface-container-high p-3 rounded-2xl rounded-tl-none mr-8 animate-fade-in">
                  <div className="flex items-center gap-2 text-primary font-bold">
                    {phase === 'spawning' ? (
                      <span className="animate-spin text-[10px] material-symbols-outlined">
                        sync
                      </span>
                    ) : (
                      <span className="text-[10px] material-symbols-outlined text-emerald-400">
                        check_circle
                      </span>
                    )}
                    SYSTEM: {phase === 'spawning' ? 'SPAWNING SANDBOX' : 'SANDBOX READY'}
                  </div>
                  {phase === 'spawning' && (
                    <div className="mt-1 text-on-surface-variant/60">
                      Initiating &quot;harbor-882&quot;...
                    </div>
                  )}
                </div>
              )}

              {/* Result message */}
              {phase === 'result' && (
                <div className="bg-surface-container-high p-3 rounded-2xl rounded-tl-none mr-8 animate-fade-in">
                  <div className="text-on-surface font-bold mb-1">Bug found</div>
                  <div className="text-on-surface-variant">
                    <span className="text-primary">Fix:</span> email form validation logic in{' '}
                    <code className="bg-surface-container px-1 text-on-surface">
                      auth/signup.ts
                    </code>
                  </div>
                  <div className="mt-2 flex items-center gap-1.5 text-emerald-400 text-[10px] font-bold">
                    <span className="material-symbols-outlined text-[10px]">check</span>
                    Pushed to fix/signup-validation
                  </div>
                  <div className="mt-1 text-[10px] text-on-surface-variant/40">
                    TIME_ELAPSED: 4.2s
                  </div>
                </div>
              )}
            </div>

            {/* Input Bar */}
            <div
              className={`absolute bottom-4 left-4 right-4 bg-surface-container py-3 px-4 rounded-full flex items-center justify-between gap-2 ${phase === 'idle' ? 'cursor-pointer' : ''}`}
              onClick={handleSend}
            >
              {phase === 'idle' ? (
                <>
                  <span className="text-on-surface text-xs truncate">
                    {USER_MESSAGE}
                    <span className="inline-block w-[2px] h-3 bg-primary ml-0.5 align-middle animate-pulse" />
                  </span>
                  <button
                    className="shrink-0 w-8 h-8 rounded-full bg-primary/20 flex items-center justify-center animate-send-ping cursor-pointer"
                    onClick={handleSend}
                  >
                    <span className="material-symbols-outlined text-primary text-lg">send</span>
                  </button>
                </>
              ) : (
                <>
                  <span className="text-on-surface-variant/40 text-xs">Message...</span>
                  <span className="material-symbols-outlined text-on-surface-variant/40 shrink-0">
                    send
                  </span>
                </>
              )}
            </div>
          </div>

          {/* Decorative Glow */}
          <div className="absolute -z-10 top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2 w-[400px] h-[400px] bg-primary/10 blur-[100px] rounded-full" />
        </div>

        {/* Agent Output Side */}
        <div className="space-y-12">
          <div className="flex items-start gap-6 group" data-no-matrix-hover>
            <div className="w-12 h-12 shrink-0 rounded-xl bg-surface-container-high flex items-center justify-center border border-outline-variant/10 group-hover:border-primary/50 transition-colors">
              <span className="material-symbols-outlined text-primary">cloud_sync</span>
            </div>
            <div>
              <h4 className="font-headline text-2xl font-bold mb-2">
                Agents Run Where You Need Them
              </h4>
              <p className="text-on-surface-variant leading-relaxed">
                Spawn agents locally, in Agent Harbor managed instances, or on your own cluster with
                delegated tasking. You pick the environment &mdash; they handle the rest.
              </p>
            </div>
          </div>

          <div className="flex items-start gap-6 group" data-no-matrix-hover>
            <div className="w-12 h-12 shrink-0 rounded-xl bg-surface-container-high flex items-center justify-center border border-outline-variant/10 group-hover:border-secondary/50 transition-colors">
              <span className="material-symbols-outlined text-secondary">terminal</span>
            </div>
            <div>
              <h4 className="font-headline text-2xl font-bold mb-2">Instant Remediation</h4>
              <p className="text-on-surface-variant leading-relaxed">
                The agent doesn&apos;t just find the bug; it proposes a Pull Request with the fix,
                verified on chosen operating systems inside the isolated sandbox environment before
                you even see it.
              </p>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}

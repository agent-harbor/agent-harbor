/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import * as React from 'react';
import Icon from '../ui/Icon';

type Phase = 'idle' | 'sent' | 'spawning' | 'ready' | 'result';

const USER_MESSAGE =
  'Find and fix bugs in the latest release on MacOS and Windows. Spawn agents in copy on write sandbox locally';

export default function Workflow() {
  const [phase, setPhase] = React.useState<Phase>('idle');
  const chatBodyRef = React.useRef<HTMLDivElement>(null);

  const scrollToBottom = () => {
    const el = chatBodyRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  };

  React.useEffect(scrollToBottom, [phase]);

  const handleSend = () => {
    if (phase !== 'idle') return;
    setPhase('sent');
    setTimeout(() => setPhase('spawning'), 600);
    setTimeout(() => setPhase('ready'), 1800);
    setTimeout(() => setPhase('result'), 3300);
  };

  return (
    <section className="max-w-7xl mx-auto px-8 pt-40 pb-32" data-no-matrix-hover>
      <div className="text-center mb-24" data-no-matrix-hover>
        <h2 className="font-headline text-4xl md:text-5xl font-bold mb-4">Command &amp; Control</h2>
        <p className="text-on-surface-variant max-w-xl mx-auto">
          Interact with your agents via your favorite channels. Monitor their findings in the Harbor
          dashboard.
        </p>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-2 gap-12 items-center">
        {/* Mobile Phone UI — Telegram style */}
        <div className="relative mx-auto">
          <div className="w-[300px] h-[600px] bg-[#0e1621] rounded-[3rem] border-[8px] border-surface-container-high shadow-2xl relative overflow-hidden">
            {/* Telegram-style Header */}
            <div className="bg-[#17212b] py-4 px-3 flex items-center gap-2.5 border-b border-white/5">
              <Icon name="arrow_back" className="w-5 h-5 text-on-surface-variant" />
              <div className="w-8 h-8 rounded-full bg-[#5ca0d3] flex items-center justify-center">
                <span className="text-white text-xs font-bold">AH</span>
              </div>
              <div className="flex-1">
                <div className="text-[13px] font-medium text-on-surface">Agent Harbor Bot</div>
                <div className="text-[10px] text-[#5ca0d3]">online</div>
              </div>
              <Icon name="more_vert" className="w-5 h-5 text-on-surface-variant" />
            </div>

            {/* Chat Body */}
            <div
              ref={chatBodyRef}
              className="p-3 space-y-3 font-body text-[11px] overflow-y-auto h-[470px] scrollbar-hide"
            >
              {/* Bot greeting */}
              <div className="bg-[#182533] text-on-surface p-2.5 rounded-xl rounded-tl-sm mr-12 leading-relaxed">
                Hello! I&apos;m ready to monitor your deployment. Send me a command.
              </div>

              {/* User message — appears after send */}
              {phase !== 'idle' && (
                <div className="bg-[#2b5278] text-on-surface p-2.5 rounded-xl rounded-tr-sm ml-10 leading-relaxed animate-fade-in">
                  {USER_MESSAGE}
                </div>
              )}

              {/* Spawning message */}
              {(phase === 'spawning' || phase === 'ready' || phase === 'result') && (
                <div className="bg-[#182533] text-on-surface p-2.5 rounded-xl rounded-tl-sm mr-12 animate-fade-in">
                  <div className="flex items-center gap-2 text-[#5ca0d3] font-bold text-[10px]">
                    {phase === 'spawning' ? (
                      <Icon name="sync" className="w-3 h-3 animate-spin" />
                    ) : (
                      <Icon name="check_circle" className="w-3 h-3 text-emerald-400" />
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
                <div className="bg-[#182533] text-on-surface p-2.5 rounded-xl rounded-tl-sm mr-12 animate-fade-in">
                  <div className="font-bold mb-1">Bug found</div>
                  <div className="text-on-surface-variant leading-relaxed">
                    <span className="text-[#5ca0d3]">Fix:</span> email form validation logic in{' '}
                    <code className="bg-[#0e1621] px-1 text-on-surface text-[10px]">
                      auth/signup.ts
                    </code>
                  </div>
                  <div className="mt-2 flex items-center gap-1.5 text-emerald-400 text-[10px] font-bold">
                    <Icon name="check" className="w-3 h-3" />
                    Pushed to fix/signup-validation
                  </div>
                  <div className="mt-1 text-[10px] text-on-surface-variant/40">
                    TIME_ELAPSED: 4.2s
                  </div>
                </div>
              )}
            </div>

            {/* Telegram-style Input Bar */}
            <div
              className={`absolute bottom-4 left-3 right-3 bg-[#17212b] py-2.5 px-3 rounded-full flex items-center gap-2 ${phase === 'idle' ? 'cursor-pointer' : ''}`}
              onClick={handleSend}
            >
              {phase === 'idle' ? (
                <>
                  <Icon
                    name="attach_file"
                    className="w-5 h-5 text-on-surface-variant/40 shrink-0"
                  />
                  <span className="text-on-surface text-[11px] truncate flex-1">
                    {USER_MESSAGE}
                    <span className="inline-block w-[2px] h-3 bg-[#5ca0d3] ml-0.5 align-middle animate-pulse" />
                  </span>
                  <button
                    className="shrink-0 w-8 h-8 rounded-full bg-[#5ca0d3]/20 flex items-center justify-center animate-send-ping cursor-pointer"
                    onClick={handleSend}
                  >
                    <Icon name="send" className="w-5 h-5 text-[#5ca0d3]" />
                  </button>
                </>
              ) : (
                <>
                  <Icon
                    name="attach_file"
                    className="w-5 h-5 text-on-surface-variant/40 shrink-0"
                  />
                  <span className="text-on-surface-variant/40 text-[11px] flex-1">Message</span>
                  <Icon name="mic" className="w-5 h-5 text-on-surface-variant/40 shrink-0" />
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
              <Icon name="cloud_sync" className="w-6 h-6 text-primary" />
            </div>
            <div>
              <h4 className="font-headline text-2xl font-bold mb-2">
                Agents Run Where You Need Them
              </h4>
              <p className="text-on-surface-variant leading-relaxed">
                Spawn agents locally, in Agent Harbor managed instances, or on your own cluster with
                delegated tasking. You pick the environment; they handle the rest.
              </p>
            </div>
          </div>

          <div className="flex items-start gap-6 group" data-no-matrix-hover>
            <div className="w-12 h-12 shrink-0 rounded-xl bg-surface-container-high flex items-center justify-center border border-outline-variant/10 group-hover:border-secondary/50 transition-colors">
              <Icon name="terminal" className="w-6 h-6 text-secondary" />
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

          <div className="flex items-start gap-6 group" data-no-matrix-hover>
            <div className="w-12 h-12 shrink-0 rounded-xl bg-surface-container-high flex items-center justify-center border border-outline-variant/10 group-hover:border-primary/50 transition-colors">
              <Icon name="description" className="w-6 h-6 text-primary" />
            </div>
            <div>
              <h4 className="font-headline text-2xl font-bold mb-2">
                One Human Per Department · Async Textual Artifacts
              </h4>
              <p className="text-on-surface-variant leading-relaxed">
                Eliminate human coordination overhead so one person can own an entire department at
                maximum agent speed. Every action is captured in textual artifacts (specs,
                milestones, transcripts) that persistent oracle agents summarize across your team
                without meetings — or use Workspace Templates for zero-human operation.
              </p>
            </div>
          </div>
        </div>
      </div>
    </section>
  );
}

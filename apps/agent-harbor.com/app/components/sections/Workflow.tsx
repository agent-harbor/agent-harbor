/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export default function Workflow() {
  return (
    <section className="max-w-7xl mx-auto px-8 py-40">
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
            <div className="p-4 space-y-4 font-body text-xs overflow-y-auto h-[480px] scrollbar-hide">
              <div className="bg-surface-container-high p-3 rounded-2xl rounded-tl-none mr-8">
                Hello! I&apos;m ready to monitor your deployment. Send me a command.
              </div>
              <div className="bg-primary text-on-primary p-3 rounded-2xl rounded-tr-none ml-8">
                Find and fix bugs in the latest release on MacOS and Windows. Spawn agents in copy
                on write sandbox locally
              </div>
              <div className="bg-surface-container-high p-3 rounded-2xl rounded-tl-none mr-8">
                <div className="flex items-center gap-2 text-primary font-bold mb-1">
                  <span className="animate-spin text-[10px] material-symbols-outlined">sync</span>
                  SYSTEM: SPAWNING SANDBOX
                </div>
                Initiating &quot;harbor-882&quot;. Copy-on-write snapshot created. Scanning
                repository...
              </div>
            </div>

            {/* Input Bar */}
            <div className="absolute bottom-4 left-4 right-4 bg-surface-container py-3 px-4 rounded-full flex items-center justify-between">
              <span className="text-on-surface-variant/40">Message...</span>
              <span className="material-symbols-outlined text-primary">send</span>
            </div>
          </div>

          {/* Decorative Glow */}
          <div className="absolute -z-10 top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2 w-[400px] h-[400px] bg-primary/10 blur-[100px] rounded-full" />
        </div>

        {/* Agent Output Side */}
        <div className="space-y-12">
          <div className="flex items-start gap-6 group" data-no-matrix-hover>
            <div className="w-12 h-12 shrink-0 rounded-xl bg-surface-container-high flex items-center justify-center border border-outline-variant/10 group-hover:border-primary/50 transition-colors">
              <span className="material-symbols-outlined text-primary">search_check</span>
            </div>
            <div>
              <h4 className="font-headline text-2xl font-bold mb-2">Automated Discovery</h4>
              <div className="bg-surface-container-lowest p-6 rounded-xl border border-outline-variant/10 font-mono text-sm">
                <div className="text-error mb-2 flex items-center gap-2">
                  <span className="material-symbols-outlined text-sm">warning</span>
                  Bug found!
                </div>
                <div className="text-on-surface-variant">
                  <span className="text-primary">Fix:</span> email form validation logic in{' '}
                  <code className="bg-surface-container px-1 text-on-surface">auth/signup.ts</code>
                </div>
                <div className="mt-4 text-[10px] text-on-surface-variant/40">
                  TIME_ELAPSED: 4.2s
                </div>
              </div>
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

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useState } from 'react';

export default function SandboxDemo() {
  const [visibleLines, setVisibleLines] = useState(0);
  const [typedPrompt, setTypedPrompt] = useState('');
  const [typedCommand, setTypedCommand] = useState('');

  useEffect(() => {
    const sequence = async () => {
      // Type "ah" prompt (50ms per character)
      const promptText = 'ah';
      for (let i = 0; i <= promptText.length; i++) {
        await new Promise(resolve => setTimeout(resolve, 50));
        setTypedPrompt(promptText.slice(0, i));
      }

      // Show line 1 after prompt is typed
      setVisibleLines(1);

      // Wait and show remaining output lines with delays
      await new Promise(resolve => setTimeout(resolve, 400));
      setVisibleLines(2);

      await new Promise(resolve => setTimeout(resolve, 600));
      setVisibleLines(3);

      await new Promise(resolve => setTimeout(resolve, 600));
      setVisibleLines(4);

      await new Promise(resolve => setTimeout(resolve, 600));
      setVisibleLines(5);

      await new Promise(resolve => setTimeout(resolve, 600));
      setVisibleLines(6);

      // Type out the command starting after prompt
      const commandText =
        "ah task --agent claude --prompt \"Create a new file 'hello.py' that prints 'Hello, Agent Harbor!'\"";
      await new Promise(resolve => setTimeout(resolve, 200));
      for (let i = 0; i <= commandText.length; i++) {
        await new Promise(resolve => setTimeout(resolve, 30));
        setTypedCommand(commandText.slice(0, i));
      }

      // Wait before looping
      await new Promise(resolve => setTimeout(resolve, 2000));
      setVisibleLines(0);
      setTypedPrompt('');
      setTypedCommand('');
    };

    const interval = setInterval(sequence, 8500);
    sequence(); // Start immediately

    return () => clearInterval(interval);
  }, []);

  return (
    <div className="bg-gray-975 rounded-xl shadow-2xl overflow-hidden border border-gray-800 aspect-auto sm:aspect-square lg:aspect-square transform rotate-1 hover:rotate-0 transition-transform duration-500 font-mono text-[15px] hover:border-brand/30 flex flex-col leading-relaxed">
      <div className="bg-gray-950 px-4 py-3 flex items-center gap-2 border-b border-gray-800">
        <div className="w-2.5 h-2.5 rounded-full bg-red-500/80"></div>
        <div className="w-2.5 h-2.5 rounded-full bg-yellow-500/80"></div>
        <div className="w-2.5 h-2.5 rounded-full bg-green-500/80"></div>
        <span className="ml-2 text-xs text-gray-500 font-mono opacity-60">sandbox-cow — zsh</span>
      </div>

      <div className="p-4 flex flex-col h-full overflow-hidden bg-[#0d1117] text-gray-300">
        <div className="font-mono text-[15px] space-y-1">
          {/* Line 1: ah prompt */}
          {typedPrompt.length > 0 && (
            <p className="flex gap-2">
              <span className="text-purple-400">➜</span>
              <span className="text-gray-300">{typedPrompt}</span>
            </p>
          )}

          {/* Line 2: Starting copy-on-write */}
          {visibleLines >= 2 && (
            <p
              className="text-gray-500 opacity-0 animate-fadeIn"
              style={{ animationDelay: '0.1s' }}
            >
              Starting copy-on-write environment...
            </p>
          )}

          {/* Line 3: Replicating configs */}
          {visibleLines >= 3 && (
            <p
              className="text-gray-500 opacity-0 animate-fadeIn"
              style={{ animationDelay: '0.2s' }}
            >
              Replicating local configs... Done (12ms)
            </p>
          )}

          {/* Line 4: Snapshot created */}
          {visibleLines >= 4 && (
            <p
              className="text-gray-500 opacity-0 animate-fadeIn"
              style={{ animationDelay: '0.3s' }}
            >
              Snapshot 0d8F2A created.
            </p>
          )}

          {/* Line 5: Ready for autonomous */}
          {visibleLines >= 5 && (
            <p
              className="text-brand animate-pulse opacity-0 animate-fadeIn"
              style={{ animationDelay: '0.4s' }}
            >
              Ready for autonomous execution.
            </p>
          )}

          {/* Line 6: ah task command prompt */}
          {visibleLines >= 6 && (
            <p
              className="flex gap-2 pt-1 opacity-0 animate-fadeIn"
              style={{ animationDelay: '0.5s' }}
            >
              <span className="text-purple-400">➜</span>
              <span className="text-gray-300">{typedCommand}</span>
            </p>
          )}

          <div className="text-gray-400 pl-4 border-l border-gray-800 ml-1"></div>
        </div>
      </div>

      <div className="mt-auto pt-2 pb-2 px-4 border-t border-gray-800 text-gray-600 flex gap-4 text-[9px] bg-[#0d1117]">
        {/* <span>
          <span className="text-gray-400 font-bold">FS</span> CoW
        </span>
        <span>
          <span className="text-gray-400 font-bold">Snapshot</span> Active
        </span>
        <span className="ml-auto flex items-center gap-1">
          <span className="w-1.5 h-1.5 rounded-full bg-green-500 animate-pulse"></span>
          Online
        </span> */}
      </div>
    </div>
  );
}

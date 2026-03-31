/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useState } from 'react';
import { motion } from 'motion/react';

export default function SandboxDemo() {
  const [visibleLines, setVisibleLines] = useState(0);
  const [typedPrompt, setTypedPrompt] = useState('');
  const [typedCommand, setTypedCommand] = useState('');

  useEffect(() => {
    const typeText = async (text: string, setter: (value: string) => void, delay: number) => {
      for (let i = 0; i <= text.length; i++) {
        await new Promise(resolve => setTimeout(resolve, delay));
        setter(text.slice(0, i));
      }
    };

    const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

    const showLineAfterDelay = async (lineNumber: number, delay: number) => {
      await wait(delay);
      setVisibleLines(lineNumber);
    };

    const sequence = async () => {
      // Type "ah" prompt (50ms per character)
      await typeText('ah', setTypedPrompt, 50);

      // Show line 1 after prompt is typed
      setVisibleLines(1);

      // Show remaining output lines with sequential delays
      // Format: [delay in ms, line number]
      const lineSequence: [number, number][] = [
        [400, 2], // Wait 400ms, show line 2
        [600, 3], // Wait 600ms, show line 3
        [600, 4], // Wait 600ms, show line 4
        [600, 5], // Wait 600ms, show line 5
        [600, 6], // Wait 600ms, show line 6
      ];

      for (const [delay, lineNumber] of lineSequence) {
        await showLineAfterDelay(lineNumber, delay);
      }

      // Type out the command starting after prompt
      await wait(200);
      await typeText(
        "ah task --agent claude --prompt \"Create a new file 'hello.py' that prints 'Hello, Agent Harbor!'\"",
        setTypedCommand,
        30,
      );

      // Wait before looping
      await wait(2000);
      setVisibleLines(0);
      setTypedPrompt('');
      setTypedCommand('');
    };

    const interval = setInterval(sequence, 8500);
    sequence(); // Start immediately

    return () => clearInterval(interval);
  }, []);

  return (
    <motion.div
      className="bg-gray-975 rounded-xl shadow-2xl overflow-hidden border border-gray-800 aspect-square font-mono text-[15px] flex flex-col leading-relaxed"
      whileHover={{ borderColor: 'rgba(0, 255, 247, 0.3)' }}
      transition={{ duration: 0.3 }}
    >
      <div className="bg-gray-950 px-3 sm:px-4 py-2 sm:py-3 flex items-center gap-2 border-b border-gray-800 shrink-0">
        <div className="w-2.5 h-2.5 rounded-full bg-red-500/80"></div>
        <div className="w-2.5 h-2.5 rounded-full bg-yellow-500/80"></div>
        <div className="w-2.5 h-2.5 rounded-full bg-green-500/80"></div>
        <span className="ml-2 text-xs text-gray-500 font-mono opacity-60">sandbox-cow — zsh</span>
      </div>

      <div className="p-2 sm:p-4 flex flex-col flex-1 min-h-0 overflow-hidden bg-[#0d1117] text-gray-300">
        <div className="font-mono text-[15px] space-y-0.5 sm:space-y-1">
          {/* Always render all lines to reserve space, control visibility with motion opacity */}
          {/* Line 1: ah prompt */}
          <motion.p
            className="flex gap-2"
            animate={{ opacity: typedPrompt.length > 0 ? 1 : 0 }}
            transition={{ duration: 0.3 }}
          >
            <span className="text-purple-400">➜</span>
            <span className="text-gray-300">{typedPrompt || 'ah'}</span>
          </motion.p>

          {/* Line 2: Starting copy-on-write */}
          <motion.p
            className="text-gray-500"
            animate={{ opacity: visibleLines >= 2 ? 1 : 0 }}
            transition={{ duration: 0.3 }}
          >
            Starting copy-on-write environment...
          </motion.p>

          {/* Line 3: Replicating configs */}
          <motion.p
            className="text-gray-500"
            animate={{ opacity: visibleLines >= 3 ? 1 : 0 }}
            transition={{ duration: 0.3 }}
          >
            Replicating local configs... Done (12ms)
          </motion.p>

          {/* Line 4: Snapshot created */}
          <motion.p
            className="text-gray-500"
            animate={{ opacity: visibleLines >= 4 ? 1 : 0 }}
            transition={{ duration: 0.3 }}
          >
            Snapshot 0d8F2A created.
          </motion.p>

          {/* Line 5: Ready for autonomous */}
          <motion.p
            className="text-brand"
            animate={{ opacity: visibleLines >= 5 ? 1 : 0 }}
            transition={{ duration: 0.3 }}
          >
            <motion.span
              animate={{ opacity: visibleLines >= 5 ? [1, 0.5, 1] : 1 }}
              transition={{
                duration: 1.5,
                repeat: visibleLines >= 5 ? Infinity : 0,
                ease: 'easeInOut',
              }}
            >
              Ready for autonomous execution.
            </motion.span>
          </motion.p>

          {/* Line 6: ah task command prompt */}
          <motion.p
            className="flex gap-2 pt-1"
            animate={{ opacity: visibleLines >= 6 ? 1 : 0 }}
            transition={{ duration: 0.3 }}
          >
            <span className="text-purple-400 shrink-0">➜</span>
            <span className="text-gray-300 wrap-break-word min-w-0">{typedCommand}</span>
          </motion.p>

          <div className="text-gray-400 pl-4 border-l border-gray-800 ml-1"></div>
        </div>
      </div>

      <div className="mt-auto pt-1 sm:pt-2 pb-1 sm:pb-2 px-2 sm:px-4 border-t border-gray-800 text-gray-600 flex gap-4 text-[9px] bg-[#0d1117] shrink-0">
        <span>
          <span className="text-gray-400 font-bold">I</span> Task info
        </span>
        {/* <span>
          <span className="text-gray-400 font-bold">FS</span> CoW
        </span>
        <span>
          <span className="text-gray-400 font-bold">Snapshot</span> Active
        </span>
        <span className="ml-auto flex items-center gap-1">
          <motion.span
            className="w-1.5 h-1.5 rounded-full bg-green-500"
            animate={{ opacity: [1, 0.5, 1] }}
            transition={{
              duration: 1,
              repeat: Infinity,
              ease: 'easeInOut',
            }}
          ></motion.span>
          Online
        </span> */}
      </div>
    </motion.div>
  );
}

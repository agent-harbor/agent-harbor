/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useState } from 'react';
import { motion } from 'motion/react';
import { IconSettings, IconFolder, IconBook, IconCpu, IconCloud } from '../icons/Icon';

interface Task {
  id: string;
  title: string;
  repo: string;
  branch: string;
  agent: string;
  timeAgo: string;
  status: 'active' | 'inactive';
  steps: string[];
  os: 'macos' | 'linux';
}

const allTasks: Task[] = [
  {
    id: '1',
    title: 'Validate Patch #1249 (MacOS)',
    repo: 'agent-harbor',
    branch: 'fix/race-condition',
    agent: 'test-runner-mac',
    timeAgo: 'Running',
    status: 'active',
    steps: ['Running integration tests...', 'Verifying FS snapshots'],
    os: 'macos',
  },
  {
    id: '2',
    title: 'Validate Patch #1249 (Linux)',
    repo: 'agent-harbor',
    branch: 'fix/race-condition',
    agent: 'test-runner-linux',
    timeAgo: 'Running',
    status: 'active',
    steps: ['Building Docker container...', 'Installing dependencies'],
    os: 'linux',
  },
];

export default function MultiOSValidation() {
  const [visibleTaskIds, setVisibleTaskIds] = useState<string[]>([]);

  useEffect(() => {
    const sequence = async () => {
      // Show MacOS task immediately
      setVisibleTaskIds(['1']);

      // Show Linux task after 1 second
      await new Promise(resolve => setTimeout(resolve, 1000));
      setVisibleTaskIds(['2', '1']);

      // Loop back after 3 seconds
      await new Promise(resolve => setTimeout(resolve, 3000));
      setVisibleTaskIds([]);
    };

    const interval = setInterval(sequence, 5000);
    sequence(); // Start immediately

    return () => clearInterval(interval);
  }, []);

  return (
    <motion.div
      className="bg-gray-975 rounded-xl shadow-2xl overflow-hidden border border-gray-800 aspect-auto sm:aspect-square lg:aspect-square font-mono text-[12px] flex flex-col leading-relaxed"
      whileHover={{ borderColor: 'rgba(0, 255, 247, 0.3)' }}
      transition={{ duration: 0.3 }}
    >
      <div className="flex justify-between items-center p-4 border-b border-gray-800/50">
        <div className="flex items-center gap-2 opacity-70">
          <span className="font-bold tracking-tighter text-gray-300 text-xs">validation-suite</span>
        </div>
        <motion.div
          className="text-gray-600 flex items-center gap-1 cursor-pointer"
          whileHover={{ color: '#9ca3af' }}
          transition={{ duration: 0.2 }}
        >
          <IconSettings />
          Settings
        </motion.div>
      </div>

      <div className="p-4 flex flex-col h-full overflow-hidden">
        <ValidationHeader />
        <TaskList tasks={allTasks} visibleTaskIds={visibleTaskIds} />
      </div>

      <div className="mt-auto pt-2 pb-2 px-4 border-t border-gray-800 text-gray-600 flex gap-4 text-[9px] bg-[#0d1117]">
        <span>
          <span className="text-gray-400 font-bold">Running</span> 2 jobs
        </span>
        <span>
          <span className="text-gray-400 font-bold">Queued</span> 0 jobs
        </span>
      </div>
    </motion.div>
  );
}

function ValidationHeader() {
  return (
    <div className="relative border border-brand/50 rounded-lg p-3 mb-6 bg-[#0d1117] group">
      <div className="absolute -top-2 left-2 bg-[#0d1117] px-1 text-brand text-[10px] font-bold tracking-wide">
        Active Suite
      </div>
      <div className="h-12 text-gray-500 pt-1 flex items-center gap-2">
        <span className="text-gray-300">Validating pull request</span>
        <span className="text-brand">#1249</span>
        <span className="text-gray-500">on all targets</span>
      </div>
      <div className="flex gap-2 mt-2 text-[10px] items-center">
        <Badge icon="folder" label="agent-harbor" />
        <Badge icon="book" label="fix/race-condition" brand />
        <div className="ml-auto text-green-400 text-[9px] flex items-center gap-1 border border-green-900/30 bg-green-900/10 rounded px-1.5 py-0.5">
          ● Live
        </div>
      </div>
    </div>
  );
}

function Badge({
  icon,
  label,
  brand,
  purple,
}: {
  icon: 'folder' | 'book' | 'cpu';
  label: string;
  brand?: boolean;
  purple?: boolean;
}) {
  const iconColor = brand ? 'text-brand' : purple ? 'text-purple-400' : 'text-gray-500';

  return (
    <span className="bg-gray-800/80 px-2 py-1 rounded text-gray-300 flex items-center gap-1 border border-gray-700">
      {icon === 'folder' && <IconFolder className={`w-3 h-3 ${iconColor}`} />}
      {icon === 'book' && <IconBook className={`w-3 h-3 ${iconColor}`} />}
      {icon === 'cpu' && <IconCpu className={`w-3 h-3 ${iconColor}`} />}
      {label}
    </span>
  );
}

function TaskList({ tasks: _tasks, visibleTaskIds }: { tasks: Task[]; visibleTaskIds: string[] }) {
  // Sort tasks: visible ones first (in visibleTaskIds order), then invisible ones
  const sortedTasks = [
    ...visibleTaskIds.map(id => allTasks.find(t => t.id === id)!).filter(Boolean),
    ...allTasks.filter(t => !visibleTaskIds.includes(t.id)),
  ];

  return (
    <div className="space-y-3 flex-1 overflow-hidden relative pt-2">
      {sortedTasks.map(task => {
        const isVisible = visibleTaskIds.includes(task.id);
        const visibleIndex = visibleTaskIds.indexOf(task.id);
        return (
          <motion.div
            key={task.id}
            animate={{ opacity: isVisible ? 1 : 0 }}
            transition={{
              duration: 0.3,
              delay: isVisible ? visibleIndex * 0.1 : 0,
            }}
          >
            <TaskCard task={task} />
          </motion.div>
        );
      })}
    </div>
  );
}

function TaskCard({ task }: { task: Task }) {
  return (
    <motion.div
      className="relative border border-gray-800 rounded-lg p-4 bg-[#0d1117]"
      whileHover={{ borderColor: '#374151' }}
      transition={{ duration: 0.2 }}
    >
      <div className="absolute -top-2 left-2 bg-[#0d1117] px-1 text-gray-300 text-[10px] font-bold border-x border-gray-950 flex gap-2 items-center">
        {task.title}
      </div>
      <div className="flex justify-between items-start mb-3">
        <div className="text-gray-500 flex flex-wrap gap-2 items-center text-[9px]">
          <motion.span
            className="w-1.5 h-1.5 rounded-full bg-orange-500"
            animate={{ opacity: [1, 0.5, 1] }}
            transition={{
              duration: 1.5,
              repeat: Infinity,
              ease: 'easeInOut',
            }}
          />
          <span className="text-gray-400">{task.os === 'macos' ? 'macOS-14' : 'ubuntu-22.04'}</span>
          <span className="text-gray-600">•</span>
          <span className="text-gray-400">{task.agent}</span>
        </div>
        <motion.div
          className="text-[9px] text-brand"
          animate={{ opacity: [1, 0.5, 1] }}
          transition={{
            duration: 1.5,
            repeat: Infinity,
            ease: 'easeInOut',
          }}
        >
          {task.timeAgo}
        </motion.div>
      </div>
      <div className="space-y-1.5 pl-1">
        {task.steps.map((step, index) => (
          <div key={index} className="flex gap-2 items-center text-gray-300">
            <IconCloud className="w-3 h-3 text-gray-500" />
            {step}
          </div>
        ))}
      </div>
    </motion.div>
  );
}

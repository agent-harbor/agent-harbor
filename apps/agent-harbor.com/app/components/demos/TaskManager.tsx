/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useState } from 'react';
import { motion } from 'framer-motion';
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
}

const allTasks: Task[] = [
  {
    id: '1',
    title: 'Implement payment processing',
    repo: 'ecommerce-platform',
    branch: 'feature/payments',
    agent: 'claude-3-5 (x1)',
    timeAgo: 'Just now',
    status: 'active',
    steps: [
      'Evaluating performance implications',
      'Implementing proper error handling and logging',
    ],
  },
  {
    id: '2',
    title: 'Optimize database queries',
    repo: 'analytics-platform',
    branch: 'main',
    agent: 'gpt-4 (x1)',
    timeAgo: 'Just now',
    status: 'inactive',
    steps: ['Considering edge cases...'],
  },
];

export default function TaskManager() {
  const [inputValue, setInputValue] = useState('');
  const [visibleTaskIds, setVisibleTaskIds] = useState<string[]>([]);
  const [isButtonActive, setIsButtonActive] = useState(false);

  useEffect(() => {
    const typeText = async (text: string, delay: number) => {
      for (let i = 0; i <= text.length; i++) {
        await new Promise(resolve => setTimeout(resolve, delay));
        setInputValue(text.slice(0, i));
        // Turn button green after first letter
        if (i === 1) {
          setIsButtonActive(true);
        }
      }
    };

    const sequence = async () => {
      // Type "Optimize database queries" (50ms per char)
      await typeText('Optimize database queries', 50);

      // Turn button grey 50ms before showing task
      await new Promise(resolve => setTimeout(resolve, 150));
      setIsButtonActive(false);

      // Wait then show first task
      await new Promise(resolve => setTimeout(resolve, 50));
      setVisibleTaskIds(['1']);

      // Clear input (simulate backspace or clear)
      await new Promise(resolve => setTimeout(resolve, 400));
      setInputValue('');

      // Type "Implement payment processing"
      await typeText('Implement payment processing', 50);

      // Turn button grey 50ms before showing task
      await new Promise(resolve => setTimeout(resolve, 150));
      setIsButtonActive(false);

      // Wait then show second task (above the first)
      await new Promise(resolve => setTimeout(resolve, 50));
      setVisibleTaskIds(['2', '1']);

      // Loop back after a delay
      await new Promise(resolve => setTimeout(resolve, 3000));
      setInputValue('');
      setVisibleTaskIds([]);
      setIsButtonActive(false);
    };

    // Restart animation every ~8 seconds
    const interval = setInterval(sequence, 8500);
    sequence(); // Start immediately

    return () => clearInterval(interval);
  }, []);

  return (
    <motion.div
      className="bg-gray-975 rounded-xl shadow-2xl overflow-hidden border border-gray-800 aspect-auto sm:aspect-square lg:aspect-square font-mono text-[10px] flex flex-col leading-relaxed"
      whileHover={{ borderColor: 'rgba(0, 255, 247, 0.3)' }}
      transition={{ duration: 0.3 }}
    >
      <div className="flex justify-between items-center p-4 border-b border-gray-800/50">
        <div className="flex items-center gap-2 opacity-70">
          <span className="font-bold tracking-tighter text-gray-300 text-xs">agent-harbor</span>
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
        <NewTaskForm inputValue={inputValue} isButtonActive={isButtonActive} />
        <TaskList
          tasks={allTasks.filter(task => visibleTaskIds.includes(task.id))}
          visibleTaskIds={visibleTaskIds}
        />
      </div>

      <div className="mt-auto pt-2 pb-2 px-4 border-t border-gray-800 text-gray-600 flex gap-4 text-[9px] bg-[#0d1117]">
        <span>
          <span className="text-gray-400 font-bold">Enter</span> Launch draft
        </span>
        <span>
          <span className="text-gray-400 font-bold">Shift+Enter</span> Insert newline
        </span>
        <span>
          <span className="text-gray-400 font-bold">Ctrl+?</span> Shortcut help
        </span>
      </div>
    </motion.div>
  );
}

function NewTaskForm({
  inputValue,
  isButtonActive,
}: {
  inputValue: string;
  isButtonActive: boolean;
}) {
  return (
    <div className="relative border border-brand/50 rounded-lg p-3 mb-6 bg-[#0d1117] group">
      <div className="absolute -top-2 left-2 bg-[#0d1117] px-1 text-brand text-[10px] font-bold tracking-wide">
        New Task
      </div>
      <div className="h-12 text-gray-500 pt-1">
        {inputValue || 'Describe what you want the agent to do...'}
        {inputValue && (
          <motion.span
            className="text-brand inline-block"
            animate={{ opacity: [1, 0, 1] }}
            transition={{
              duration: 1,
              repeat: Infinity,
              ease: 'easeInOut',
            }}
          >
            |
          </motion.span>
        )}
      </div>
      <div className="flex gap-2 mt-2 text-[10px] items-center">
        <Badge icon="folder" label="agent-harbor" />
        <Badge icon="book" label="main" brand />
        <Badge icon="cpu" label="claude-3-5-sonnet (x1)" purple />
        <motion.div
          className={`ml-auto text-[9px] flex items-center gap-1 border rounded px-1.5 py-0.5 ${
            isButtonActive
              ? 'text-green-400 border-green-900/50 bg-green-900/10'
              : 'text-gray-600 border-gray-800'
          }`}
          animate={{
            color: isButtonActive ? '#4ade80' : '#4b5563',
            borderColor: isButtonActive ? 'rgba(34, 197, 94, 0.5)' : '#1f2937',
            backgroundColor: isButtonActive ? 'rgba(34, 197, 94, 0.1)' : 'transparent',
          }}
          transition={{ duration: 0.15 }}
        >
          ⏎ Go
        </motion.div>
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
    <>
      <div className="flex gap-4 text-gray-600 mb-3 text-[10px] items-center border-b border-gray-800/50 pb-2">
        <span className="text-gray-400 font-bold">Existing tasks</span>
        <span className="hover:text-gray-300 cursor-pointer">Repo [All]</span>
        <span className="hover:text-gray-300 cursor-pointer">Status [All]</span>
        <span className="hover:text-gray-300 cursor-pointer">Creator [All]</span>
      </div>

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
    </>
  );
}

function TaskCard({ task }: { task: Task }) {
  return (
    <motion.div
      className="relative border border-gray-800 rounded-lg p-4 bg-[#0d1117]"
      whileHover={{ borderColor: '#374151' }}
      transition={{ duration: 0.2 }}
    >
      <div className="absolute -top-2 left-2 bg-[#0d1117] px-1 text-gray-300 text-[10px] font-bold border-x border-gray-950">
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
          <span className="text-gray-400">{task.repo}</span>
          <span className="text-gray-600">•</span>
          <span className="text-gray-400">{task.branch}</span>
          <span className="text-gray-600">•</span>
          <span className="text-gray-400">{task.agent}</span>
          <span className="text-gray-600">•</span>
          <span>{task.timeAgo}</span>
        </div>
        <div className="flex flex-col items-end gap-1">
          <div className="text-[9px] text-gray-600 border border-gray-800/80 rounded px-1.5 py-0.5 bg-gray-900/40">
            <span className="text-gray-400 font-bold">I</span> Task info
          </div>
          <motion.button
            className="bg-red-900/20 text-red-400 px-2 py-0.5 rounded text-[9px] border border-red-900/30 cursor-pointer"
            whileHover={{ backgroundColor: 'rgba(127, 29, 29, 0.3)' }}
            transition={{ duration: 0.2 }}
          >
            Stop
          </motion.button>
        </div>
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

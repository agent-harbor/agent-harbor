/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { ReactNode } from 'react';
import { IconCheck } from '../icons/Icon';

interface FeatureItemProps {
  icon: ReactNode;
  title: string;
  features: ReactNode[];
  demo: ReactNode;
  reverse?: boolean;
}

export default function FeatureItem({
  icon: _icon,
  title,
  features,
  demo,
  reverse = false,
}: FeatureItemProps) {
  return (
    <div
      className={`flex flex-col ${reverse ? 'lg:flex-row-reverse' : 'lg:flex-row'} items-start gap-12 lg:gap-20`}
    >
      <div className="flex-1 space-y-4 pt-10">
        <h3 className="text-3xl font-bold text-white">{title}</h3>
        <ul className="space-y-4">
          {features.map((item, index) => (
            <li key={index} className="flex gap-3">
              <IconCheck className="w-6 h-6 text-brand shrink-0" />
              <span className="text-gray-400 text-lg">{item}</span>
            </li>
          ))}
        </ul>
      </div>
      <div className="flex-1 w-full">{demo}</div>
    </div>
  );
}

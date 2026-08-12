/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import {
  flagBool,
  flagList,
  flagNumber,
  flagOptional,
  flagString,
  parseArgs,
} from '../src/args.js';

describe('parseArgs', () => {
  it('accepts both --name=value and --name value', () => {
    const equals = parseArgs(['--project-name=myproj']);
    const spaced = parseArgs(['--project-name', 'myproj']);
    expect(equals.flags['project-name']).toBe('myproj');
    expect(spaced.flags['project-name']).toBe('myproj');
  });

  it('treats a flag followed by another flag as boolean', () => {
    const args = parseArgs(['--dry-run', '--project-name=p']);
    expect(args.flags['dry-run']).toBe(true);
    expect(args.flags['project-name']).toBe('p');
  });

  it('treats a trailing flag as boolean', () => {
    expect(parseArgs(['--dry-run']).flags['dry-run']).toBe(true);
  });

  it('collects repeated flags instead of dropping earlier values', () => {
    const args = parseArgs(['--tracks=backend', '--tracks=frontend', '--tracks=infra']);
    expect(args.flags['tracks']).toEqual(['backend', 'frontend', 'infra']);
  });

  it('keeps positionals in order and stops flag parsing at --', () => {
    const args = parseArgs(['build', '--deep', '--', '--not-a-flag', 'tail']);
    expect(args.positional).toEqual(['build', '--not-a-flag', 'tail']);
    expect(args.flags['deep']).toBe(true);
  });

  it('keeps an empty --name= value as an empty string', () => {
    expect(parseArgs(['--guidance=']).flags['guidance']).toBe('');
  });

  it('does not swallow a trailing positional after a value flag', () => {
    const args = parseArgs(['--milestones', '8', 'Add sharding']);
    expect(args.flags['milestones']).toBe('8');
    expect(args.positional).toEqual(['Add sharding']);
  });

  it('never lets a known switch consume the goal that follows it', () => {
    const args = parseArgs(['--dry-run', 'Add per-tenant sharding']);
    expect(args.flags['dry-run']).toBe(true);
    expect(args.positional).toEqual(['Add per-tenant sharding']);
  });

  it('accepts extra switch names from the caller', () => {
    const naive = parseArgs(['--wiki', 'my goal']);
    expect(naive.flags['wiki']).toBe('my goal');

    const declared = parseArgs(['--wiki', 'my goal'], { booleans: ['wiki'] });
    expect(declared.flags['wiki']).toBe(true);
    expect(declared.positional).toEqual(['my goal']);
  });

  it('still honours the = form for a switch that carries a value', () => {
    expect(parseArgs(['--stream=false']).flags['stream']).toBe('false');
  });
});

describe('flag accessors', () => {
  const args = parseArgs([
    '--project-name=p',
    '--reviewers=claude:security,codex:sre',
    '--reviewers=gemini:cost',
    '--rounds=3',
    '--dry-run',
  ]);

  it('reads strings with a fallback', () => {
    expect(flagString(args, 'project-name', 'unknown')).toBe('p');
    expect(flagString(args, 'missing', 'unknown')).toBe('unknown');
    expect(flagString(args, 'dry-run', 'fallback')).toBe('fallback');
  });

  it('distinguishes unset from set for optionals', () => {
    expect(flagOptional(args, 'project-name')).toBe('p');
    expect(flagOptional(args, 'missing')).toBeUndefined();
  });

  it('reports presence for booleans', () => {
    expect(flagBool(args, 'dry-run')).toBe(true);
    expect(flagBool(args, 'missing')).toBe(false);
  });

  it('splits repeats and commas into one list', () => {
    expect(flagList(args, 'reviewers')).toEqual(['claude:security', 'codex:sre', 'gemini:cost']);
    expect(flagList(args, 'missing')).toEqual([]);
  });

  it('parses numbers and rejects garbage', () => {
    expect(flagNumber(args, 'rounds', 1)).toBe(3);
    expect(flagNumber(args, 'missing', 7)).toBe(7);
    expect(() => flagNumber(parseArgs(['--rounds=many']), 'rounds', 1)).toThrow(/expects a number/);
  });
});

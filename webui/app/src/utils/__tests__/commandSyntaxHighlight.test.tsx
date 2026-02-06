/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M14: Command Syntax Highlighting Tests
 *
 * Comprehensive test suite for command syntax highlighting covering:
 * - Command name detection
 * - Flag highlighting
 * - Quoted string detection
 * - Path detection
 * - Shell operators
 * - Environment variables
 * - Redirections
 * - Complex pipelines
 */

import { describe, it, expect } from 'vitest';

import { tokenizeCommand, type Token } from '../commandSyntaxHighlight';

describe('M14: Command Syntax Highlighting Tests', () => {
  // Helper to get token types as a simple array
  function getTokenTypes(tokens: Token[]): string[] {
    return tokens.map((t) => t.type);
  }

  // Helper to get token values as a simple array
  function getTokenValues(tokens: Token[]): string[] {
    return tokens.map((t) => t.value);
  }

  describe('Command Name Detection', () => {
    it('identifies the first word as a command', () => {
      const tokens = tokenizeCommand('npm install');
      const commandTokens = tokens.filter((t) => t.type === 'command');
      expect(commandTokens.length).toBe(1);
      expect(commandTokens[0]?.value).toBe('npm');
    });

    it('identifies command after pipe', () => {
      const tokens = tokenizeCommand('cat file | grep pattern');
      const commandTokens = tokens.filter((t) => t.type === 'command');
      expect(commandTokens.length).toBe(2);
      expect(commandTokens[0]?.value).toBe('cat');
      expect(commandTokens[1]?.value).toBe('grep');
    });

    it('identifies command after &&', () => {
      const tokens = tokenizeCommand('mkdir dir && cd dir');
      const commandTokens = tokens.filter((t) => t.type === 'command');
      expect(commandTokens.length).toBe(2);
      expect(commandTokens[0]?.value).toBe('mkdir');
      expect(commandTokens[1]?.value).toBe('cd');
    });

    it('identifies command after ||', () => {
      const tokens = tokenizeCommand('test -f file || touch file');
      const commandTokens = tokens.filter((t) => t.type === 'command');
      expect(commandTokens.length).toBe(2);
      expect(commandTokens[0]?.value).toBe('test');
      expect(commandTokens[1]?.value).toBe('touch');
    });

    it('identifies command after ;', () => {
      const tokens = tokenizeCommand('echo hello; echo world');
      const commandTokens = tokens.filter((t) => t.type === 'command');
      expect(commandTokens.length).toBe(2);
      expect(commandTokens[0]?.value).toBe('echo');
      expect(commandTokens[1]?.value).toBe('echo');
    });
  });

  describe('Flag Highlighting', () => {
    it('identifies short flags', () => {
      const tokens = tokenizeCommand('ls -la');
      const flagTokens = tokens.filter((t) => t.type === 'flag');
      expect(flagTokens.length).toBe(1);
      expect(flagTokens[0]?.value).toBe('-la');
    });

    it('identifies long flags', () => {
      const tokens = tokenizeCommand('npm install --save-dev');
      const flagTokens = tokens.filter((t) => t.type === 'flag');
      expect(flagTokens.length).toBe(1);
      expect(flagTokens[0]?.value).toBe('--save-dev');
    });

    it('identifies multiple flags', () => {
      const tokens = tokenizeCommand('grep -r -n --color pattern');
      const flagTokens = tokens.filter((t) => t.type === 'flag');
      expect(flagTokens.length).toBe(3);
      expect(getTokenValues(flagTokens)).toEqual(['-r', '-n', '--color']);
    });
  });

  describe('Quoted String Detection', () => {
    it('identifies double-quoted strings', () => {
      const tokens = tokenizeCommand('echo "hello world"');
      const stringTokens = tokens.filter((t) => t.type === 'string');
      expect(stringTokens.length).toBe(1);
      expect(stringTokens[0]?.value).toBe('"hello world"');
    });

    it('identifies single-quoted strings', () => {
      const tokens = tokenizeCommand("echo 'hello world'");
      const stringTokens = tokens.filter((t) => t.type === 'string');
      expect(stringTokens.length).toBe(1);
      expect(stringTokens[0]?.value).toBe("'hello world'");
    });

    it('handles escaped quotes in double-quoted strings', () => {
      const tokens = tokenizeCommand('echo "hello \\"world\\""');
      const stringTokens = tokens.filter((t) => t.type === 'string');
      expect(stringTokens.length).toBe(1);
      expect(stringTokens[0]?.value).toContain('\\"');
    });

    it('identifies multiple quoted strings', () => {
      const tokens = tokenizeCommand('echo "first" "second"');
      const stringTokens = tokens.filter((t) => t.type === 'string');
      expect(stringTokens.length).toBe(2);
    });
  });

  describe('Path Detection', () => {
    it('identifies absolute paths', () => {
      const tokens = tokenizeCommand('cat /etc/hosts');
      const pathTokens = tokens.filter((t) => t.type === 'path');
      expect(pathTokens.length).toBe(1);
      expect(pathTokens[0]?.value).toBe('/etc/hosts');
    });

    it('identifies relative paths with directories', () => {
      const tokens = tokenizeCommand('cat src/main.rs');
      const pathTokens = tokens.filter((t) => t.type === 'path');
      expect(pathTokens.length).toBe(1);
      expect(pathTokens[0]?.value).toBe('src/main.rs');
    });

    it('identifies paths starting with ./', () => {
      const tokens = tokenizeCommand('./run.sh');
      const commandOrPathTokens = tokens.filter(
        (t) => t.type === 'path' || (t.type === 'command' && t.value.startsWith('./')),
      );
      expect(commandOrPathTokens.length).toBeGreaterThan(0);
    });
  });

  describe('Shell Operators', () => {
    it('identifies pipe operator', () => {
      const tokens = tokenizeCommand('cat file | head');
      const operatorTokens = tokens.filter((t) => t.type === 'operator');
      expect(operatorTokens.some((t) => t.value === '|')).toBe(true);
    });

    it('identifies && operator', () => {
      const tokens = tokenizeCommand('mkdir dir && cd dir');
      const operatorTokens = tokens.filter((t) => t.type === 'operator');
      expect(operatorTokens.some((t) => t.value === '&&')).toBe(true);
    });

    it('identifies || operator', () => {
      const tokens = tokenizeCommand('test -f file || exit 1');
      const operatorTokens = tokens.filter((t) => t.type === 'operator');
      expect(operatorTokens.some((t) => t.value === '||')).toBe(true);
    });

    it('identifies ; operator', () => {
      const tokens = tokenizeCommand('echo a; echo b');
      const operatorTokens = tokens.filter((t) => t.type === 'operator');
      expect(operatorTokens.some((t) => t.value === ';')).toBe(true);
    });

    it('identifies & background operator', () => {
      const tokens = tokenizeCommand('sleep 10 &');
      const operatorTokens = tokens.filter((t) => t.type === 'operator');
      expect(operatorTokens.some((t) => t.value === '&')).toBe(true);
    });
  });

  describe('Environment Variables', () => {
    it('identifies $VAR format', () => {
      const tokens = tokenizeCommand('echo $HOME');
      const varTokens = tokens.filter((t) => t.type === 'variable');
      expect(varTokens.length).toBe(1);
      expect(varTokens[0]?.value).toBe('$HOME');
    });

    it('identifies ${VAR} format', () => {
      const tokens = tokenizeCommand('echo ${PATH}');
      const varTokens = tokens.filter((t) => t.type === 'variable');
      expect(varTokens.length).toBe(1);
      expect(varTokens[0]?.value).toBe('${PATH}');
    });

    it('identifies multiple variables', () => {
      const tokens = tokenizeCommand('echo $USER at $HOST');
      const varTokens = tokens.filter((t) => t.type === 'variable');
      expect(varTokens.length).toBe(2);
      expect(varTokens[0]?.value).toBe('$USER');
      expect(varTokens[1]?.value).toBe('$HOST');
    });
  });

  describe('Redirections', () => {
    it('identifies output redirection >', () => {
      const tokens = tokenizeCommand('echo hello > file.txt');
      const redirectTokens = tokens.filter((t) => t.type === 'redirection');
      expect(redirectTokens.some((t) => t.value === '>')).toBe(true);
    });

    it('identifies append redirection >>', () => {
      const tokens = tokenizeCommand('echo hello >> file.txt');
      const redirectTokens = tokens.filter((t) => t.type === 'redirection');
      expect(redirectTokens.some((t) => t.value === '>>')).toBe(true);
    });

    it('identifies input redirection <', () => {
      const tokens = tokenizeCommand('sort < file.txt');
      const redirectTokens = tokens.filter((t) => t.type === 'redirection');
      expect(redirectTokens.some((t) => t.value === '<')).toBe(true);
    });

    it('identifies stderr redirection 2>', () => {
      const tokens = tokenizeCommand('cmd 2> error.log');
      const redirectTokens = tokens.filter((t) => t.type === 'redirection');
      expect(redirectTokens.some((t) => t.value.includes('2>'))).toBe(true);
    });

    it('identifies stderr to stdout redirection 2>&1', () => {
      const tokens = tokenizeCommand('cmd > output.txt 2>&1');
      const redirectTokens = tokens.filter((t) => t.type === 'redirection');
      expect(redirectTokens.some((t) => t.value.includes('2>&1'))).toBe(true);
    });
  });

  describe('Command Substitution', () => {
    it('identifies $() command substitution', () => {
      const tokens = tokenizeCommand('echo $(date)');
      const subshellTokens = tokens.filter((t) => t.type === 'subshell');
      expect(subshellTokens.length).toBe(1);
      expect(subshellTokens[0]?.value).toBe('$(date)');
    });

    it('identifies backtick command substitution', () => {
      const tokens = tokenizeCommand('echo `date`');
      const subshellTokens = tokens.filter((t) => t.type === 'subshell');
      expect(subshellTokens.length).toBe(1);
      expect(subshellTokens[0]?.value).toBe('`date`');
    });
  });

  describe('Comments', () => {
    it('identifies comments', () => {
      const tokens = tokenizeCommand('echo hello # this is a comment');
      const commentTokens = tokens.filter((t) => t.type === 'comment');
      expect(commentTokens.length).toBe(1);
      expect(commentTokens[0]?.value).toContain('# this is a comment');
    });
  });

  describe('Complex Commands', () => {
    it('handles complex pipeline', () => {
      const tokens = tokenizeCommand('cat /var/log/syslog | grep -i error | head -20');
      expect(tokens.filter((t) => t.type === 'command').length).toBe(3);
      expect(tokens.filter((t) => t.type === 'operator').length).toBe(2);
      expect(tokens.filter((t) => t.type === 'flag').length).toBe(2);
      expect(tokens.filter((t) => t.type === 'path').length).toBe(1);
    });

    it('handles command with environment variable and redirection', () => {
      const tokens = tokenizeCommand('HOME=$PWD/home npm install > output.log 2>&1');
      expect(tokens.filter((t) => t.type === 'variable').length).toBeGreaterThan(0);
      expect(tokens.filter((t) => t.type === 'redirection').length).toBeGreaterThan(0);
    });

    it('preserves whitespace tokens', () => {
      const tokens = tokenizeCommand('ls   -la');
      const whitespaceTokens = tokens.filter((t) => t.type === 'whitespace');
      expect(whitespaceTokens.length).toBeGreaterThan(0);
    });

    it('handles parentheses for subshells', () => {
      const tokens = tokenizeCommand('(cd /tmp && ls)');
      const subshellTokens = tokens.filter((t) => t.type === 'subshell');
      expect(subshellTokens.length).toBeGreaterThan(0);
    });
  });
});

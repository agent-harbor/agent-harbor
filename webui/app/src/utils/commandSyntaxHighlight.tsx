/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Command Syntax Highlighting -- Utility for shell command syntax highlighting.
 *
 * This module provides advanced syntax highlighting for shell commands with
 * support for:
 * - Command names (first word of each command)
 * - Flags and options (--flag, -f)
 * - Environment variables ($VAR, ${VAR})
 * - Shell operators (|, &&, ||, ;, >, >>, <, 2>&1)
 * - Quoted strings (single and double)
 * - File paths (containing /)
 * - Redirections
 * - Subshells and command substitution
 *
 * **M14 Implementation**: Enhanced command syntax highlighting.
 *
 * **Design Guidelines**:
 * - Commands: text-cyan-400 (brand cyan)
 * - Flags: text-yellow-400
 * - Strings: text-green-400
 * - Paths: text-blue-400
 * - Operators: text-purple-400
 * - Variables: text-orange-400
 * - Redirections: text-pink-400
 */

import type { JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Token types for syntax highlighting.
 */
export type TokenType =
  | 'command'
  | 'argument'
  | 'flag'
  | 'string'
  | 'path'
  | 'operator'
  | 'variable'
  | 'redirection'
  | 'subshell'
  | 'whitespace'
  | 'comment';

/**
 * A parsed token from the command.
 */
export interface Token {
  type: TokenType;
  value: string;
}

// =============================================================================
// Constants
// =============================================================================

/** Shell operators that indicate command boundaries */
const COMMAND_OPERATORS = new Set(['|', '&&', '||', ';', '&']);

/** Redirection operators */
const REDIRECTION_OPERATORS = new Set(['>', '>>', '<', '<<', '2>', '2>>', '&>', '&>>']);

/** Token type to color class mapping */
const TOKEN_COLORS: Record<TokenType, string> = {
  command: 'text-cyan-400 font-semibold',
  argument: 'text-gray-300',
  flag: 'text-yellow-400',
  string: 'text-green-400',
  path: 'text-blue-400',
  operator: 'text-purple-400 font-medium',
  variable: 'text-orange-400',
  redirection: 'text-pink-400',
  subshell: 'text-gray-400',
  whitespace: '',
  comment: 'text-gray-500 italic',
};

// =============================================================================
// Tokenizer
// =============================================================================

/**
 * Tokenizes a shell command into syntax tokens.
 *
 * @param command - The shell command to tokenize
 * @returns Array of tokens
 */
export function tokenizeCommand(command: string): Token[] {
  const tokens: Token[] = [];
  let position = 0;
  let expectCommand = true; // True when next non-whitespace should be a command

  while (position < command.length) {
    const char = command[position];

    // Skip and collect whitespace
    if (char === ' ' || char === '\t') {
      let ws = '';
      while (position < command.length && (command[position] === ' ' || command[position] === '\t')) {
        ws += command[position];
        position++;
      }
      tokens.push({ type: 'whitespace', value: ws });
      continue;
    }

    // Handle comments
    if (char === '#') {
      const comment = command.slice(position);
      tokens.push({ type: 'comment', value: comment });
      break;
    }

    // Handle environment variables $VAR or ${VAR}
    if (char === '$') {
      let varValue = '$';
      position++;

      if (position < command.length) {
        if (command[position] === '{') {
          // ${VAR} format
          varValue += '{';
          position++;
          while (position < command.length && command[position] !== '}') {
            varValue += command[position];
            position++;
          }
          if (position < command.length && command[position] === '}') {
            varValue += '}';
            position++;
          }
        } else if (command[position] === '(') {
          // $(cmd) command substitution
          let depth = 1;
          varValue += '(';
          position++;
          while (position < command.length && depth > 0) {
            if (command[position] === '(') depth++;
            if (command[position] === ')') depth--;
            varValue += command[position];
            position++;
          }
          tokens.push({ type: 'subshell', value: varValue });
          continue;
        } else {
          // $VAR format
          while (position < command.length && /[a-zA-Z0-9_]/.test(command[position]!)) {
            varValue += command[position];
            position++;
          }
        }
      }
      tokens.push({ type: 'variable', value: varValue });
      continue;
    }

    // Handle quoted strings
    if (char === '"' || char === "'") {
      const quote = char;
      let str = quote;
      position++;

      while (position < command.length && command[position] !== quote) {
        // Handle escape sequences in double quotes
        if (command[position] === '\\' && quote === '"' && position + 1 < command.length) {
          str += command[position];
          position++;
          str += command[position];
          position++;
        } else {
          str += command[position];
          position++;
        }
      }

      if (position < command.length) {
        str += command[position];
        position++;
      }

      tokens.push({ type: 'string', value: str });
      expectCommand = false;
      continue;
    }

    // Handle backtick command substitution
    if (char === '`') {
      let subshell = '`';
      position++;
      while (position < command.length && command[position] !== '`') {
        subshell += command[position];
        position++;
      }
      if (position < command.length) {
        subshell += command[position];
        position++;
      }
      tokens.push({ type: 'subshell', value: subshell });
      continue;
    }

    // Handle operators
    // Check for multi-character operators first
    const twoChar = command.slice(position, position + 2);
    const threeChar = command.slice(position, position + 3);

    // Check for redirections with file descriptors (e.g., 2>&1, 2>>)
    if (/^[0-9]$/.test(char!) && position + 1 < command.length) {
      const afterDigit = command.slice(position + 1, position + 4);
      if (afterDigit.startsWith('>&') || afterDigit.startsWith('>>') || afterDigit.startsWith('>')) {
        let redir = char!;
        position++;
        if (command[position] === '>') {
          redir += '>';
          position++;
          if (command[position] === '>') {
            redir += '>';
            position++;
          }
        }
        if (command[position] === '&') {
          redir += '&';
          position++;
          // Collect the file descriptor number
          while (position < command.length && /[0-9]/.test(command[position]!)) {
            redir += command[position];
            position++;
          }
        }
        tokens.push({ type: 'redirection', value: redir });
        continue;
      }
    }

    if (threeChar === '&>>' || threeChar === '<<<') {
      tokens.push({ type: 'redirection', value: threeChar });
      position += 3;
      continue;
    }

    if (twoChar === '&&' || twoChar === '||') {
      tokens.push({ type: 'operator', value: twoChar });
      position += 2;
      expectCommand = true;
      continue;
    }

    if (twoChar === '>>' || twoChar === '<<' || twoChar === '&>' || twoChar === '<>') {
      tokens.push({ type: 'redirection', value: twoChar });
      position += 2;
      continue;
    }

    if (char === '|' || char === ';' || char === '&') {
      // Check if it's just & (background) or part of redirection
      if (char === '&' && position + 1 < command.length && command[position + 1] === '>') {
        // This is &> redirection, handled above
      } else {
        tokens.push({ type: 'operator', value: char });
        position++;
        expectCommand = true;
        continue;
      }
    }

    if (char === '>' || char === '<') {
      tokens.push({ type: 'redirection', value: char });
      position++;
      continue;
    }

    // Handle parentheses for subshells
    if (char === '(' || char === ')') {
      tokens.push({ type: 'subshell', value: char });
      position++;
      if (char === '(') expectCommand = true;
      continue;
    }

    // Collect a word token
    let word = '';
    while (
      position < command.length &&
      command[position] !== ' ' &&
      command[position] !== '\t' &&
      command[position] !== '|' &&
      command[position] !== ';' &&
      command[position] !== '&' &&
      command[position] !== '>' &&
      command[position] !== '<' &&
      command[position] !== '(' &&
      command[position] !== ')' &&
      command[position] !== '"' &&
      command[position] !== "'" &&
      command[position] !== '`' &&
      command[position] !== '$'
    ) {
      word += command[position];
      position++;
    }

    if (word.length > 0) {
      let type: TokenType = 'argument';

      if (expectCommand) {
        type = 'command';
        expectCommand = false;
      } else if (word.startsWith('-')) {
        type = 'flag';
      } else if (word.includes('/') || word.startsWith('.')) {
        type = 'path';
      }

      tokens.push({ type, value: word });
    }
  }

  return tokens;
}

// =============================================================================
// Rendering
// =============================================================================

/**
 * Renders a tokenized command as highlighted JSX.
 *
 * @param tokens - Array of tokens to render
 * @returns JSX elements for the highlighted command
 */
export function renderTokens(tokens: Token[]): JSX.Element {
  return (
    <>
      {tokens.map((token, index) => (
        <span
          class={TOKEN_COLORS[token.type]}
          data-token-type={token.type}
          data-token-index={index}
        >
          {token.value}
        </span>
      ))}
    </>
  );
}

/**
 * Highlights a shell command with syntax coloring.
 *
 * @param command - The shell command to highlight
 * @returns JSX element with highlighted command
 */
export function highlightCommand(command: string): JSX.Element {
  const tokens = tokenizeCommand(command);
  return renderTokens(tokens);
}

// =============================================================================
// Exports
// =============================================================================

export default highlightCommand;

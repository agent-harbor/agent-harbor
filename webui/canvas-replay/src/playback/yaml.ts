/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Self-contained, zero-dependency YAML 1.2 subset parser with exact line-number
 * diagnostics for declarative choreography documents (`choreography.yaml`).
 *
 * Supports:
 *   - Block mappings (`key: value`) and nested mappings
 *   - Block sequences (`- item`, `- key: val` inline object starts)
 *   - Flow mappings (`{ kind: focus_session, session_id: "sess-1", zoom: 1.4 }`)
 *   - Flow sequences (`[1, 2, "three"]`)
 *   - Single-quoted and double-quoted strings with standard escapes
 *   - Numbers (int, float, scientific), booleans (`true`/`false`), `null`/`~`
 *   - Full-line and trailing `#` comments (preserving `#` inside quotes)
 */

export class YamlSyntaxError extends Error {
  readonly line: number;

  constructor(line: number, message: string) {
    super(`YAML syntax error at line ${line}: ${message}`);
    this.name = 'YamlSyntaxError';
    this.line = line;
  }
}

interface SourceLine {
  lineNo: number;
  indent: number;
  content: string;
}

/** Strip trailing `#` comment outside single/double quotes. */
function stripComment(raw: string): string {
  let inSingle = false;
  let inDouble = false;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i]!;
    if (inDouble) {
      if (ch === '\\') {
        i++;
        continue;
      }
      if (ch === '"') inDouble = false;
      continue;
    }
    if (inSingle) {
      if (ch === "'") {
        if (raw[i + 1] === "'") {
          i++;
          continue;
        }
        inSingle = false;
      }
      continue;
    }
    if (ch === '"') {
      inDouble = true;
    } else if (ch === "'") {
      inSingle = true;
    } else if (ch === '#' && (i === 0 || raw[i - 1] === ' ' || raw[i - 1] === '\t')) {
      return raw.slice(0, i);
    }
  }
  return raw;
}

function preprocessLines(input: string): SourceLine[] {
  const rawLines = input.replace(/\r\n/g, '\n').split('\n');
  const out: SourceLine[] = [];
  for (let i = 0; i < rawLines.length; i++) {
    const lineNo = i + 1;
    const stripped = stripComment(rawLines[i]!).trimEnd();
    if (stripped.trim().length === 0) continue;
    if (stripped.trim() === '---' || stripped.trim() === '...') continue;

    let indent = 0;
    while (indent < stripped.length && stripped[indent] === ' ') {
      indent++;
    }
    if (stripped[indent] === '\t') {
      throw new YamlSyntaxError(lineNo, 'tabs are not allowed for YAML indentation');
    }
    out.push({
      lineNo,
      indent,
      content: stripped.slice(indent),
    });
  }
  return out;
}

/** Find unquoted top-level colon separating mapping key and value (`:` followed by space or EOL). */
function findMappingColon(text: string): number {
  let inSingle = false;
  let inDouble = false;
  let braceDepth = 0;
  let bracketDepth = 0;

  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    if (inDouble) {
      if (ch === '\\') {
        i++;
        continue;
      }
      if (ch === '"') inDouble = false;
      continue;
    }
    if (inSingle) {
      if (ch === "'") {
        if (text[i + 1] === "'") {
          i++;
          continue;
        }
        inSingle = false;
      }
      continue;
    }
    if (ch === '"') {
      inDouble = true;
    } else if (ch === "'") {
      inSingle = true;
    } else if (ch === '{') {
      braceDepth++;
    } else if (ch === '}') {
      braceDepth = Math.max(0, braceDepth - 1);
    } else if (ch === '[') {
      bracketDepth++;
    } else if (ch === ']') {
      bracketDepth = Math.max(0, bracketDepth - 1);
    } else if (ch === ':' && braceDepth === 0 && bracketDepth === 0) {
      const next = text[i + 1];
      if (next === undefined || next === ' ' || next === '\t') {
        return i;
      }
    }
  }
  return -1;
}

function unquoteKey(rawKey: string, lineNo: number): string {
  const trimmed = rawKey.trim();
  if (trimmed.length === 0) {
    throw new YamlSyntaxError(lineNo, 'empty mapping key');
  }
  if (
    (trimmed.startsWith('"') && trimmed.endsWith('"')) ||
    (trimmed.startsWith("'") && trimmed.endsWith("'"))
  ) {
    const val = parseScalar(trimmed, lineNo);
    return String(val);
  }
  return trimmed;
}

/** Split a comma-separated flow sequence/mapping body respecting quotes and nested brackets. */
function splitFlowElements(inner: string, lineNo: number): string[] {
  const items: string[] = [];
  let inSingle = false;
  let inDouble = false;
  let depth = 0;
  let start = 0;

  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i]!;
    if (inDouble) {
      if (ch === '\\') {
        i++;
        continue;
      }
      if (ch === '"') inDouble = false;
      continue;
    }
    if (inSingle) {
      if (ch === "'") {
        if (inner[i + 1] === "'") {
          i++;
          continue;
        }
        inSingle = false;
      }
      continue;
    }
    if (ch === '"') {
      inDouble = true;
    } else if (ch === "'") {
      inSingle = true;
    } else if (ch === '{' || ch === '[') {
      depth++;
    } else if (ch === '}' || ch === ']') {
      depth--;
      if (depth < 0) {
        throw new YamlSyntaxError(lineNo, `unexpected '${ch}' in flow collection`);
      }
    } else if (ch === ',' && depth === 0) {
      items.push(inner.slice(start, i).trim());
      start = i + 1;
    }
  }

  if (inSingle || inDouble) {
    throw new YamlSyntaxError(lineNo, 'unterminated quoted string in flow collection');
  }
  if (depth !== 0) {
    throw new YamlSyntaxError(lineNo, 'unclosed bracket/brace in flow collection');
  }

  const tail = inner.slice(start).trim();
  if (tail.length > 0) {
    items.push(tail);
  }
  return items;
}

function parseFlowValue(text: string, lineNo: number): unknown {
  const trimmed = text.trim();
  if (trimmed.startsWith('{')) {
    if (!trimmed.endsWith('}')) {
      throw new YamlSyntaxError(lineNo, "unterminated flow mapping (missing '}')");
    }
    const inner = trimmed.slice(1, -1).trim();
    const obj: Record<string, unknown> = {};
    if (inner.length === 0) return obj;
    for (const entry of splitFlowElements(inner, lineNo)) {
      if (entry.length === 0) continue;
      const colonIdx = findMappingColon(entry);
      if (colonIdx < 0) {
        throw new YamlSyntaxError(lineNo, `expected 'key: value' inside flow mapping: '${entry}'`);
      }
      const key = unquoteKey(entry.slice(0, colonIdx), lineNo);
      const valText = entry.slice(colonIdx + 1).trim();
      obj[key] = valText.length === 0 ? null : parseScalarOrFlow(valText, lineNo);
    }
    return obj;
  }

  if (trimmed.startsWith('[')) {
    if (!trimmed.endsWith(']')) {
      throw new YamlSyntaxError(lineNo, "unterminated flow sequence (missing ']')");
    }
    const inner = trimmed.slice(1, -1).trim();
    if (inner.length === 0) return [];
    return splitFlowElements(inner, lineNo).map(el => parseScalarOrFlow(el, lineNo));
  }

  return parseScalar(trimmed, lineNo);
}

function parseScalarOrFlow(text: string, lineNo: number): unknown {
  const trimmed = text.trim();
  if (trimmed.startsWith('{') || trimmed.startsWith('[')) {
    return parseFlowValue(trimmed, lineNo);
  }
  return parseScalar(trimmed, lineNo);
}

function parseScalar(raw: string, lineNo: number): unknown {
  const s = raw.trim();
  if (s.length === 0 || s === 'null' || s === 'Null' || s === 'NULL' || s === '~') {
    return null;
  }
  if (s === 'true' || s === 'True' || s === 'TRUE') return true;
  if (s === 'false' || s === 'False' || s === 'FALSE') return false;

  if (s.startsWith('"')) {
    if (!s.endsWith('"') || s.length < 2) {
      throw new YamlSyntaxError(lineNo, 'unterminated double-quoted string');
    }
    try {
      return JSON.parse(s) as string;
    } catch {
      throw new YamlSyntaxError(lineNo, `invalid double-quoted string escape: ${s}`);
    }
  }

  if (s.startsWith("'")) {
    if (!s.endsWith("'") || s.length < 2) {
      throw new YamlSyntaxError(lineNo, 'unterminated single-quoted string');
    }
    return s.slice(1, -1).replace(/''/g, "'");
  }

  // Integer / floating-point number (strict decimal syntax, avoiding leading-zero strings like "0123")
  if (/^[+-]?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$/.test(s)) {
    const num = Number(s);
    if (Number.isFinite(num)) return num;
  }

  return s;
}

class YamlBlockParser {
  private readonly lines: SourceLine[];
  private idx = 0;

  constructor(lines: SourceLine[]) {
    this.lines = lines;
  }

  parseRoot(): unknown {
    if (this.lines.length === 0) return null;
    const first = this.lines[0]!;
    const val = this.parseNode(first.indent);
    if (this.idx < this.lines.length) {
      const extra = this.lines[this.idx]!;
      throw new YamlSyntaxError(extra.lineNo, `unexpected trailing content '${extra.content}'`);
    }
    return val;
  }

  private isSequenceLine(line: SourceLine): boolean {
    return line.content === '-' || line.content.startsWith('- ');
  }

  private parseNode(expectedIndent: number): unknown {
    const line = this.lines[this.idx];
    if (!line || line.indent < expectedIndent) {
      return null;
    }

    if (this.isSequenceLine(line)) {
      return this.parseSequence(line.indent);
    }

    if (line.content.startsWith('{') || line.content.startsWith('[')) {
      this.idx++;
      return parseFlowValue(line.content, line.lineNo);
    }

    if (findMappingColon(line.content) >= 0) {
      return this.parseMapping(line.indent);
    }

    this.idx++;
    return parseScalar(line.content, line.lineNo);
  }

  private parseSequence(seqIndent: number): unknown[] {
    const arr: unknown[] = [];

    while (this.idx < this.lines.length) {
      const line = this.lines[this.idx]!;
      if (line.indent < seqIndent) break;
      if (line.indent > seqIndent) {
        throw new YamlSyntaxError(
          line.lineNo,
          `unexpected indentation ${line.indent} in sequence (expected ${seqIndent})`,
        );
      }
      if (!this.isSequenceLine(line)) break;

      const afterDash = line.content.length > 1 ? line.content.slice(2).trimStart() : '';
      const dashValueIndent = line.indent + 2;
      this.idx++;

      if (afterDash.length === 0) {
        const next = this.lines[this.idx];
        if (!next || next.indent <= seqIndent) {
          arr.push(null);
        } else {
          arr.push(this.parseNode(next.indent));
        }
        continue;
      }

      // Check for inline mapping entry right after `- ` (e.g. `- at_s: 0.0`)
      if (!afterDash.startsWith('{') && !afterDash.startsWith('[')) {
        const colonIdx = findMappingColon(afterDash);
        if (colonIdx >= 0) {
          const obj: Record<string, unknown> = {};
          const key = unquoteKey(afterDash.slice(0, colonIdx), line.lineNo);
          const valText = afterDash.slice(colonIdx + 1).trim();
          if (valText.length > 0) {
            obj[key] = parseScalarOrFlow(valText, line.lineNo);
          } else {
            const next = this.lines[this.idx];
            if (next && next.indent > dashValueIndent) {
              obj[key] = this.parseNode(next.indent);
            } else {
              obj[key] = null;
            }
          }
          // Merge any subsequent sibling keys indented at `dashValueIndent` (or greater than `seqIndent`).
          const next = this.lines[this.idx];
          if (next && next.indent >= dashValueIndent) {
            this.parseMappingEntriesInto(obj, next.indent);
          }
          arr.push(obj);
          continue;
        }
      }

      arr.push(parseScalarOrFlow(afterDash, line.lineNo));
    }

    return arr;
  }

  private parseMapping(mapIndent: number): Record<string, unknown> {
    const obj: Record<string, unknown> = {};
    this.parseMappingEntriesInto(obj, mapIndent);
    return obj;
  }

  private parseMappingEntriesInto(obj: Record<string, unknown>, mapIndent: number): void {
    while (this.idx < this.lines.length) {
      const line = this.lines[this.idx]!;
      if (line.indent < mapIndent) break;
      if (line.indent > mapIndent) {
        throw new YamlSyntaxError(
          line.lineNo,
          `unexpected indentation ${line.indent} in mapping (expected ${mapIndent})`,
        );
      }
      if (this.isSequenceLine(line)) break;

      const colonIdx = findMappingColon(line.content);
      if (colonIdx < 0) {
        throw new YamlSyntaxError(line.lineNo, `expected 'key: value' mapping entry`);
      }

      const key = unquoteKey(line.content.slice(0, colonIdx), line.lineNo);
      const valText = line.content.slice(colonIdx + 1).trim();
      this.idx++;

      if (valText.length > 0) {
        obj[key] = parseScalarOrFlow(valText, line.lineNo);
      } else {
        const next = this.lines[this.idx];
        if (!next || next.indent < mapIndent) {
          obj[key] = null;
        } else if (next.indent === mapIndent && this.isSequenceLine(next)) {
          // YAML allows block sequence at the same indentation as its parent mapping key.
          obj[key] = this.parseSequence(next.indent);
        } else if (next.indent > mapIndent) {
          obj[key] = this.parseNode(next.indent);
        } else {
          obj[key] = null;
        }
      }
    }
  }
}

/**
 * Parse a YAML 1.2 subset document (including JSON) into plain JS values.
 */
export function parseYamlSubset(input: string): unknown {
  const trimmed = input.trim();
  if (trimmed.length === 0) {
    throw new YamlSyntaxError(1, 'empty YAML document');
  }
  if (trimmed.startsWith('{') || trimmed.startsWith('[')) {
    try {
      return JSON.parse(trimmed) as unknown;
    } catch {
      // Fall through to YAML flow parser (e.g., unquoted keys in flow YAML).
    }
  }
  const lines = preprocessLines(input);
  const parser = new YamlBlockParser(lines);
  return parser.parseRoot();
}

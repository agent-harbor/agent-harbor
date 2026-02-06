/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FileIcon -- File type icon component with extension-based detection.
 *
 * Features:
 * - File type detection based on extension
 * - SVG icons for common file types
 * - Fallback to generic file icon
 * - Optional Nerd Font support (when available)
 * - Consistent sizing across icon types
 *
 * **M14 Implementation**: File icons for READ/EDITED/DELETED cards.
 *
 * **Design Guidelines**:
 * - Icons sized to match text (w-4 h-4 default)
 * - Colors match file type colors used elsewhere
 * - Fallback ensures consistent appearance
 */

import { Show, type JSX, type Component, createMemo } from 'solid-js';
import { Dynamic } from 'solid-js/web';

// =============================================================================
// Types
// =============================================================================

/**
 * File type categories for icon mapping.
 */
export type FileType =
  | 'typescript'
  | 'javascript'
  | 'rust'
  | 'python'
  | 'json'
  | 'yaml'
  | 'toml'
  | 'markdown'
  | 'html'
  | 'css'
  | 'shell'
  | 'go'
  | 'ruby'
  | 'java'
  | 'c'
  | 'cpp'
  | 'csharp'
  | 'php'
  | 'swift'
  | 'kotlin'
  | 'lua'
  | 'sql'
  | 'graphql'
  | 'docker'
  | 'git'
  | 'lock'
  | 'image'
  | 'svg'
  | 'video'
  | 'audio'
  | 'archive'
  | 'pdf'
  | 'text'
  | 'config'
  | 'env'
  | 'folder'
  | 'unknown';

/**
 * Size variants for the icon.
 */
export type FileIconSize = 'xs' | 'sm' | 'md' | 'lg';

/**
 * Props for the FileIcon component.
 */
export interface FileIconProps {
  /** The file path or name to determine icon */
  path: string;
  /** Size of the icon (default: 'sm') */
  size?: FileIconSize;
  /** Additional class name */
  class?: string;
  /** Whether to use Nerd Font icons if available */
  useNerdFonts?: boolean;
}

// =============================================================================
// Constants
// =============================================================================

/** Size class mappings */
const SIZE_CLASSES: Record<FileIconSize, string> = {
  xs: 'w-3 h-3',
  sm: 'w-4 h-4',
  md: 'w-5 h-5',
  lg: 'w-6 h-6',
};

/** Extension to file type mapping */
const EXTENSION_MAP: Record<string, FileType> = {
  // TypeScript
  ts: 'typescript',
  tsx: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  // JavaScript
  js: 'javascript',
  jsx: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  // Rust
  rs: 'rust',
  // Python
  py: 'python',
  pyw: 'python',
  pyi: 'python',
  // JSON
  json: 'json',
  jsonc: 'json',
  json5: 'json',
  // YAML
  yaml: 'yaml',
  yml: 'yaml',
  // TOML
  toml: 'toml',
  // Markdown
  md: 'markdown',
  mdx: 'markdown',
  markdown: 'markdown',
  // HTML
  html: 'html',
  htm: 'html',
  // CSS
  css: 'css',
  scss: 'css',
  sass: 'css',
  less: 'css',
  // Shell
  sh: 'shell',
  bash: 'shell',
  zsh: 'shell',
  fish: 'shell',
  // Go
  go: 'go',
  // Ruby
  rb: 'ruby',
  erb: 'ruby',
  // Java
  java: 'java',
  jar: 'java',
  // C
  c: 'c',
  h: 'c',
  // C++
  cpp: 'cpp',
  cc: 'cpp',
  cxx: 'cpp',
  hpp: 'cpp',
  hxx: 'cpp',
  // C#
  cs: 'csharp',
  // PHP
  php: 'php',
  // Swift
  swift: 'swift',
  // Kotlin
  kt: 'kotlin',
  kts: 'kotlin',
  // Lua
  lua: 'lua',
  // SQL
  sql: 'sql',
  // GraphQL
  graphql: 'graphql',
  gql: 'graphql',
  // Docker
  dockerfile: 'docker',
  // Images
  png: 'image',
  jpg: 'image',
  jpeg: 'image',
  gif: 'image',
  webp: 'image',
  ico: 'image',
  bmp: 'image',
  // SVG
  svg: 'svg',
  // Video
  mp4: 'video',
  webm: 'video',
  mov: 'video',
  avi: 'video',
  mkv: 'video',
  // Audio
  mp3: 'audio',
  wav: 'audio',
  ogg: 'audio',
  flac: 'audio',
  // Archives
  zip: 'archive',
  tar: 'archive',
  gz: 'archive',
  rar: 'archive',
  '7z': 'archive',
  // PDF
  pdf: 'pdf',
  // Text
  txt: 'text',
  log: 'text',
  // Lock files
  lock: 'lock',
  // Env files
  env: 'env',
};

/** Filename to file type mapping (for special files) */
const FILENAME_MAP: Record<string, FileType> = {
  dockerfile: 'docker',
  'docker-compose.yml': 'docker',
  'docker-compose.yaml': 'docker',
  '.gitignore': 'git',
  '.gitattributes': 'git',
  '.gitmodules': 'git',
  '.env': 'env',
  '.env.local': 'env',
  '.env.development': 'env',
  '.env.production': 'env',
  'package.json': 'json',
  'tsconfig.json': 'config',
  'jsconfig.json': 'config',
  '.eslintrc': 'config',
  '.eslintrc.json': 'config',
  '.prettierrc': 'config',
  '.prettierrc.json': 'config',
  'cargo.toml': 'config',
  'cargo.lock': 'lock',
  'package-lock.json': 'lock',
  'yarn.lock': 'lock',
  'pnpm-lock.yaml': 'lock',
  'flake.nix': 'config',
  'flake.lock': 'lock',
};

/** File type to color mapping */
const FILE_TYPE_COLORS: Record<FileType, string> = {
  typescript: 'text-blue-400',
  javascript: 'text-yellow-400',
  rust: 'text-orange-400',
  python: 'text-green-400',
  json: 'text-yellow-300',
  yaml: 'text-pink-400',
  toml: 'text-orange-300',
  markdown: 'text-gray-400',
  html: 'text-red-400',
  css: 'text-purple-400',
  shell: 'text-green-300',
  go: 'text-cyan-400',
  ruby: 'text-red-500',
  java: 'text-orange-500',
  c: 'text-blue-500',
  cpp: 'text-blue-600',
  csharp: 'text-purple-500',
  php: 'text-indigo-400',
  swift: 'text-orange-400',
  kotlin: 'text-purple-400',
  lua: 'text-blue-300',
  sql: 'text-cyan-300',
  graphql: 'text-pink-500',
  docker: 'text-blue-400',
  git: 'text-orange-500',
  lock: 'text-gray-500',
  image: 'text-green-400',
  svg: 'text-yellow-500',
  video: 'text-pink-400',
  audio: 'text-purple-400',
  archive: 'text-yellow-600',
  pdf: 'text-red-500',
  text: 'text-gray-400',
  config: 'text-gray-400',
  env: 'text-yellow-500',
  folder: 'text-blue-400',
  unknown: 'text-gray-400',
};

/** Nerd Font icons for file types (optional, requires Nerd Fonts installed) */
const NERD_FONT_ICONS: Record<FileType, string> = {
  typescript: '\ue628', // nf-seti-typescript
  javascript: '\ue781', // nf-dev-javascript
  rust: '\ue7a8', // nf-dev-rust
  python: '\ue73c', // nf-dev-python
  json: '\ue60b', // nf-seti-json
  yaml: '\ue6a1', // nf-seti-yml
  toml: '\ue615', // nf-seti-config
  markdown: '\ue73e', // nf-dev-markdown
  html: '\ue736', // nf-dev-html5
  css: '\ue749', // nf-dev-css3
  shell: '\ue795', // nf-dev-terminal
  go: '\ue626', // nf-seti-go2
  ruby: '\ue739', // nf-dev-ruby
  java: '\ue738', // nf-dev-java
  c: '\ue61e', // nf-seti-c
  cpp: '\ue61d', // nf-seti-cpp
  csharp: '\uf81a', // nf-mdi-language_csharp
  php: '\ue73d', // nf-dev-php
  swift: '\ue755', // nf-dev-swift
  kotlin: '\ue634', // nf-seti-kotlin
  lua: '\ue620', // nf-seti-lua
  sql: '\ue706', // nf-dev-database
  graphql: '\ue662', // nf-seti-graphql
  docker: '\ue7b0', // nf-dev-docker
  git: '\ue702', // nf-dev-git
  lock: '\uf023', // nf-fa-lock
  image: '\uf03e', // nf-fa-image
  svg: '\uf1c5', // nf-fa-file_image_o
  video: '\uf03d', // nf-fa-video_camera
  audio: '\uf028', // nf-fa-volume_up
  archive: '\uf187', // nf-fa-archive
  pdf: '\uf1c1', // nf-fa-file_pdf_o
  text: '\uf15c', // nf-fa-file_text_o
  config: '\ue615', // nf-seti-config
  env: '\uf462', // nf-oct-key
  folder: '\uf07b', // nf-fa-folder
  unknown: '\uf15b', // nf-fa-file_o
};

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Extracts the filename from a path.
 *
 * @param path - The file path
 * @returns The filename portion
 */
function getFilename(path: string): string {
  const parts = path.split('/');
  return parts[parts.length - 1]?.toLowerCase() ?? '';
}

/**
 * Extracts the file extension from a path.
 *
 * @param path - The file path
 * @returns The file extension (without dot)
 */
function getExtension(path: string): string {
  const filename = getFilename(path);
  const lastDot = filename.lastIndexOf('.');
  if (lastDot === -1 || lastDot === filename.length - 1) {
    return '';
  }
  return filename.slice(lastDot + 1).toLowerCase();
}

/**
 * Determines the file type from a path.
 *
 * @param path - The file path
 * @returns The detected file type
 */
export function getFileType(path: string): FileType {
  const filename = getFilename(path);
  const extension = getExtension(path);

  // Check filename first for special files
  if (FILENAME_MAP[filename]) {
    return FILENAME_MAP[filename];
  }

  // Check extension
  if (extension && EXTENSION_MAP[extension]) {
    return EXTENSION_MAP[extension];
  }

  // Check if directory (ends with /)
  if (path.endsWith('/')) {
    return 'folder';
  }

  return 'unknown';
}

/**
 * Gets the color class for a file type.
 *
 * @param fileType - The file type
 * @returns Tailwind color class
 */
export function getFileTypeColor(fileType: FileType): string {
  return FILE_TYPE_COLORS[fileType];
}

// =============================================================================
// SVG Icon Components
// =============================================================================

/**
 * Generic file icon SVG.
 */
const GenericFileIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="none"
    stroke="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
    />
  </svg>
);

/**
 * Code file icon SVG (for programming languages).
 */
const CodeFileIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="none"
    stroke="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M10 20l4-16m4 4l4 4-4 4M6 16l-4-4 4-4"
    />
  </svg>
);

/**
 * Configuration file icon SVG.
 */
const ConfigFileIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="none"
    stroke="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M10.325 4.317c.426-1.756 2.924-1.756 3.35 0a1.724 1.724 0 002.573 1.066c1.543-.94 3.31.826 2.37 2.37a1.724 1.724 0 001.065 2.572c1.756.426 1.756 2.924 0 3.35a1.724 1.724 0 00-1.066 2.573c.94 1.543-.826 3.31-2.37 2.37a1.724 1.724 0 00-2.572 1.065c-.426 1.756-2.924 1.756-3.35 0a1.724 1.724 0 00-2.573-1.066c-1.543.94-3.31-.826-2.37-2.37a1.724 1.724 0 00-1.065-2.572c-1.756-.426-1.756-2.924 0-3.35a1.724 1.724 0 001.066-2.573c-.94-1.543.826-3.31 2.37-2.37.996.608 2.296.07 2.572-1.065z"
    />
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M15 12a3 3 0 11-6 0 3 3 0 016 0z"
    />
  </svg>
);

/**
 * Markdown file icon SVG.
 */
const MarkdownFileIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="none"
    stroke="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
    />
    <text
      x="12"
      y="15"
      font-size="6"
      fill="currentColor"
      text-anchor="middle"
      font-weight="bold"
    >
      M
    </text>
  </svg>
);

/**
 * Image file icon SVG.
 */
const ImageFileIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="none"
    stroke="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M4 16l4.586-4.586a2 2 0 012.828 0L16 16m-2-2l1.586-1.586a2 2 0 012.828 0L20 14m-6-6h.01M6 20h12a2 2 0 002-2V6a2 2 0 00-2-2H6a2 2 0 00-2 2v12a2 2 0 002 2z"
    />
  </svg>
);

/**
 * Lock file icon SVG.
 */
const LockFileIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="none"
    stroke="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M12 15v2m-6 4h12a2 2 0 002-2v-6a2 2 0 00-2-2H6a2 2 0 00-2 2v6a2 2 0 002 2zm10-10V7a4 4 0 00-8 0v4h8z"
    />
  </svg>
);

/**
 * Folder icon SVG.
 */
const FolderIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="none"
    stroke="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path
      stroke-linecap="round"
      stroke-linejoin="round"
      stroke-width="2"
      d="M3 7v10a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-6l-2-2H5a2 2 0 00-2 2z"
    />
  </svg>
);

/**
 * Git icon SVG.
 */
const GitIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path d="M21.62 11.11l-8.73-8.73a1.31 1.31 0 00-1.78 0l-1.81 1.81 2.3 2.3a1.56 1.56 0 011.97 1.99l2.21 2.21a1.56 1.56 0 11-.93.86l-2.07-2.07v5.45a1.56 1.56 0 11-1.28-.05V9.25a1.56 1.56 0 01-.85-2.04L8.43 4.99l-6.05 6.05a1.31 1.31 0 000 1.78l8.73 8.73a1.31 1.31 0 001.78 0l8.73-8.73a1.31 1.31 0 000-1.72z" />
  </svg>
);

/**
 * Docker icon SVG.
 */
const DockerIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path d="M13.983 11.078h2.119a.186.186 0 00.186-.185V9.006a.186.186 0 00-.186-.186h-2.119a.186.186 0 00-.185.186v1.887c0 .102.083.185.185.185zm-2.954-5.43h2.118a.186.186 0 00.186-.186V3.574a.186.186 0 00-.186-.185h-2.118a.186.186 0 00-.185.185v1.888c0 .102.082.186.185.186zm0 2.716h2.118a.187.187 0 00.186-.186V6.29a.186.186 0 00-.186-.185h-2.118a.186.186 0 00-.185.185v1.887c0 .103.082.186.185.186zm-2.93 0h2.12a.186.186 0 00.184-.186V6.29a.185.185 0 00-.185-.185H8.1a.185.185 0 00-.185.185v1.887c0 .103.083.186.185.186zm-2.964 0h2.119a.186.186 0 00.185-.186V6.29a.186.186 0 00-.185-.185H5.136a.186.186 0 00-.186.185v1.887c0 .103.084.186.186.186zm5.893 2.715h2.118a.186.186 0 00.186-.186V9.006a.186.186 0 00-.186-.186h-2.118a.186.186 0 00-.185.186v1.887c0 .102.082.185.185.185zm-2.93 0h2.12a.185.185 0 00.184-.185V9.006a.185.185 0 00-.184-.186h-2.12a.185.185 0 00-.184.186v1.887c0 .102.083.185.185.185zm-2.964 0h2.119a.185.185 0 00.185-.185V9.006a.185.185 0 00-.185-.186h-2.12a.186.186 0 00-.185.186v1.887c0 .102.084.185.186.185zm-2.92 0h2.12a.185.185 0 00.184-.185V9.006a.185.185 0 00-.184-.186H2.17a.185.185 0 00-.184.186v1.887c0 .102.083.185.185.185zM23.763 9.89c-.065-.051-.672-.51-1.954-.51-.338.001-.676.03-1.01.087-.248-1.7-1.653-2.53-1.716-2.566l-.344-.199-.226.327c-.284.438-.49.922-.612 1.43-.23.97-.09 1.882.403 2.661-.595.332-1.55.413-1.744.42H.751a.751.751 0 00-.75.748 11.376 11.376 0 00.692 4.062c.545 1.428 1.355 2.48 2.41 3.124 1.18.723 3.1 1.137 5.275 1.137.983.003 1.963-.086 2.93-.266a12.248 12.248 0 003.823-1.389c.98-.567 1.86-1.288 2.61-2.136 1.252-1.418 1.998-2.997 2.553-4.4h.221c1.372 0 2.215-.549 2.68-1.009.309-.293.55-.65.707-1.046l.098-.288z" />
  </svg>
);

/**
 * Rust icon SVG (simplified crab logo).
 */
const RustIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path d="M23.835 11.703l-1.008-.622a13.683 13.683 0 00-.088-.879l.792-.792a.251.251 0 00-.053-.391l-.834-.51a9.893 9.893 0 00-.241-.844l.547-.938a.251.251 0 00-.127-.37l-.926-.343a8.067 8.067 0 00-.375-.781l.275-1.041a.251.251 0 00-.195-.311l-.97-.175a7.986 7.986 0 00-.497-.686l-.011-1.076a.251.251 0 00-.254-.25l-.99.025a11.334 11.334 0 00-.598-.564l-.288-1.038a.251.251 0 00-.305-.178l-.952.217a9.889 9.889 0 00-.685-.415l-.556-.93a.251.251 0 00-.345-.096l-.858.393a11.108 11.108 0 00-.754-.255l-.789-.772a.251.251 0 00-.367-.011l-.709.549a10.264 10.264 0 00-.801-.085l-.976-.567a.251.251 0 00-.367.083l-.516.698a11.25 11.25 0 00-.823.084l-1.098-.312a.251.251 0 00-.327.165l-.298.846a10.973 10.973 0 00-.789.261l-1.145-.005a.251.251 0 00-.263.241l-.067.962a8.993 8.993 0 00-.704.453l-1.095.303a.251.251 0 00-.175.319l.175.945a8.707 8.707 0 00-.583.633l-.964.596a.251.251 0 00-.073.359l.408.87a11.013 11.013 0 00-.432.771l-.763.848a.251.251 0 00.031.374l.621.62a12.71 12.71 0 00-.267.867l-.503 1.039a.251.251 0 00.131.339l.801.335c-.054.296-.094.595-.119.895l-.198 1.17a.251.251 0 00.223.292l.864.048c.004.308.024.614.058.918l.124 1.225a.251.251 0 00.299.225l.868-.195c.07.296.154.59.252.88l.437 1.2a.251.251 0 00.36.134l.809-.42c.141.27.297.532.466.785l.738 1.08a.251.251 0 00.4.024l.679-.612c.211.227.433.444.667.65l1.004.858a.251.251 0 00.377-.09l.484-.763c.274.169.558.322.85.459l1.23.547a.251.251 0 00.32-.156l.252-.87c.312.086.629.154.95.205l1.387.157a.251.251 0 00.285-.223l.015-.914c.336-.01.671-.039 1.004-.084l1.46-.277a.251.251 0 00.202-.289l-.22-.9a11.636 11.636 0 00.991-.354l1.433-.602a.251.251 0 00.104-.339l-.445-.82c.29-.186.57-.387.838-.6l1.303-.913a.251.251 0 00.007-.375l-.639-.686c.247-.243.48-.499.7-.768l1.08-1.17a.251.251 0 00-.088-.393l-.798-.49c.17-.293.326-.596.467-.907l.777-1.353a.251.251 0 00-.173-.378l-.905-.252c.086-.327.156-.66.21-.994l.41-1.446a.251.251 0 00-.251-.316l-.947.014a9.326 9.326 0 00-.063-1.013z" />
  </svg>
);

/**
 * TypeScript icon SVG.
 */
const TypeScriptIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path d="M1.125 0C.502 0 0 .502 0 1.125v21.75C0 23.498.502 24 1.125 24h21.75c.623 0 1.125-.502 1.125-1.125V1.125C24 .502 23.498 0 22.875 0zm17.363 9.75c.612 0 1.154.037 1.627.111a6.38 6.38 0 011.306.34v2.458a3.95 3.95 0 00-.643-.361 5.093 5.093 0 00-.717-.26 5.453 5.453 0 00-1.426-.2c-.3 0-.573.028-.819.086a2.1 2.1 0 00-.623.242c-.17.104-.3.229-.393.374a.888.888 0 00-.14.49c0 .196.053.373.156.529.104.156.252.304.443.444s.423.276.696.41c.273.135.582.274.926.416.47.197.892.407 1.266.628.374.222.695.473.963.753.268.279.472.598.614.957.142.359.214.776.214 1.253 0 .657-.125 1.21-.373 1.656a3.033 3.033 0 01-1.012 1.085 4.38 4.38 0 01-1.487.596c-.566.12-1.163.18-1.79.18a9.916 9.916 0 01-1.84-.164 5.544 5.544 0 01-1.512-.493v-2.63a5.033 5.033 0 003.237 1.2c.333 0 .624-.03.872-.09.249-.06.456-.144.623-.25.166-.108.29-.234.373-.38a1.023 1.023 0 00-.074-1.089 2.12 2.12 0 00-.537-.5 5.597 5.597 0 00-.807-.444 27.72 27.72 0 00-1.007-.436c-.918-.383-1.602-.852-2.053-1.405-.45-.553-.676-1.222-.676-2.005 0-.614.123-1.141.369-1.582.246-.441.58-.804 1.004-1.089a4.494 4.494 0 011.47-.629 7.536 7.536 0 011.77-.201zm-15.113.188h9.563v2.166H9.506v9.646H6.789v-9.646H3.375z" />
  </svg>
);

/**
 * Python icon SVG.
 */
const PythonIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path d="M14.25.18l.9.2.73.26.59.3.45.32.34.34.25.34.16.33.1.3.04.26.02.2-.01.13V8.5l-.05.63-.13.55-.21.46-.26.38-.3.31-.33.25-.35.19-.35.14-.33.1-.3.07-.26.04-.21.02H8.77l-.69.05-.59.14-.5.22-.41.27-.33.32-.27.35-.2.36-.15.37-.1.35-.07.32-.04.27-.02.21v3.06H3.17l-.21-.03-.28-.07-.32-.12-.35-.18-.36-.26-.36-.36-.35-.46-.32-.59-.28-.73-.21-.88-.14-1.05-.05-1.23.06-1.22.16-1.04.24-.87.32-.71.36-.57.4-.44.42-.33.42-.24.4-.16.36-.1.32-.05.24-.01h.16l.06.01h8.16v-.83H6.18l-.01-2.75-.02-.37.05-.34.11-.31.17-.28.25-.26.31-.23.38-.2.44-.18.51-.15.58-.12.64-.1.71-.06.77-.04.84-.02 1.27.05zm-6.3 1.98l-.23.33-.08.41.08.41.23.34.33.22.41.09.41-.09.33-.22.23-.34.08-.41-.08-.41-.23-.33-.33-.22-.41-.09-.41.09zm13.09 3.95l.28.06.32.12.35.18.36.27.36.35.35.47.32.59.28.73.21.88.14 1.04.05 1.23-.06 1.23-.16 1.04-.24.86-.32.71-.36.57-.4.45-.42.33-.42.24-.4.16-.36.09-.32.05-.24.02-.16-.01h-8.22v.82h5.84l.01 2.76.02.36-.05.34-.11.31-.17.29-.25.25-.31.24-.38.2-.44.17-.51.15-.58.13-.64.09-.71.07-.77.04-.84.01-1.27-.04-1.07-.14-.9-.2-.73-.25-.59-.3-.45-.33-.34-.34-.25-.34-.16-.33-.1-.3-.04-.25-.02-.2.01-.13v-5.34l.05-.64.13-.54.21-.46.26-.38.3-.32.33-.24.35-.2.35-.14.33-.1.3-.06.26-.04.21-.02.13-.01h5.84l.69-.05.59-.14.5-.21.41-.28.33-.32.27-.35.2-.36.15-.36.1-.35.07-.32.04-.28.02-.21V6.07h2.09l.14.01zm-6.47 14.25l-.23.33-.08.41.08.41.23.33.33.23.41.08.41-.08.33-.23.23-.33.08-.41-.08-.41-.23-.33-.33-.23-.41-.08-.41.08z" />
  </svg>
);

/**
 * JavaScript icon SVG.
 */
const JavaScriptIcon: Component<{ class?: string }> = (props) => (
  <svg
    class={props.class}
    fill="currentColor"
    viewBox="0 0 24 24"
    aria-hidden="true"
  >
    <path d="M0 0h24v24H0V0zm22.034 18.276c-.175-1.095-.888-2.015-3.003-2.873-.736-.345-1.554-.585-1.797-1.14-.091-.33-.105-.51-.046-.705.15-.646.915-.84 1.515-.66.39.12.75.42.976.9 1.034-.676 1.034-.676 1.755-1.125-.27-.42-.404-.601-.586-.78-.63-.705-1.469-1.065-2.834-1.034l-.705.089c-.676.165-1.32.525-1.71 1.005-1.14 1.291-.811 3.541.569 4.471 1.365 1.02 3.361 1.244 3.616 2.205.24 1.17-.87 1.545-1.966 1.41-.811-.18-1.26-.586-1.755-1.336l-1.83 1.051c.21.48.45.689.81 1.109 1.74 1.756 6.09 1.666 6.871-1.004.029-.09.24-.705.074-1.65l.046.067zm-8.983-7.245h-2.248c0 1.938-.009 3.864-.009 5.805 0 1.232.063 2.363-.138 2.711-.33.689-1.18.601-1.566.48-.396-.196-.597-.466-.83-.855-.063-.105-.11-.196-.127-.196l-1.825 1.125c.305.63.75 1.172 1.324 1.517.855.51 2.004.675 3.207.405.783-.226 1.458-.691 1.811-1.411.51-.93.402-2.07.397-3.346.012-2.054 0-4.109 0-6.179l.004-.056z" />
  </svg>
);

// =============================================================================
// Icon Renderer
// =============================================================================

/**
 * Maps file type to the appropriate SVG icon component.
 */
function getIconComponent(fileType: FileType): Component<{ class?: string }> {
  switch (fileType) {
    case 'typescript':
      return TypeScriptIcon;
    case 'javascript':
      return JavaScriptIcon;
    case 'rust':
      return RustIcon;
    case 'python':
      return PythonIcon;
    case 'docker':
      return DockerIcon;
    case 'git':
      return GitIcon;
    case 'lock':
      return LockFileIcon;
    case 'image':
    case 'svg':
      return ImageFileIcon;
    case 'folder':
      return FolderIcon;
    case 'config':
    case 'env':
      return ConfigFileIcon;
    case 'markdown':
      return MarkdownFileIcon;
    case 'json':
    case 'yaml':
    case 'toml':
    case 'html':
    case 'css':
    case 'shell':
    case 'go':
    case 'ruby':
    case 'java':
    case 'c':
    case 'cpp':
    case 'csharp':
    case 'php':
    case 'swift':
    case 'kotlin':
    case 'lua':
    case 'sql':
    case 'graphql':
      return CodeFileIcon;
    default:
      return GenericFileIcon;
  }
}

// =============================================================================
// Component
// =============================================================================

/**
 * FileIcon component for displaying file type icons.
 *
 * Features:
 * - Automatic file type detection from path/extension
 * - Colored icons based on file type
 * - Multiple size variants
 * - Optional Nerd Font support
 */
export const FileIcon: Component<FileIconProps> = (props) => {
  const size = () => props.size ?? 'sm';
  const sizeClass = () => SIZE_CLASSES[size()];

  const fileType = createMemo(() => getFileType(props.path));
  const colorClass = () => getFileTypeColor(fileType());
  const iconComponent = () => getIconComponent(fileType());

  const combinedClass = () => `${sizeClass()} ${colorClass()} ${props.class ?? ''}`;

  return (
    <Show
      when={props.useNerdFonts}
      fallback={<Dynamic component={iconComponent()} class={combinedClass()} />}
    >
      {/* Nerd Font version */}
      <span
        class={`${sizeClass()} ${colorClass()} ${props.class ?? ''} font-mono flex items-center justify-center`}
        aria-hidden="true"
        data-testid="file-icon-nerd"
      >
        {NERD_FONT_ICONS[fileType()]}
      </span>
    </Show>
  );
};

// =============================================================================
// Exports
// =============================================================================

export default FileIcon;

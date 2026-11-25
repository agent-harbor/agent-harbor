/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M14: FileIcon Component Tests
 *
 * Comprehensive test suite for the FileIcon component covering:
 * - File type detection from extensions
 * - File type detection from special filenames
 * - Color assignment
 * - Size variants
 * - Fallback behavior
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';

import {
  FileIcon,
  getFileType,
  getFileTypeColor,
} from '@agent-harbor/webui-shared/components/common/FileIcon/FileIcon';

describe('M14: FileIcon Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('File Type Detection (getFileType)', () => {
    describe('Programming Languages', () => {
      it('detects TypeScript files', () => {
        expect(getFileType('app.ts')).toBe('typescript');
        expect(getFileType('component.tsx')).toBe('typescript');
        expect(getFileType('src/utils/helper.mts')).toBe('typescript');
      });

      it('detects JavaScript files', () => {
        expect(getFileType('script.js')).toBe('javascript');
        expect(getFileType('component.jsx')).toBe('javascript');
        expect(getFileType('module.mjs')).toBe('javascript');
      });

      it('detects Rust files', () => {
        expect(getFileType('main.rs')).toBe('rust');
        expect(getFileType('src/lib.rs')).toBe('rust');
      });

      it('detects Python files', () => {
        expect(getFileType('script.py')).toBe('python');
        expect(getFileType('types.pyi')).toBe('python');
      });

      it('detects Go files', () => {
        expect(getFileType('main.go')).toBe('go');
      });

      it('detects Ruby files', () => {
        expect(getFileType('app.rb')).toBe('ruby');
      });

      it('detects Java files', () => {
        expect(getFileType('Main.java')).toBe('java');
      });

      it('detects C/C++ files', () => {
        expect(getFileType('main.c')).toBe('c');
        expect(getFileType('header.h')).toBe('c');
        expect(getFileType('app.cpp')).toBe('cpp');
        expect(getFileType('header.hpp')).toBe('cpp');
      });
    });

    describe('Configuration Files', () => {
      it('detects JSON files', () => {
        expect(getFileType('config.json')).toBe('json');
        expect(getFileType('settings.jsonc')).toBe('json');
      });

      it('detects YAML files', () => {
        expect(getFileType('config.yaml')).toBe('yaml');
        expect(getFileType('docker-compose.yml')).toBe('docker');
      });

      it('detects TOML files', () => {
        expect(getFileType('Cargo.toml')).toBe('config');
        expect(getFileType('config.toml')).toBe('toml');
      });
    });

    describe('Special Filenames', () => {
      it('detects Dockerfile', () => {
        expect(getFileType('Dockerfile')).toBe('docker');
        expect(getFileType('dockerfile')).toBe('docker');
      });

      it('detects Docker Compose files', () => {
        expect(getFileType('docker-compose.yml')).toBe('docker');
        expect(getFileType('docker-compose.yaml')).toBe('docker');
      });

      it('detects Git files', () => {
        expect(getFileType('.gitignore')).toBe('git');
        expect(getFileType('.gitattributes')).toBe('git');
      });

      it('detects environment files', () => {
        expect(getFileType('.env')).toBe('env');
        expect(getFileType('.env.local')).toBe('env');
        expect(getFileType('.env.development')).toBe('env');
      });

      it('detects lock files', () => {
        expect(getFileType('package-lock.json')).toBe('lock');
        expect(getFileType('yarn.lock')).toBe('lock');
        expect(getFileType('Cargo.lock')).toBe('lock');
      });
    });

    describe('Markup and Documentation', () => {
      it('detects Markdown files', () => {
        expect(getFileType('README.md')).toBe('markdown');
        expect(getFileType('docs/guide.mdx')).toBe('markdown');
      });

      it('detects HTML files', () => {
        expect(getFileType('index.html')).toBe('html');
        expect(getFileType('page.htm')).toBe('html');
      });

      it('detects CSS files', () => {
        expect(getFileType('styles.css')).toBe('css');
        expect(getFileType('styles.scss')).toBe('css');
        expect(getFileType('styles.sass')).toBe('css');
      });
    });

    describe('Media Files', () => {
      it('detects image files', () => {
        expect(getFileType('photo.png')).toBe('image');
        expect(getFileType('photo.jpg')).toBe('image');
        expect(getFileType('photo.jpeg')).toBe('image');
        expect(getFileType('photo.gif')).toBe('image');
        expect(getFileType('photo.webp')).toBe('image');
      });

      it('detects SVG files', () => {
        expect(getFileType('icon.svg')).toBe('svg');
      });

      it('detects video files', () => {
        expect(getFileType('video.mp4')).toBe('video');
        expect(getFileType('video.webm')).toBe('video');
      });

      it('detects audio files', () => {
        expect(getFileType('audio.mp3')).toBe('audio');
        expect(getFileType('audio.wav')).toBe('audio');
      });

      it('detects archive files', () => {
        expect(getFileType('archive.zip')).toBe('archive');
        expect(getFileType('archive.tar')).toBe('archive');
        expect(getFileType('archive.gz')).toBe('archive');
      });

      it('detects PDF files', () => {
        expect(getFileType('document.pdf')).toBe('pdf');
      });
    });

    describe('Edge Cases', () => {
      it('returns unknown for unrecognized extensions', () => {
        expect(getFileType('file.xyz')).toBe('unknown');
        expect(getFileType('file.custom')).toBe('unknown');
      });

      it('handles files without extensions', () => {
        expect(getFileType('Makefile')).toBe('unknown');
      });

      it('handles paths with directories', () => {
        expect(getFileType('/home/user/project/src/main.rs')).toBe('rust');
        expect(getFileType('src/components/App.tsx')).toBe('typescript');
      });

      it('detects folders', () => {
        expect(getFileType('src/')).toBe('folder');
        expect(getFileType('components/')).toBe('folder');
      });
    });
  });

  describe('File Type Colors (getFileTypeColor)', () => {
    it('returns correct color for TypeScript', () => {
      expect(getFileTypeColor('typescript')).toBe('text-[var(--lane-5)]');
    });

    it('returns correct color for JavaScript', () => {
      expect(getFileTypeColor('javascript')).toBe('text-[var(--lane-3)]');
    });

    it('returns correct color for Rust', () => {
      expect(getFileTypeColor('rust')).toBe('text-cmd-var');
    });

    it('returns correct color for Python', () => {
      expect(getFileTypeColor('python')).toBe('text-[var(--lane-4)]');
    });

    it('returns gray for unknown types', () => {
      expect(getFileTypeColor('unknown')).toBe('text-secondary');
    });
  });

  describe('Component Rendering', () => {
    it('renders an SVG icon', () => {
      render(() => <FileIcon path="app.ts" />);

      // Should render the TypeScript icon SVG
      const icon = document.querySelector('svg');
      expect(icon).toBeTruthy();
    });

    it('applies size classes', () => {
      render(() => <FileIcon path="app.ts" size="lg" />);

      const icon = document.querySelector('svg');
      expect(icon?.classList.contains('w-6')).toBe(true);
      expect(icon?.classList.contains('h-6')).toBe(true);
    });

    it('applies correct color class for TypeScript', () => {
      render(() => <FileIcon path="app.ts" />);

      const icon = document.querySelector('svg');
      expect(icon?.classList.contains('text-[var(--lane-5)]')).toBe(true);
    });

    it('applies correct color class for Rust', () => {
      render(() => <FileIcon path="main.rs" />);

      const icon = document.querySelector('svg');
      expect(icon?.classList.contains('text-cmd-var')).toBe(true);
    });

    it('applies custom class', () => {
      render(() => <FileIcon path="app.ts" class="custom-class" />);

      const icon = document.querySelector('svg');
      expect(icon?.classList.contains('custom-class')).toBe(true);
    });
  });

  describe('Nerd Font Support', () => {
    it('renders Nerd Font icon when useNerdFonts is true', () => {
      render(() => <FileIcon path="app.ts" useNerdFonts />);

      const nerdIcon = screen.getByTestId('file-icon-nerd');
      expect(nerdIcon).toBeTruthy();
    });

    it('renders SVG icon when useNerdFonts is false', () => {
      render(() => <FileIcon path="app.ts" useNerdFonts={false} />);

      const svg = document.querySelector('svg');
      expect(svg).toBeTruthy();
      expect(screen.queryByTestId('file-icon-nerd')).toBeFalsy();
    });
  });
});

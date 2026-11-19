/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import { createRoot } from 'solid-js';

import {
  attachmentsNote,
  createComposerAttachments,
  type VoiceRecorder,
} from '../composer-attachments';

describe('the composer attachments', () => {
  it('adds files, records clips, removes and clears; the note names them', async () => {
    const recorder: VoiceRecorder = {
      start: async () => ({
        stop: async () => ({ name: 'voice-1.wav', sizeBytes: 64_044, durationMs: 2000 }),
      }),
    };
    await createRoot(async dispose => {
      const vm = createComposerAttachments(recorder);
      expect(vm.canRecord).toBe(true);
      vm.addFiles([{ name: 'a.png', size: 2048 }]);
      await vm.toggleRecording();
      expect(vm.recording()).toBe(true);
      await vm.toggleRecording();
      expect(vm.recording()).toBe(false);
      expect(vm.attachments().map(a => [a.name, a.kind])).toEqual([
        ['a.png', 'file'],
        ['voice-1.wav', 'voice'],
      ]);
      expect(attachmentsNote(vm.attachments())).toBe(
        'Attached (names only, the files were not uploaded): a.png (2.0 KB), voice-1.wav (voice, 2 s)',
      );
      vm.remove(vm.attachments()[0]!.id);
      expect(vm.attachments()).toHaveLength(1);
      vm.clear();
      expect(attachmentsNote(vm.attachments())).toBe('');
      dispose();
    });
  });

  it('says why recording failed, and has no microphone without a recorder', async () => {
    await createRoot(async dispose => {
      const refused = createComposerAttachments({
        start: async () => {
          throw new Error('Permission denied');
        },
      });
      await refused.toggleRecording();
      expect(refused.error()).toBe('Permission denied');
      expect(createComposerAttachments(undefined).canRecord).toBe(false);
      dispose();
    });
  });
});

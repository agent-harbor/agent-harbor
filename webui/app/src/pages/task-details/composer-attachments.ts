/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the task page's composer attaches to the next message (the operator,
 * 2026-11-19: the instructions card's bottom row has "attach files and record
 * a voice message"): files the viewer picked, and voice clips recorded with
 * the injected {@link VoiceRecorder}. A ViewModel over its service (WTA-AREQ10):
 * production records from the microphone, Storybook and tests from a stand-in.
 *
 * The prompt route (`POST /api/v1/sessions/{id}/prompt`) takes text only, so a
 * sent message names its attachments in a trailing line ({@link
 * attachmentsNote}); uploading them is a follow-up of the REST service.
 */

import { createSignal, type Accessor } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/** A recorded clip. */
export interface VoiceClip {
  name: string;
  sizeBytes: number;
  durationMs: number;
}

/** A recording in progress: stopping it yields the clip (null: nothing was heard). */
export interface VoiceRecording {
  stop(): Promise<VoiceClip | null>;
}

/** Records a voice message. */
export interface VoiceRecorder {
  /** Starts recording; rejects when the microphone is unavailable or refused. */
  start(): Promise<VoiceRecording>;
}

export interface ComposerAttachment {
  id: string;
  name: string;
  sizeBytes: number;
  kind: 'file' | 'voice';
  /** A voice clip's length. */
  durationMs?: number;
}

/** A size's figure and unit: bytes under 1 KB, else KB or MB with one decimal. */
function sizeParts(bytes: number): { size: string; unit: 'B' | 'KB' | 'MB' } {
  if (bytes < 1024) return { size: String(bytes), unit: 'B' };
  if (bytes < 1024 * 1024) return { size: (bytes / 1024).toFixed(1), unit: 'KB' };
  return { size: (bytes / (1024 * 1024)).toFixed(1), unit: 'MB' };
}

/** A size as the chips show it, in the viewer's language. */
export function formatAttachmentSize(bytes: number): string {
  const { size, unit } = sizeParts(bytes);
  switch (unit) {
    case 'B':
      return format(t({ comment: 'A file size in bytes, abbreviated' })`${size} B`);
    case 'KB':
      return format(t({ comment: 'A file size in kilobytes, abbreviated' })`${size} KB`);
    case 'MB':
      return format(t({ comment: 'A file size in megabytes, abbreviated' })`${size} MB`);
  }
}

/** A size as the note sent to the agent words it: English, like the rest of the prompt. */
function promptAttachmentSize(bytes: number): string {
  const { size, unit } = sizeParts(bytes);
  return `${size} ${unit}`;
}

/**
 * The line a sent message carries for its attachments ('' when none). It is
 * part of the prompt the agent reads, so it stays English (specs/Localization.md
 * § Never-localized outputs).
 */
export function attachmentsNote(attachments: readonly ComposerAttachment[]): string {
  if (attachments.length === 0) return '';
  const names = attachments.map(a =>
    a.kind === 'voice' && a.durationMs !== undefined
      ? `${a.name} (voice, ${Math.round(a.durationMs / 1000)} s)`
      : `${a.name} (${promptAttachmentSize(a.sizeBytes)})`,
  );
  return `Attached (names only, the files were not uploaded): ${names.join(', ')}`;
}

export interface ComposerAttachmentsVM {
  attachments: Accessor<readonly ComposerAttachment[]>;
  /** Attaches files the viewer picked or dropped. */
  addFiles(files: readonly { name: string; size: number }[]): void;
  remove(id: string): void;
  /** Empties the list (after a send). */
  clear(): void;
  /** Whether a voice message is being recorded. */
  recording: Accessor<boolean>;
  /** Whether recording is possible here (a recorder was injected). */
  canRecord: boolean;
  /** Starts recording, or stops and attaches the clip. */
  toggleRecording(): Promise<void>;
  /** Why the last recording failed (null: it did not). */
  error: Accessor<string | null>;
}

export function createComposerAttachments(voice: VoiceRecorder | undefined): ComposerAttachmentsVM {
  const [attachments, setAttachments] = createSignal<readonly ComposerAttachment[]>([]);
  const [recording, setRecording] = createSignal<VoiceRecording | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  let next = 0;
  const add = (item: Omit<ComposerAttachment, 'id'>) =>
    setAttachments(list => [...list, { ...item, id: `attachment-${++next}` }]);
  return {
    attachments,
    addFiles: files => {
      for (const file of files) add({ name: file.name, sizeBytes: file.size, kind: 'file' });
    },
    remove: id => setAttachments(list => list.filter(a => a.id !== id)),
    clear: () => setAttachments([]),
    recording: () => recording() !== null,
    canRecord: voice !== undefined,
    toggleRecording: async () => {
      if (!voice) return;
      setError(null);
      const current = recording();
      if (current) {
        setRecording(null);
        try {
          const clip = await current.stop();
          if (clip) add({ ...clip, kind: 'voice' });
        } catch (e) {
          setError(e instanceof Error ? e.message : String(e));
        }
        return;
      }
      try {
        setRecording(await voice.start());
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    },
    error,
  };
}

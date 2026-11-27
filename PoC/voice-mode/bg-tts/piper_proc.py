# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Piper as a separate process: the GPL boundary of the Bulgarian TTS service.

Piper's engine, piper-tts (https://github.com/OHF-Voice/piper1-gpl), is
GPL-3.0-or-later (https://www.gnu.org/licenses/gpl-3.0.html), and it
phonemizes with espeak-ng, also GPL-3.0
(https://github.com/espeak-ng/espeak-ng/blob/master/COPYING). This module
never imports it. It runs piper-tts's own, unmodified command-line program
(`piper`) as a child process and talks to it through pipes and files, the
way any program runs another (the GPL FAQ on "aggregate" and separate
programs communicating at arm's length:
https://www.gnu.org/licenses/gpl-faq.html#MereAggregation). The container
installs piper-tts in a venv of its own (Dockerfile), so the service's
interpreter cannot import it at all.

The protocol is the CLI's own, as piper-tts 1.8.0 implements it
(piper/__main__.py): with `--output-dir DIR`, the program reads text from
stdin one line at a time, writes each line's speech to a new WAV file in DIR
and logs "Wrote <path>" on stderr. One child stays up (loading the voice
takes about 0.3 s, which would otherwise come before every sentence); one
line is in flight at a time; the WAV is read and deleted. A line that never
comes back within the timeout, or a child that exits, ends that request with
an error and the child is replaced.

Never run `piper` without `--output-dir`, `--output-file` or
`--output-raw`: with none of them it plays the audio on the host's speakers
when ffplay is installed (piper/__main__.py, AudioPlayer).
"""

from __future__ import annotations

import asyncio
import contextlib
import os
import re
import shutil
import tempfile
import wave
from pathlib import Path

WROTE = re.compile(r"Wrote (?P<path>.+\.wav)\s*$")
# Environment the child keeps: nothing else from ours (no credentials, no proxies).
ENV_KEEP = ("PATH", "HOME", "LANG", "LC_ALL", "TMPDIR", "SYSTEMROOT")


class PiperError(RuntimeError):
    pass


def one_line(text: str) -> str:
    """The text as one stdin line: the CLI reads one utterance per line and skips empty lines.
    Text with no letter or digit is nothing to say: piper-tts 1.8.0's CLI exits on it (its WAV
    writer is closed with no audio, "# channels not specified"), so it is never sent."""
    line = " ".join(text.split())
    return line if any(ch.isalnum() for ch in line) else ""


class PiperProcess:
    """One long-lived `piper` child; `synthesize(text)` -> (PCM16 mono bytes, sample rate)."""

    def __init__(self, piper_bin: str, model: str | os.PathLike, config: str | os.PathLike | None = None,
                 work_dir: str | os.PathLike | None = None, timeout: float = 30.0, extra_args=()):
        self.piper_bin = piper_bin
        self.model, self.config = str(model), str(config) if config else f"{model}.json"
        self.timeout = timeout
        self.extra_args = list(extra_args)
        self._own_dir = work_dir is None
        self.out_dir = Path(work_dir or tempfile.mkdtemp(prefix="piper-out-"))
        self.proc: asyncio.subprocess.Process | None = None
        self._wrote: asyncio.Queue[str] = asyncio.Queue()
        self._stderr_tail: list[str] = []
        self._reader: asyncio.Task | None = None
        self._lock = asyncio.Lock()
        self.starts = 0  # how many children were started (a replaced child counts again)

    @property
    def pid(self) -> int | None:
        return self.proc.pid if self.proc is not None else None

    def argv(self) -> list[str]:
        return [self.piper_bin, "--model", self.model, "--config", self.config,
                "--output-dir", str(self.out_dir), "--output-dir-naming", "timestamp", *self.extra_args]

    async def start(self) -> None:
        if self.proc is not None and self.proc.returncode is None:
            return
        if not shutil.which(self.piper_bin) and not Path(self.piper_bin).is_file():
            raise PiperError(f"no piper program at {self.piper_bin!r}")
        self.out_dir.mkdir(parents=True, exist_ok=True)
        env = {k: os.environ[k] for k in ENV_KEEP if k in os.environ}
        env["PYTHONUNBUFFERED"] = "1"
        self._wrote = asyncio.Queue()
        self.proc = await asyncio.create_subprocess_exec(
            *self.argv(), stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.PIPE, env=env, cwd=str(self.out_dir))
        self.starts += 1
        self._reader = asyncio.create_task(self._read_stderr(self.proc))

    async def _read_stderr(self, proc) -> None:
        while True:
            raw = await proc.stderr.readline()
            if not raw:
                return
            line = raw.decode("utf-8", "replace").rstrip()
            m = WROTE.search(line)
            if m:
                await self._wrote.put(m.group("path"))
            else:
                self._stderr_tail = (self._stderr_tail + [line])[-20:]

    async def stop(self) -> None:
        """End the child (ours: started by start()), and remove our temporary output directory."""
        proc, self.proc = self.proc, None
        if proc is not None and proc.returncode is None:
            with contextlib.suppress(ProcessLookupError, BrokenPipeError, ConnectionResetError):
                proc.stdin.close()
            try:
                await asyncio.wait_for(proc.wait(), 3)
            except asyncio.TimeoutError:
                with contextlib.suppress(ProcessLookupError):
                    proc.kill()
                await proc.wait()
        if self._reader is not None:
            self._reader.cancel()
            await asyncio.gather(self._reader, return_exceptions=True)
            self._reader = None
        if self._own_dir:
            shutil.rmtree(self.out_dir, ignore_errors=True)

    async def synthesize(self, text: str) -> tuple[bytes, int]:
        """The speech for `text` as PCM16 mono and its sample rate; empty text gives no audio."""
        line = one_line(text)
        if not line:
            return b"", 0
        async with self._lock:
            await self.start()
            proc = self.proc
            try:
                proc.stdin.write(line.encode("utf-8") + b"\n")
                await proc.stdin.drain()
                waiting = asyncio.ensure_future(self._wrote.get())
                exited = asyncio.ensure_future(proc.wait())
                done, _ = await asyncio.wait({waiting, exited}, timeout=self.timeout,
                                             return_when=asyncio.FIRST_COMPLETED)
                exited.cancel()
                if waiting not in done:
                    waiting.cancel()
                    why = "exited" if proc.returncode is not None else f"gave nothing in {self.timeout:.0f} s"
                    tail = " | ".join(self._stderr_tail[-3:])
                    await self.stop()  # the next request starts a fresh child
                    raise PiperError(f"piper {why}" + (f": {tail}" if tail else ""))
                path = Path(waiting.result())
            except (BrokenPipeError, ConnectionResetError) as e:
                await self.stop()
                raise PiperError(f"piper's stdin closed: {e}") from e
        try:
            with wave.open(str(path), "rb") as w:
                if w.getsampwidth() != 2 or w.getnchannels() != 1:
                    raise PiperError(f"piper wrote {w.getnchannels()} channel(s) of {w.getsampwidth() * 8}-bit audio")
                return w.readframes(w.getnframes()), w.getframerate()
        except (wave.Error, EOFError) as e:
            raise PiperError(f"piper wrote an unreadable WAV: {e}") from e
        finally:
            with contextlib.suppress(FileNotFoundError):
                path.unlink()

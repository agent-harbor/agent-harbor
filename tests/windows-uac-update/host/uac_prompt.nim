# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

## Reading UAC's prompt from OCR'd text, and typing into it with key names.
## Pure functions, so `t_uac_prompt.nim` tests them without a VM.
##
## The prompt (consent.exe, Windows 10 and 11) reads, top to bottom:
##
##   User Account Control
##   Do you want to allow this app to make changes to your device?
##   <program name>
##   Verified publisher: <signer's name>        (or "Publisher: Unknown")
##   File origin: <origin>
##   Show more details
##   [for a standard user: "To continue, enter an admin username and
##    password." and the account's password field]
##   Yes   No
##
## OCR returns words with their line and block numbers (GuiAssert's
## `OcrWord`); `ocrLines` joins them into lines in reading order, and
## `readPrompt` finds the prompt in those lines.

import std/[algorithm, json, options, strutils, tables]

type
  OcrToken* = object
    ## The part of an OCR word this module needs (GuiAssert's ``OcrWord``
    ## carries more).
    text*: string
    blockNum*: int
    lineNum*: int
    x*, y*: int
    h*: int                 ## the word box's height

  PromptFacts* = object
    found*: bool            ## the question is on screen
    credentials*: bool      ## it asks for an administrator's credentials
    programName*: string    ## the line after the question
    publisher*: string      ## after "Verified publisher:", or "" when unverified
    verified*: bool         ## "Verified publisher:", not "Publisher: Unknown"
    fileOrigin*: string     ## after "File origin:"
    lines*: seq[string]     ## every OCR line, for the evidence

const
  Question* = "do you want to allow this app to make changes"
  CredentialsHint* = "enter an admin"

proc ocrLines*(tokens: openArray[OcrToken]): seq[string] =
  ## Words grouped into lines by position, each line ordered left to right,
  ## the lines top to bottom. A word joins the line above when its vertical
  ## centre lies within half the taller box's height of that line's centre.
  ##
  ## Not by tesseract's (block, line) numbers: its line numbers restart in
  ## every paragraph, and GuiAssert's OcrWord carries no paragraph number,
  ## so two paragraphs' first lines would merge (seen on the real prompt).
  var ws: seq[OcrToken]
  for t in tokens:
    if t.text.strip().len > 0: ws.add(t)
  ws.sort(proc (a, b: OcrToken): int = cmp(a.y * 2 + a.h, b.y * 2 + b.h))
  var rows: seq[seq[OcrToken]]
  var centre2, height: int   # twice the current line's centre, its height
  for w in ws:
    let c2 = w.y * 2 + w.h
    if rows.len > 0 and abs(c2 - centre2) <= max(max(height, w.h), 1):
      rows[^1].add(w)
      height = max(height, w.h)
    else:
      rows.add(@[w])
      centre2 = c2
      height = w.h
  for row in rows:
    var r = row
    r.sort(proc (a, b: OcrToken): int = cmp(a.x, b.x))
    var parts: seq[string]
    for w in r: parts.add(w.text.strip())
    result.add(parts.join(" "))

proc normalized(s: string): string =
  ## Lower case, single spaces, and the characters OCR confuses in this
  ## prompt's typeface folded together.
  result = s.toLowerAscii().multiReplace(("’", "'"), ("|", "l"))
  result = result.splitWhitespace().join(" ")

proc afterLabel(line, label: string): string =
  ## The text after "<label>:" in the line, or "" when the line has no such
  ## label. OCR sometimes drops the colon or doubles a space.
  let n = normalized(line)
  let i = n.find(label)
  if i < 0: return ""
  var rest = line.strip()
  # Cut at the same position in the original (case-preserving) line: find
  # the label case-insensitively there too.
  let j = rest.toLowerAscii().find(label)
  if j < 0: return ""
  rest = rest[j + label.len .. ^1].strip()
  if rest.startsWith(":"): rest = rest[1 .. ^1].strip()
  rest

proc readPrompt*(lines: openArray[string]): PromptFacts =
  ## Finds the prompt's facts in OCR lines; ``found`` is false when the
  ## question is not among them.
  result.lines = @lines
  # The question, on one line or wrapped onto the next (Windows 11 wraps it
  # after "make" at 100% scaling). ``q`` is the line it ends on.
  var q = -1
  for i, line in lines:
    if Question in normalized(line):
      q = i
      break
    if i + 1 < lines.len and Question in normalized(line & " " & lines[i + 1]):
      q = i + 1
      break
  if q < 0: return
  result.found = true
  for i, line in lines:
    let n = normalized(line)
    if CredentialsHint in n: result.credentials = true
    if "verified publisher" in n and result.publisher.len == 0:
      result.publisher = afterLabel(line, "verified publisher")
      result.verified = true
    elif n.startsWith("publisher") and result.publisher.len == 0 and not result.verified:
      result.publisher = afterLabel(line, "publisher")
    if "file origin" in n and result.fileOrigin.len == 0:
      result.fileOrigin = afterLabel(line, "file origin")
  # The program name: the first line after the question that is none of the
  # labelled lines (the question may wrap onto a second line, ending "?").
  var i = q + 1
  if i < lines.len and not normalized(lines[q]).endsWith("?") and
      normalized(lines[i]).endsWith("?"):
    inc i
  while i < lines.len:
    let n = normalized(lines[i])
    if n.len > 0 and "publisher" notin n and "file origin" notin n and
        "show more details" notin n and not n.endsWith("?"):
      result.programName = lines[i].strip()
      break
    inc i

proc publisherMatches*(ocr, expected: string): bool =
  ## Whether the publisher OCR read is the expected name. Compared without
  ## case and spacing: the typeface and scaling can change both.
  normalized(ocr).replace(" ", "") == normalized(expected).replace(" ", "")

# ---------------------------------------------------------------------------
# Keys
# ---------------------------------------------------------------------------

proc keysForChar*(c: char): seq[string] =
  ## The Linux input key names (as `virsh send-key` takes them, its default
  ## codeset) that type ``c`` on a US layout: one chord, with KEY_LEFTSHIFT
  ## where the character needs it. Raises ValueError for a character with
  ## no key.
  ## https://libvirt.org/manpages/virkeycode-linux.html
  const shifted = {'!': '1', '@': '2', '#': '3', '$': '4', '%': '5', '^': '6',
                   '&': '7', '*': '8', '(': '9', ')': '0', '_': '-', '+': '='}.toTable
  const named = {'-': "KEY_MINUS", '=': "KEY_EQUAL", '.': "KEY_DOT",
                 ',': "KEY_COMMA", '/': "KEY_SLASH", ' ': "KEY_SPACE"}.toTable
  case c
  of 'a'..'z': @["KEY_" & $c.toUpperAscii()]
  of 'A'..'Z': @["KEY_LEFTSHIFT", "KEY_" & $c]
  of '0'..'9': @["KEY_" & $c]
  else:
    if c in shifted: @["KEY_LEFTSHIFT"] & keysForChar(shifted[c])
    elif c in named: @[named[c]]
    else: raise newException(ValueError, "no key types the character with code " & $ord(c))

proc chordsForText*(text: string): seq[seq[string]] =
  ## One chord per character.
  for c in text: result.add(keysForChar(c))

# ---------------------------------------------------------------------------
# Seeing the prompt without OCR
# ---------------------------------------------------------------------------

proc parsePpm(data: string): tuple[w, h, offset: int] =
  ## The width, height and pixel offset of a binary PPM (P6, maxval 255),
  ## the format `virsh screenshot` writes for a ``.ppm`` path.
  ## https://netpbm.sourceforge.net/doc/ppm.html
  if not data.startsWith("P6"):
    raise newException(ValueError, "not a binary PPM (P6)")
  var fields: seq[int]
  var i = 2
  while fields.len < 3:
    if i >= data.len: raise newException(ValueError, "truncated PPM header")
    let c = data[i]
    if c == '#':
      while i < data.len and data[i] != '\n': inc i
    elif c in Whitespace:
      inc i
    elif c in Digits:
      var v = 0
      while i < data.len and data[i] in Digits:
        v = v * 10 + (ord(data[i]) - ord('0'))
        inc i
      fields.add(v)
    else:
      raise newException(ValueError, "bad PPM header")
  if fields[2] != 255: raise newException(ValueError, "PPM maxval is not 255")
  inc i  # the single whitespace after maxval
  if data.len < i + fields[0] * fields[1] * 3:
    raise newException(ValueError, "truncated PPM pixels")
  (fields[0], fields[1], i)

proc meanLuma(data: string, w, offset, x0, y0, x1, y1: int): float =
  ## Mean Rec. 601 luma over the rectangle [x0, x1) x [y0, y1).
  var sum = 0.0
  for y in y0 ..< y1:
    for x in x0 ..< x1:
      let p = offset + (y * w + x) * 3
      sum += 0.299 * ord(data[p]).float + 0.587 * ord(data[p + 1]).float +
             0.114 * ord(data[p + 2]).float
  sum / float((x1 - x0) * (y1 - y0))

proc looksLikeSecureDesktopPrompt*(ppm: string): bool =
  ## Whether a screenshot shows UAC's prompt on the secure desktop: the
  ## secure desktop dims the wallpaper (the top-right corner's luma about 50
  ## on the test VM, against about 160 on the normal desktop and under 15
  ## under a dark window) around the prompt's white body in the centre.
  ## A cheap test, so the host can answer before the prompt times out; the
  ## prompt's text is then read by OCR from the same frame and asserted.
  let (w, h, off) = parsePpm(ppm)
  let cw = max(w div 20, 1)
  let ch = max(h div 20, 1)
  let corner = meanLuma(ppm, w, off, w - 2 * cw, ch, w - cw, 2 * ch)
  let centre = meanLuma(ppm, w, off, w div 2 - cw, h div 2 - ch, w div 2 + cw, h div 2 + ch)
  corner >= 25.0 and corner <= 110.0 and centre >= 200.0

proc credentialKeys*(lines: openArray[string],
                     known: openArray[(string, string)]): (string, seq[seq[string]]) =
  ## The account and the chords that answer a standard user's prompt, from
  ## what the prompt shows. ``known`` is the administrators whose passwords
  ## the host holds, in order of preference. The prompt preselects one
  ## administrator (its name alone on a line, or as COMPUTER\name, its
  ## password field focused): if it is a known one, type its password and
  ## Enter. With a user name field instead, type the first known account's
  ## name, Tab, its password, Enter. Anything else raises ValueError and types
  ## nothing: a password never goes to an account it does not belong to.
  for (user, password) in known:
    let u = user.toLowerAscii()
    for line in lines:
      let n = normalized(line)
      if n == u or n.endsWith("\\" & u):
        return (user, chordsForText(password) & @[@["KEY_ENTER"]])
  for line in lines:
    let n = normalized(line)
    if "user name" in n or n == "username":
      let (user, password) = known[0]
      return (user, chordsForText(user) & @[@["KEY_TAB"]] & chordsForText(password) & @[@["KEY_ENTER"]])
  raise newException(ValueError, "the prompt preselects no administrator whose password the host holds, and shows no user name field")

proc looksLikeMsiName*(programName: string): bool =
  ## Whether the program the prompt names is a Windows Installer package:
  ## Windows names it by its installer-cache copy, `<hex>.msi`. Its last
  ## word must end in "msi" after at least three characters. OCR is not
  ## trusted with the rest: it drops the dot ("94e33msi"), misreads hex
  ## digits ("sddfamsi" for 8ddfa.msi) and reads the icon as a stray word in
  ## front; the publisher check is the strict one.
  let words = programName.toLowerAscii().splitWhitespace()
  if words.len == 0: return false
  let w = words[^1]
  w.endsWith("msi") and w.strip(chars = {'.'}).len >= 6

# ---------------------------------------------------------------------------
# A prompt that goes away without an answer
# ---------------------------------------------------------------------------

type
  ConsentState* = enum
    cwWaiting   ## consent.exe has not been seen yet
    cwRunning   ## consent.exe runs: a prompt is up (or held back)
    cwClosed    ## it exited after the answer was sent: the prompt closed
    cwVanished  ## it exited before any answer: Windows cancelled the prompt

  ConsentWatch* = object
    ## Follows consent.exe across samples, so the host fails at once when a
    ## prompt goes away unanswered (Windows cancels one after about two
    ## minutes) instead of waiting out its own prompt timeout.
    seen*: bool
    answered*: bool    ## set by the caller once it has sent the answer

proc observe*(w: var ConsentWatch, consentRunning: bool): ConsentState =
  ## One sample of whether consent.exe runs.
  if consentRunning:
    w.seen = true
    return cwRunning
  if not w.seen: return cwWaiting
  if w.answered: cwClosed else: cwVanished

proc stepMsiexecExitCode*(resultJson: string): Option[int] =
  ## msiexec's exit code from a step's record (guest/user-step.ps1's
  ## result.json): ``msiexecExitCode`` for the install step,
  ## ``apply.finished.msiexecExitCode`` for an update. None when the record
  ## is missing, unreadable or has none yet.
  var text = resultJson
  if text.startsWith("\xEF\xBB\xBF"): text = text[3 .. ^1]
  if text.strip().len == 0: return none(int)
  try:
    let j = parseJson(text)
    if j.hasKey("msiexecExitCode") and j["msiexecExitCode"].kind == JInt:
      return some(j["msiexecExitCode"].getInt)
    let apply = j{"apply"}
    if apply != nil and apply.kind == JObject:
      let fin = apply{"finished"}
      if fin != nil and fin.kind == JObject and fin{"msiexecExitCode"} != nil and
          fin["msiexecExitCode"].kind == JInt:
        return some(fin["msiexecExitCode"].getInt)
  except JsonParsingError:
    discard
  none(int)

proc vanishedMessage*(step: string, msiexecExitCode: Option[int]): string =
  ## The failure the host reports when a prompt vanished unanswered.
  step & ": consent.exe was seen and has exited, and no answer was sent: " &
    "the prompt was cancelled without one (msiexec exit code " &
    (if msiexecExitCode.isSome: $msiexecExitCode.get else: "not known yet") & ")"

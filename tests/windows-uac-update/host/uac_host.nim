# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

## windows_uac_update (BPP-M2u row (k); specs/Packaging.md, "Windows
## Updates"): a per-machine update of Agent Harbor asks UAC through Windows
## Installer's own prompt for our signed package, on the secure desktop;
## declining it leaves the old version installed and running, and accepting
## it upgrades in place. Driven from a Linux host, with gosti's libvirt
## backend, against a disposable Windows 11 VM.
##
## Design approved by Zahary Karadjov, 2026-11-29
## (bpp-answers-2026-11-29-uac-3.md): a warm gosti snapshot; the real
## secure-desktop prompt, read by screenshot and OCR and answered with
## virtual keystrokes; no security setting lowered. The limits approved with
## it: it does not prove other UAC policies, the real publisher name (a test
## certificate until a signed release candidate), or reading other than by
## OCR. The spec text describing the check (Packaging.md, "Windows
## Updates") and BPP-M2u row (k) were approved by him as written, also on
## 2026-11-29 (bpp-answers-2026-11-29-uac-5.md).
##
## Key input decided by Zahary Karadjov, 2026-11-29
## (bpp-answers-2026-11-29-uac-4.md): keep `virsh send-key` through gosti's
## exported `checkedVirsh` passthrough, isolated in `sendChord`, and switch
## to gosti's own method once gosti-pm adds it (see below).
##
## What it proves:
##   - an update started unelevated, by the logged-on user, really asks UAC:
##     the helper does not bypass consent;
##   - the prompt is Windows Installer's, on the secure desktop as end users
##     see it, for a package with "Verified publisher: <the signer's name>",
##     which must equal the simple name Get-AuthenticodeSignature reports for
##     the MSI's signer;
##   - No leaves N installed and running again from the same directory, and
##     the helper records msiexec's 1602 or 1625 in last-result.json (which
##     one is recorded: the spec leaves it open); the relaunched app reads
##     and removes that record (it reports the cancellation);
##   - Yes installs N+1 into the same directory, which then runs.
##
## What it does not prove:
##   - the prompt is read by OCR (tesseract, through GuiAssert's ocr module)
##     from the VM's screen, and answered with virtual hardware input (the
##     VM's PS/2 keyboard), not by a person's eyes and hands. The prompt is
##     the real one, on the real secure desktop: no UAC policy is changed.
##     The moment to answer is decided without OCR (consent.exe runs, and the
##     frame shows the secure desktop's dimmed layout), because Windows
##     cancels an unanswered prompt sooner than OCR finishes on a loaded
##     host; the frame answered on is then read by OCR and asserted on.
##   - behaviour under other UAC policies (UAC off, "elevate without
##     prompting", a domain's policy): the baseline sets Windows' defaults.
##   - the production certificate's publisher name: with the throwaway test
##     certificate the prompt shows "Agent Harbor E2E Test". A run that shows
##     the real name needs a signed release candidate.
##   - the program name the prompt shows. Windows Installer names the
##     package by its cache copy (C:\Windows\Installer\<random>.msi, e.g.
##     "faa12.msi" on the first run), not by the product, so the test records
##     the name and checks only that it is an .msi.
##   - the app's own Help > Install action and its confirmation ("Windows
##     will ask for administrator approval"): the packaged app's Electron
##     fuses turn off the inspector a test would drive it with. The test
##     account's step runs the helper's contract exactly as the app does
##     (guest/user-step.ps1); electron-app/src/main/__tests__/
##     windows-updater.test.ts covers the app's side.
##   - `ah.exe --version`: the test MSIs carry no ah.exe; the version is read
##     from Windows Installer and from the running Agent Harbor.exe's image.
##
## One behaviour this test found: a prompt requested by a process that is not
## in the foreground (here the scheduled task's; for a user, an app they
## switched away from) is not shown: Windows flashes a UAC shield button on
## the taskbar until it is activated. The host activates it as a user would,
## from the keyboard (Win+T, End, Enter), before it reads the prompt, and only
## while consent.exe runs in the guest (asked over ssh). And one more: an
## unanswered prompt does not wait. On 2026-11-29 one was cancelled with no
## input about two minutes after it appeared (msiexec exit 1602), while the
## loaded host spent 90 s on a single OCR frame, so the host answers from the
## first frame that shows the prompt. When consent.exe exits before an
## answer was sent, the run fails at once and says so, with msiexec's exit
## code from the step's record (`ConsentWatch`, `vanishedMessage`).
##
## Commands:
##   baseline  boot a CoW overlay of the golden (gosti bootFromMedia), make
##             the two test accounts and autologon of --account
##             (guest/baseline.ps1), reboot to that account's desktop, take
##             the warm snapshot (gosti snapshotRunning).
##   run       restore the warm snapshot (gosti restoreSnapshot), copy the
##             MSIs, the test certificate, node.exe and the scripts in, run
##             the in-guest driver's steps (install N; update, declining;
##             update, accepting), answer each prompt from the host, collect
##             the evidence, and power the VM off. The next restore discards
##             everything the run wrote.
##   destroy   delete the warm snapshot, the domain and its overlays.
##
## Needs on the host: KVM, libvirt (qemu:///session works), virt-install,
## sshpass, tesseract, ffmpeg; the Windows golden (a cloudbase-init image whose
## `admin` account takes the password in $UAC_GUEST_ADMIN_PASSWORD over
## OpenSSH, and has PowerShell 7). Built with gosti and GuiAssert on the Nim
## path (host/build.sh).
##
## Key input goes through gosti's exported virsh passthrough
## (`checkedVirsh`, `virsh send-key`): gosti's backend contract has no
## keyboard-input method yet. That gap is proposed upstream in gosti-pm
## (issues/2026-11-29-gosti-has-no-guest-keyboard-input-and-restore-drops-the-ssh-forward.md);
## once gosti has the method, `sendChord` calls it instead.

import std/[json, os, options, osproc, parseopt, sequtils, strutils, tables, times]
import vm_harness/types
import vm_harness/backends/libvirt
import gui_assert/ocr
import ./uac_prompt

type
  Options = object
    command: string
    account: string
    stateDir: string        ## host directory: state.json, passwords
    golden: string
    uefiLoader: string
    uefiVars: string
    libvirtUri: string
    sshPort: int
    artifacts: string       ## the MSIs, signer.cer and node.exe
    scripts: string         ## the agent-harbor tests/ directory
    evidence: string
    promptTimeoutSec: int
    cpus: int
    memoryMB: int

  State = object
    domain: string
    snapshot: string
    account: string
    sshPort: int

  Runner = object
    opts: Options
    backend: LibvirtBackend
    vm: VmHandle
    log: File

const
  GuestPwsh = "C:\\pwsh\\pwsh.exe"
  GuestRoot = "C:\\ah-uac"
  VersionN = "0.6.900"
  VersionN1 = "0.6.901"

proc say(r: var Runner, msg: string) =
  let line = "[" & now().utc.format("HH:mm:ss") & "] " & msg
  echo line
  if r.log != nil:
    r.log.writeLine(line)
    r.log.flushFile()

proc guestPassword(): string =
  result = getEnv("UAC_GUEST_ADMIN_PASSWORD")
  if result.len == 0:
    raise newException(ValueError, "UAC_GUEST_ADMIN_PASSWORD must hold the golden's admin password")

proc newRunner(o: Options): Runner =
  result.opts = o
  result.backend = newLibvirtBackend(libvirtUri = o.libvirtUri, sshUser = "admin",
    sshPassword = guestPassword(), sshPort = o.sshPort, sshGuestOs = goWindows)

proc handleFor(r: Runner, domain: string): VmHandle =
  VmHandle(backend: r.backend, name: domain, baseline: "uac-baseline",
    ipAddress: some("127.0.0.1"), sshPort: r.opts.sshPort, sshUser: "admin",
    sshAuth: SshAuth(kind: saPassword, password: guestPassword()),
    extra: initTable[string, string]())

proc loadState(o: Options): State =
  let j = parseFile(o.stateDir / "state.json")
  State(domain: j["domain"].getStr, snapshot: j["snapshot"].getStr,
        account: j["account"].getStr, sshPort: j["sshPort"].getInt)

proc saveState(o: Options, s: State) =
  writeFile(o.stateDir / "state.json", $(%*{"domain": s.domain,
    "snapshot": s.snapshot, "account": s.account, "sshPort": s.sshPort}))

# ---------------------------------------------------------------------------
# Guest commands
# ---------------------------------------------------------------------------

proc guestExec(r: var Runner, argv: seq[string], timeoutSec = 900): ExecResult =
  result = r.backend.execInGuest(r.vm, initTable[string, string](), argv, timeoutSec = timeoutSec)
  r.say("guest: " & argv.join(" ") & " -> " & $result.exitCode)
  for l in (result.stdout & result.stderr).splitLines():
    if l.strip().len > 0 and "post-quantum" notin l and "store now" notin l and "pq.html" notin l:
      r.say("  | " & l)

proc driver(r: var Runner, action: string, extra: seq[string] = @[], timeoutSec = 2400): ExecResult =
  r.guestExec(@[GuestPwsh, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
    GuestRoot & "\\guest\\driver.ps1", "-Action", action, "-Account", r.opts.account,
    "-ThisIsADisposableVm", "-Node", GuestRoot & "\\node\\node.exe"] & extra, timeoutSec)

proc lastJson(output: string): JsonNode =
  for l in output.splitLines():
    let t = l.strip()
    if t.startsWith("{"):
      try: result = parseJson(t) except JsonParsingError: discard

proc waitSsh(r: var Runner, timeoutSec: int) =
  let deadline = epochTime() + timeoutSec.float
  while true:
    try:
      if r.backend.execInGuest(r.vm, initTable[string, string](), @["hostname"], timeoutSec = 30).exitCode == 0:
        return
    except CatchableError: discard
    if epochTime() > deadline:
      raise newException(IOError, "the guest did not answer ssh in " & $timeoutSec & " s")
    sleep(2000)

# ---------------------------------------------------------------------------
# The screen and the keyboard
# ---------------------------------------------------------------------------

proc sendChord(r: var Runner, keys: seq[string]) =
  ## Presses the keys together and releases them (`virsh send-key`, Linux
  ## key names). Through gosti's virsh passthrough: see the header.
  discard r.backend.checkedVirsh(@["send-key", r.vm.name] & keys)

proc screen(r: var Runner, path: string, capture = true): seq[string] =
  ## A screenshot (gosti captureScreenshot), unless ``capture`` is false and
  ## ``path`` is one already taken, and its OCR lines.
  if capture: r.backend.captureScreenshot(r.vm, path)
  var tokens: seq[OcrToken]
  for w in runOcr(path):
    tokens.add(OcrToken(text: w.text, blockNum: w.blockNum, lineNum: w.lineNum,
                        x: w.bbox[0], y: w.bbox[1], h: w.bbox[3]))
  result = ocrLines(tokens)
  writeFile(path & ".txt", result.join("\n") & "\n")

proc consentRunning(r: var Runner): bool =
  ## Whether UAC's consent.exe runs in the guest (asked over ssh, as the
  ## guest's administrator).
  try:
    let q = r.backend.execInGuest(r.vm, initTable[string, string](),
      @["tasklist", "/fi", "imagename eq consent.exe", "/fo", "csv", "/nh"], timeoutSec = 60)
    result = "consent.exe" in q.stdout.toLowerAscii()
  except CatchableError:
    result = false

proc promptOnScreen(r: var Runner, frame: string): bool =
  ## Takes a frame (PNG) and tells whether it shows the prompt on the secure
  ## desktop. `virsh screenshot` writes PNG whatever the file name says
  ## (libvirt 12.2), so the frame is converted to a binary PPM with ffmpeg
  ## for `looksLikeSecureDesktopPrompt`, and the PPM is removed.
  r.backend.captureScreenshot(r.vm, frame)
  let ppm = frame & ".ppm"
  let ffmpeg = findExe("ffmpeg")
  if ffmpeg.len == 0: raise newException(IOError, "ffmpeg is not on PATH")
  let rc = execCmd(quoteShellCommand([ffmpeg, "-loglevel", "error", "-y", "-i", frame,
                                      "-f", "image2", "-c:v", "ppm", ppm]))
  if rc != 0: raise newException(IOError, "ffmpeg could not convert " & frame)
  try: result = looksLikeSecureDesktopPrompt(readFile(ppm))
  finally: removeFile(ppm)

type PromptRecord = object
  facts: PromptFacts
  frame: string
  activated: bool
  answeredWith: seq[string]
  closed: bool
  waitedSec: float

proc ocrFacts(r: var Runner, frame: string): PromptFacts =
  ## The prompt's text, read by OCR from a saved frame.
  readPrompt(r.screen(frame, capture = false))

proc stepExitCode(r: var Runner, step: string): Option[int] =
  ## msiexec's exit code from the step's record in the guest, waiting up to
  ## 60 s for the step to write it (msiexec returns soon after a prompt is
  ## cancelled). None when it is not there by then.
  let path = GuestRoot & "\\exchange\\" & step & "\\result.json"
  let until = epochTime() + 60
  while true:
    try:
      let q = r.backend.execInGuest(r.vm, initTable[string, string](),
        @[GuestPwsh, "-NoProfile", "-Command",
          "Get-Content -Raw -LiteralPath '" & path & "' -ErrorAction SilentlyContinue"], timeoutSec = 60)
      result = stepMsiexecExitCode(q.stdout)
    except CatchableError:
      result = none(int)
    if result.isSome or epochTime() > until: return
    sleep(5000)

proc pressAnswer(r: var Runner, answer: string, credentialLines: seq[string],
                 adminPassword: string): seq[string] =
  ## The prompt's buttons have access keys (Alt+Y, Alt+N). A standard user's
  ## prompt (``credentialLines`` not empty: its OCR lines) is accepted with
  ## the credentials of the administrator it preselects, when the host holds
  ## them (`credentialKeys`); Enter is then its default button (Yes).
  if answer == "decline":
    r.sendChord(@["KEY_LEFTALT", "KEY_N"])
    return @["KEY_LEFTALT+KEY_N"]
  if credentialLines.len > 0:
    # The administrators whose passwords the host holds: the test's own
    # uac-admin first, then the golden's admin (the account the host's ssh
    # uses). Windows preselects one of them; on the test VM it was admin.
    let (who, chords) = credentialKeys(credentialLines,
      [("uac-admin", adminPassword), ("admin", guestPassword())])
    for chord in chords:
      r.sendChord(chord)
      sleep(80)
    return @["<" & who & "'s password>", "KEY_ENTER"]
  r.sendChord(@["KEY_LEFTALT", "KEY_Y"])
  @["KEY_LEFTALT+KEY_Y"]

proc answerPrompt(r: var Runner, step, answer, adminPassword: string): PromptRecord =
  ## Waits for the step's UAC prompt, answers it, then reads it. ``answer`` is
  ## "accept" or "decline".
  ##
  ## Windows cancels a prompt nobody answers (on the test VM after about two
  ## minutes), and OCR of one frame took up to three minutes on the loaded
  ## host. So the decision to answer uses cheap facts: consent.exe runs in
  ## the guest, and the frame has the secure desktop's layout
  ## (`looksLikeSecureDesktopPrompt`). The answer is sent at once; then the
  ## same frame is read by OCR, and the run asserts on what it says.
  let dir = r.opts.evidence / step
  createDir(dir)
  let start = epochTime()
  let deadline = start + r.opts.promptTimeoutSec.float
  var n = 0
  var consentSince = 0.0
  var activatedAt = 0.0
  var frame = ""
  var watch = ConsentWatch()
  while true:
    if epochTime() > deadline:
      raise newException(IOError, step & ": no UAC prompt within " & $r.opts.promptTimeoutSec & " s")
    case watch.observe(r.consentRunning())
    of cwWaiting:
      sleep(2000)
      continue
    of cwVanished, cwClosed:
      # Seen, then gone, and nothing answered it: Windows cancelled the
      # prompt. Fail now, with msiexec's exit code when the step has
      # recorded it, instead of waiting out the prompt timeout.
      raise newException(IOError, vanishedMessage(step, r.stepExitCode(step)))
    of cwRunning: discard
    if consentSince == 0.0: consentSince = epochTime()
    inc n
    frame = dir / ("frame-" & align($n, 3, '0') & ".png")
    if r.promptOnScreen(frame): break
    # A prompt Windows holds back flashes a UAC button on the taskbar (see
    # the header). Activate the newest taskbar button (the UAC one) from the
    # keyboard, at most every 20 s; look again before Enter, which on the
    # prompt itself would choose its focused button (No).
    # Not before 15 s: a prompt that is not held back comes up by itself
    # within seconds of consent.exe starting, and one that comes up between
    # the check below and Enter takes that Enter (on the test VM, a uac-user
    # accept was cancelled that way when activation started after 5 s).
    if epochTime() - consentSince > 15 and epochTime() - activatedAt > 20:
      r.say(step & ": consent.exe runs but the prompt is not on screen; activating the last taskbar button (Win+T, End, Enter)")
      r.sendChord(@["KEY_LEFTMETA", "KEY_T"]); sleep(1000)
      r.sendChord(@["KEY_END"]); sleep(1000)
      activatedAt = epochTime()
      inc n
      frame = dir / ("frame-" & align($n, 3, '0') & ".png")
      if r.promptOnScreen(frame):
        r.say(step & ": the prompt came up; not pressing Enter")
        break
      r.sendChord(@["KEY_ENTER"])
      result.activated = true
      sleep(3000)
      continue
    sleep(1000)
  result.waitedSec = epochTime() - start
  # The layout appears before the prompt has finished drawing (a uac-user
  # frame on the test VM had no account and no buttons yet): let it settle,
  # and read a fresh frame.
  sleep(3000)
  inc n
  frame = dir / ("frame-" & align($n, 3, '0') & ".png")
  r.backend.captureScreenshot(r.vm, frame)
  result.frame = frame
  # Answer first. A standard user's prompt is the exception: which account
  # it offers decides what to type, so its frame is read before accepting
  # (the password must never go to another account).
  copyFile(frame, dir / "prompt.png")
  var credentialLines: seq[string]
  if r.opts.account == "uac-user" and answer == "accept":
    result.facts = r.ocrFacts(dir / "prompt.png")
    # Still no account on it: read one more fresh frame.
    try: discard credentialKeys(result.facts.lines, [("uac-admin", "x"), ("admin", "x")])
    except ValueError:
      r.say(step & ": the prompt shows no known account yet; reading a fresh frame")
      inc n
      frame = dir / ("frame-" & align($n, 3, '0') & ".png")
      r.backend.captureScreenshot(r.vm, frame)
      result.frame = frame
      copyFile(frame, dir / "prompt.png")
      result.facts = r.ocrFacts(dir / "prompt.png")
    credentialLines = result.facts.lines
    if credentialLines.len == 0: credentialLines = @[""]
  try:
    result.answeredWith = r.pressAnswer(answer, credentialLines, adminPassword)
  except ValueError as e:
    r.say(step & ": not answered: " & e.msg)
    result.answeredWith = @["<none: " & e.msg & ">"]
  r.say(step & ": answered " & result.answeredWith.join(" ") & " " &
        formatFloat(epochTime() - consentSince, ffDecimal, 1) & " s after consent.exe started")
  # The prompt is gone once consent.exe exits.
  for i in 1 .. 20:
    sleep(2000)
    if not r.consentRunning():
      result.closed = true
      break
  # Then read what the prompt said, from the frame it was answered on.
  if result.facts.lines.len == 0:
    result.facts = r.ocrFacts(dir / "prompt.png")
  r.say(step & ": prompt: program '" & result.facts.programName & "', publisher '" &
        result.facts.publisher & "', origin '" & result.facts.fileOrigin & "'" &
        (if result.facts.credentials: ", asks for credentials" else: ""))

proc promptJson(p: PromptRecord): JsonNode =
  %*{"found": p.facts.found, "programName": p.facts.programName,
     "publisher": p.facts.publisher, "verified": p.facts.verified,
     "fileOrigin": p.facts.fileOrigin, "credentials": p.facts.credentials,
     "ocrLines": p.facts.lines, "frame": p.frame, "activatedFromTaskbar": p.activated,
     "answeredWith": p.answeredWith, "closed": p.closed, "waitedSeconds": p.waitedSec}

# ---------------------------------------------------------------------------
# Commands
# ---------------------------------------------------------------------------

proc cmdBaseline(o: Options) =
  var r = newRunner(o)
  createDir(o.stateDir)
  r.log = open(o.stateDir / "baseline.log", fmAppend)
  var spec = BootMediaSpec(kind: bmkQcow2, mediaPath: o.golden, cpus: o.cpus,
    memoryMB: o.memoryMB, generation: 2, graphics: bgVnc, sshForwardPort: o.sshPort,
    extra: initTable[string, string]())
  spec.extra["uefiLoader"] = o.uefiLoader
  spec.extra["uefiNvramTemplate"] = o.uefiVars
  r.vm = r.backend.bootFromMedia(spec)
  r.say("booted " & r.vm.name & " (a CoW overlay of " & o.golden & ")")
  r.waitSsh(1800)
  # The two accounts' passwords, made here and kept only in the state
  # directory (0600) and in the guest.
  var pw = initTable[string, string]()
  for a in ["uac-admin", "uac-user"]:
    let f = o.stateDir / (a & ".password")
    if not fileExists(f):
      var bytes = newString(18)
      let rnd = open("/dev/urandom")
      discard rnd.readBuffer(bytes[0].addr, bytes.len)
      rnd.close()
      var s = "Uac"
      for c in bytes: s.add("abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789"[ord(c) mod 56])
      writeFile(f, s & "9!\n")
      setFilePermissions(f, {fpUserRead, fpUserWrite})
    pw[a] = readFile(f).strip()
  discard r.guestExec(@[GuestPwsh, "-NoProfile", "-Command", "New-Item -ItemType Directory -Force -Path 'C:\\ah-uac-setup' | Out-Null"])
  r.backend.copyToGuest(r.vm, o.scripts / "windows-uac-update" / "guest" / "baseline.ps1", "C:/ah-uac-setup/baseline.ps1")
  for a in ["uac-admin", "uac-user"]:
    r.backend.copyToGuest(r.vm, o.stateDir / (a & ".password"), "C:/ah-uac-setup/" & a & ".password")
  let res = r.guestExec(@[GuestPwsh, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
    "C:\\ah-uac-setup\\baseline.ps1", "-Account", o.account,
    "-AdminPasswordFile", "C:\\ah-uac-setup\\uac-admin.password",
    "-UserPasswordFile", "C:\\ah-uac-setup\\uac-user.password"])
  if res.exitCode != 0: raise newException(IOError, "baseline.ps1 failed")
  discard r.guestExec(@["shutdown", "/r", "/t", "5"])
  sleep(60_000)
  r.waitSsh(1800)
  # The account's desktop: its explorer.exe runs.
  let deadline = epochTime() + 1800
  while true:
    let q = r.backend.execInGuest(r.vm, initTable[string, string](), @["query", "user"], timeoutSec = 60)
    if o.account in q.stdout and "Active" in q.stdout: break
    if epochTime() > deadline: raise newException(IOError, o.account & " did not log on")
    sleep(10_000)
  r.say(o.account & " is logged on; letting the desktop settle")
  sleep(120_000)
  r.backend.captureScreenshot(r.vm, o.stateDir / "baseline-desktop.png")
  let snap = "uac-" & o.account
  let t0 = epochTime()
  discard r.backend.snapshotRunning(r.vm.name, snap)
  r.say("warm snapshot " & snap & " taken in " & formatFloat(epochTime() - t0, ffDecimal, 1) & " s")
  saveState(o, State(domain: r.vm.name, snapshot: snap, account: o.account, sshPort: o.sshPort))

proc cmdRun(o: Options): int =
  var r = newRunner(o)
  let st = loadState(o)
  if st.account != o.account:
    raise newException(ValueError, "the baseline in " & o.stateDir & " is " & st.account & "'s, not " & o.account & "'s")
  createDir(o.evidence)
  r.log = open(o.evidence / "host.log", fmWrite)
  r.vm = r.handleFor(st.domain)
  var summary = %*{"account": o.account, "domain": st.domain, "snapshot": st.snapshot, "cases": []}
  var failed = 0
  proc record(name, verdict, detail: string) =
    summary["cases"].add(%*{"case": name, "result": verdict, "detail": detail})
    if verdict != "pass": inc failed
    r.say((if verdict == "pass": "PASS " else: "FAIL ") & name & (if detail.len > 0: " -- " & detail else: ""))

  try:
    # Restore: gosti restoreSnapshot. The revert starts a new QEMU process,
    # which loses the user-mode network's SSH forward; re-add it.
    let t0 = epochTime()
    r.backend.restoreSnapshot(st.domain, st.snapshot)
    let t1 = epochTime()
    r.backend.ensureSshForward(st.domain, o.sshPort)
    r.waitSsh(600)
    let t2 = epochTime()
    summary["restoreSeconds"] = %(t1 - t0)
    summary["sshReadySeconds"] = %(t2 - t1)
    r.say("restored " & st.snapshot & " in " & formatFloat(t1 - t0, ffDecimal, 1) &
          " s; ssh answered " & formatFloat(t2 - t1, ffDecimal, 1) & " s later")
    # The guest clock is the snapshot's; set it to now.
    discard r.guestExec(@[GuestPwsh, "-NoProfile", "-Command",
      "Set-Date -Date ([DateTime]::Parse('" & now().utc.format("yyyy-MM-dd'T'HH:mm:ss") & "Z').ToLocalTime()) | Out-Null"])

    # Inputs.
    discard r.guestExec(@[GuestPwsh, "-NoProfile", "-Command",
      "New-Item -ItemType Directory -Force -Path " &
      ["build", "certs", "e2e", "guest", "node"].mapIt("'" & GuestRoot & "\\" & it & "'").join(",") & " | Out-Null"])
    for v in [VersionN, VersionN1]:
      r.backend.copyToGuest(r.vm, o.artifacts / ("AgentHarbor-" & v & "-x64.msi"), "C:/ah-uac/build/AgentHarbor-" & v & "-x64.msi")
    r.backend.copyToGuest(r.vm, o.artifacts / "signer.cer", "C:/ah-uac/certs/signer.cer")
    r.backend.copyToGuest(r.vm, o.artifacts / "node.exe", "C:/ah-uac/node/node.exe")
    for f in ["common.ps1", "Native.cs", "server.mjs"]:
      r.backend.copyToGuest(r.vm, o.scripts / "windows-msi-update-e2e" / f, "C:/ah-uac/e2e/" & f)
    for f in ["driver.ps1", "uac-common.ps1", "user-step.ps1"]:
      r.backend.copyToGuest(r.vm, o.scripts / "windows-uac-update" / "guest" / f, "C:/ah-uac/guest/" & f)

    let prep = r.driver("prepare")
    let prepJson = lastJson(prep.stdout)
    if prep.exitCode != 0 or prepJson.isNil:
      raise newException(IOError, "the in-guest prepare failed (exit " & $prep.exitCode & ")")
    let publisher = prepJson["publisher"].getStr
    summary["expectedPublisher"] = %publisher
    let adminPassword =
      if o.account == "uac-user": readFile(o.stateDir / "uac-admin.password").strip() else: ""

    for (step, answer) in [("install", "accept"), ("decline", "decline"), ("accept", "accept")]:
      let started = r.driver("start-step", @["-Step", step], 300)
      if started.exitCode != 0:
        record(step, "FAIL", "the step did not start"); break
      var prompt: PromptRecord
      try:
        prompt = r.answerPrompt(step, answer, adminPassword)
      except IOError as e:
        record(step & ": UAC prompt", "FAIL", e.msg)
        break
      summary[step & "Prompt"] = promptJson(prompt)
      var problems: seq[string]
      if not prompt.facts.found: problems.add("OCR did not find the prompt's question in the frame it was answered on")
      if not prompt.facts.verified: problems.add("the prompt shows no verified publisher")
      if not publisherMatches(prompt.facts.publisher, publisher):
        problems.add("the prompt's publisher '" & prompt.facts.publisher & "' is not the signer's '" & publisher & "'")
      if not looksLikeMsiName(prompt.facts.programName):
        problems.add("the prompt's program '" & prompt.facts.programName & "' is not a Windows Installer package")
      if prompt.facts.credentials != (o.account == "uac-user"):
        problems.add("the prompt " & (if prompt.facts.credentials: "asks" else: "does not ask") & " for credentials")
      if prompt.answeredWith.len == 0 or prompt.answeredWith[0].startsWith("<none"):
        problems.add("the prompt was not answered: " & prompt.answeredWith.join(" "))
      if not prompt.closed: problems.add("the prompt did not close after " & prompt.answeredWith.join(" "))
      record(step & ": Windows Installer's UAC prompt for the signed package, answered " & answer,
             (if problems.len == 0: "pass" else: "FAIL"), problems.join("; "))
      let fin = r.driver("finish-step", @["-Step", step], 2400)
      let finJson = lastJson(fin.stdout)
      if finJson.isNil:
        record(step, "FAIL", "the in-guest step printed no result (exit " & $fin.exitCode & ")")
      else:
        summary[step & "Result"] = finJson
        record(finJson["case"].getStr, (if finJson["result"].getStr == "pass": "pass" else: "FAIL"), finJson["detail"].getStr)
        if step == "decline" and finJson["extra"].hasKey("msiexecExitCode"):
          summary["declineMsiexecExitCode"] = finJson["extra"]["msiexecExitCode"]
      # The app's notice after its relaunch ("Updated to ...", or the
      # cancellation), on screen.
      try: r.backend.captureScreenshot(r.vm, o.evidence / step / "after-step.png")
      except CatchableError as e: r.say("no screenshot after " & step & ": " & e.msg)
      if finJson.isNil or finJson["result"].getStr != "pass": break

    discard r.driver("collect", @[], 600)
    for f in ["driver.log", "prepare.json", "install.json", "decline.json", "accept.json"]:
      try: r.backend.copyFromGuest(r.vm, "C:/ah-uac/results/" & f, o.evidence / "guest" / f)
      except CatchableError: discard
    for step in ["install", "decline", "accept"]:
      for f in ["result.json", "request.json", "user-step.log", "last-result.json", "install-msiexec.log"]:
        try: r.backend.copyFromGuest(r.vm, "C:/ah-uac/exchange/" & step & "/" & f, o.evidence / "guest" / step / f)
        except CatchableError: discard
    try: r.backend.copyFromGuest(r.vm, "C:/ah-uac/exchange/server-requests.jsonl", o.evidence / "guest" / "server-requests.jsonl")
    except CatchableError: discard
  except CatchableError as e:
    record("run", "FAIL", e.msg)
  finally:
    # Discard: power the VM off. Its next restore reverts to the warm
    # snapshot and drops everything this run wrote.
    try: r.backend.destroyDomain(st.domain)
    except CatchableError as e: r.say("could not power off " & st.domain & ": " & e.msg)
    writeFile(o.evidence / "summary.json", summary.pretty())
    r.say("evidence: " & o.evidence)
  if failed == 0 and summary["cases"].len > 0: 0 else: 1

proc cmdDestroy(o: Options) =
  var r = newRunner(o)
  let st = loadState(o)
  for s in r.backend.listSnapshots(st.domain): r.backend.removeSnapshot(st.domain, s)
  r.backend.stopAndCleanup(r.handleFor(st.domain), deleteVm = true)
  r.backend.deleteDomainDisk(st.domain)
  removeFile(o.stateDir / "state.json")

proc parseOptions(): Options =
  result = Options(account: "uac-admin", libvirtUri: getEnv("LIBVIRT_DEFAULT_URI", "qemu:///session"),
    sshPort: 42201, promptTimeoutSec: 900, cpus: 4, memoryMB: 8192,
    uefiLoader: "/run/libvirt/nix-ovmf/edk2-x86_64-code.fd",
    uefiVars: "/run/libvirt/nix-ovmf/edk2-i386-vars.fd",
    scripts: currentSourcePath().parentDir.parentDir.parentDir)
  # A non-empty longNoVal lets options take their value as the next word
  # ("--state-dir DIR") as well as after "=".
  var parser = initOptParser(commandLineParams(), shortNoVal = {'h'}, longNoVal = @["help"])
  for kind, key, val in getopt(parser):
    case kind
    of cmdArgument:
      if result.command.len == 0: result.command = key
      else: raise newException(ValueError, "unexpected argument " & key)
    of cmdLongOption, cmdShortOption:
      case key
      of "account": result.account = val
      of "state-dir": result.stateDir = val
      of "golden": result.golden = val
      of "uefi-loader": result.uefiLoader = val
      of "uefi-vars": result.uefiVars = val
      of "libvirt-uri": result.libvirtUri = val
      of "ssh-port": result.sshPort = parseInt(val)
      of "artifacts": result.artifacts = val
      of "scripts": result.scripts = val
      of "evidence": result.evidence = val
      of "prompt-timeout": result.promptTimeoutSec = parseInt(val)
      of "cpus": result.cpus = parseInt(val)
      of "memory-mb": result.memoryMB = parseInt(val)
      else: raise newException(ValueError, "unknown option --" & key)
    of cmdEnd: discard
  if result.account notin ["uac-admin", "uac-user"]:
    raise newException(ValueError, "--account must be uac-admin or uac-user")
  if result.stateDir.len == 0: raise newException(ValueError, "--state-dir is required")
  case result.command
  of "baseline":
    if result.golden.len == 0: raise newException(ValueError, "baseline needs --golden")
  of "run":
    if result.artifacts.len == 0 or result.evidence.len == 0:
      raise newException(ValueError, "run needs --artifacts and --evidence")
  of "destroy": discard
  else: raise newException(ValueError, "usage: uac_host (baseline|run|destroy) --state-dir DIR [--account uac-admin|uac-user] ...")

when isMainModule:
  var code = 0
  try:
    let o = parseOptions()
    case o.command
    of "baseline": cmdBaseline(o)
    of "run": code = cmdRun(o)
    of "destroy": cmdDestroy(o)
  except ValueError as e:
    stderr.writeLine("uac_host: " & e.msg)
    code = 2
  quit(code)

# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

## Self-test of uac_prompt.nim: reading the prompt from OCR lines and the
## keys that type a password. No VM, no OCR engine: the inputs are the line
## sets OCR produces (the first one is the text the real prompt gave on the
## test VM, recorded in the run's evidence).
##
## Run: nim r --hints:off tests/windows-uac-update/host/t_uac_prompt.nim

import std/[options, unittest]
import ./uac_prompt

suite "readPrompt":
  test "an administrator's Yes/No prompt":
    let f = readPrompt(@[
      "User Account Control",
      "Do you want to allow this app to make changes to your device?",
      "Windows Installer",
      "Verified publisher: Agent Harbor E2E Test",
      "File origin: Hard drive on this computer",
      "Show more details",
      "Yes No"])
    check f.found
    check not f.credentials
    check f.programName == "Windows Installer"
    check f.verified
    check f.publisher == "Agent Harbor E2E Test"
    check f.fileOrigin == "Hard drive on this computer"

  test "a standard user's prompt asks for credentials":
    let f = readPrompt(@[
      "User Account Control",
      "Do you want to allow this app to make changes to your device?",
      "Windows Installer",
      "Verified publisher: Agent Harbor E2E Test",
      "File origin: Hard drive on this computer",
      "Show more details",
      "To continue, enter an admin username and password.",
      "uac-admin",
      "Password",
      "Yes No"])
    check f.found
    check f.credentials
    check f.publisher == "Agent Harbor E2E Test"

  test "the real prompt, as OCR read it on the test VM (2026-11-28)":
    # tesseract --psm 6 on `virsh screenshot` of Windows 11 23H2's secure
    # desktop: the question wraps after "make", the program is the
    # Windows Installer cache name of the package, and the title line
    # carries a stray glyph from the close button.
    let f = readPrompt(@[
      "User Account Control %",
      "Do you want to allow this app to make",
      "changes to your device?",
      "faal2.msi",
      "Verified publisher: Agent Harbor E2E Test",
      "File origin: Hard drive on this computer",
      "Show more deta"])
    check f.found
    check f.programName == "faal2.msi"
    check f.verified
    check f.publisher == "Agent Harbor E2E Test"
    check f.fileOrigin == "Hard drive on this computer"

  test "the question wrapped elsewhere, the colon dropped by OCR":
    let g = readPrompt(@[
      "Do you want to allow this app to make changes to",
      "your device?",
      "Windows Installer",
      "Verified publisher Agent Harbor E2E Test"])
    check g.found
    check g.programName == "Windows Installer"
    check g.publisher == "Agent Harbor E2E Test"

  test "half of the question is not the prompt":
    check not readPrompt(@["Do you want to allow this app", "Recycle Bin"]).found

  test "an unsigned package says Publisher: Unknown":
    let f = readPrompt(@[
      "Do you want to allow this app to make changes to your device?",
      "AgentHarbor-0.6.901-x64.msi",
      "Publisher: Unknown",
      "File origin: Hard drive on this computer"])
    check f.found
    check not f.verified
    check f.publisher == "Unknown"
    check f.programName == "AgentHarbor-0.6.901-x64.msi"

  test "no prompt on screen":
    let f = readPrompt(@["Recycle Bin", "Microsoft Edge", "11:16 PM"])
    check not f.found
    check f.publisher == ""

  test "the publisher compares without case or spacing":
    check publisherMatches("Agent Harbor E2E  Test", "Agent Harbor E2E Test")
    check publisherMatches("agent harbor e2e test", "Agent Harbor E2E Test")
    check not publisherMatches("Agent Harbor", "Agent Harbor E2E Test")
    check not publisherMatches("", "Agent Harbor E2E Test")

suite "ocrLines":
  test "words are grouped by line and ordered left to right, lines top to bottom":
    let lines = ocrLines([
      OcrToken(text: "publisher:", blockNum: 1, lineNum: 2, x: 80, y: 40, h: 10),
      OcrToken(text: "Do", blockNum: 1, lineNum: 1, x: 10, y: 10, h: 10),
      OcrToken(text: "Verified", blockNum: 1, lineNum: 2, x: 10, y: 41, h: 10),
      OcrToken(text: "you", blockNum: 1, lineNum: 1, x: 30, y: 11, h: 10),
      OcrToken(text: " ", blockNum: 2, lineNum: 1, x: 0, y: 0, h: 10)])
    check lines == @["Do you", "Verified publisher:"]

  test "the real prompt's words: line numbers restart per paragraph":
    # tesseract --psm 6 TSV of the prompt on the test VM (2026-11-29, run 3,
    # install/frame-005.png): its paragraphs 1 and 2 both number their lines
    # 1 to 3, and GuiAssert's OcrWord carries no paragraph number, so lines
    # are told apart by their position.
    let lines = ocrLines([
    OcrToken(text: "User", blockNum: 1, lineNum: 1, x: 438, y: 226, h: 8),
    OcrToken(text: "Account", blockNum: 1, lineNum: 1, x: 466, y: 226, h: 8),
    OcrToken(text: "Control", blockNum: 1, lineNum: 1, x: 513, y: 225, h: 9),
    OcrToken(text: "8", blockNum: 1, lineNum: 1, x: 850, y: 220, h: 2),
    OcrToken(text: "Do", blockNum: 1, lineNum: 2, x: 437, y: 261, h: 14),
    OcrToken(text: "you", blockNum: 1, lineNum: 2, x: 467, y: 265, h: 15),
    OcrToken(text: "want", blockNum: 1, lineNum: 2, x: 505, y: 262, h: 13),
    OcrToken(text: "to", blockNum: 1, lineNum: 2, x: 553, y: 262, h: 13),
    OcrToken(text: "allow", blockNum: 1, lineNum: 2, x: 577, y: 260, h: 15),
    OcrToken(text: "this", blockNum: 1, lineNum: 2, x: 628, y: 260, h: 15),
    OcrToken(text: "app", blockNum: 1, lineNum: 2, x: 665, y: 265, h: 15),
    OcrToken(text: "to", blockNum: 1, lineNum: 2, x: 704, y: 262, h: 13),
    OcrToken(text: "make", blockNum: 1, lineNum: 2, x: 729, y: 260, h: 15),
    OcrToken(text: "changes", blockNum: 1, lineNum: 3, x: 437, y: 287, h: 20),
    OcrToken(text: "to", blockNum: 1, lineNum: 3, x: 515, y: 289, h: 13),
    OcrToken(text: "your", blockNum: 1, lineNum: 3, x: 539, y: 292, h: 15),
    OcrToken(text: "device?", blockNum: 1, lineNum: 3, x: 584, y: 287, h: 15),
    OcrToken(text: "8f68e.msi", blockNum: 1, lineNum: 1, x: 489, y: 353, h: 13),
    OcrToken(text: "Verified", blockNum: 1, lineNum: 2, x: 437, y: 404, h: 10),
    OcrToken(text: "publisher:", blockNum: 1, lineNum: 2, x: 489, y: 404, h: 13),
    OcrToken(text: "Agent", blockNum: 1, lineNum: 2, x: 552, y: 404, h: 13),
    OcrToken(text: "Harbor", blockNum: 1, lineNum: 2, x: 594, y: 404, h: 10),
    OcrToken(text: "E2E", blockNum: 1, lineNum: 2, x: 641, y: 404, h: 10),
    OcrToken(text: "Test", blockNum: 1, lineNum: 2, x: 665, y: 404, h: 10),
    OcrToken(text: "File", blockNum: 1, lineNum: 3, x: 438, y: 423, h: 10),
    OcrToken(text: "origin:", blockNum: 1, lineNum: 3, x: 462, y: 426, h: 10),
    OcrToken(text: "Hard", blockNum: 1, lineNum: 3, x: 506, y: 423, h: 10),
    OcrToken(text: "drive", blockNum: 1, lineNum: 3, x: 539, y: 423, h: 10),
    OcrToken(text: "on", blockNum: 1, lineNum: 3, x: 574, y: 426, h: 7),
    OcrToken(text: "this", blockNum: 1, lineNum: 3, x: 593, y: 423, h: 10),
    OcrToken(text: "computer", blockNum: 1, lineNum: 3, x: 619, y: 424, h: 12),
    OcrToken(text: "Show", blockNum: 1, lineNum: 4, x: 439, y: 475, h: 5),
    OcrToken(text: "more", blockNum: 1, lineNum: 4, x: 480, y: 473, h: 7),
    OcrToken(text: "deta", blockNum: 1, lineNum: 4, x: 520, y: 472, h: 8),
    ])
    # "8" is the close button's glyph, drawn above the title line.
    check lines == @[
      "8",
      "User Account Control",
      "Do you want to allow this app to make",
      "changes to your device?",
      "8f68e.msi",
      "Verified publisher: Agent Harbor E2E Test",
      "File origin: Hard drive on this computer",
      "Show more deta"]
    let f = readPrompt(lines)
    check f.found
    check f.programName == "8f68e.msi"
    check f.publisher == "Agent Harbor E2E Test"

suite "keys":
  test "letters, digits and shifted symbols":
    check keysForChar('a') == @["KEY_A"]
    check keysForChar('Q') == @["KEY_LEFTSHIFT", "KEY_Q"]
    check keysForChar('7') == @["KEY_7"]
    check keysForChar('!') == @["KEY_LEFTSHIFT", "KEY_1"]
    check keysForChar('-') == @["KEY_MINUS"]
    check chordsForText("Ua9!") == @[@["KEY_LEFTSHIFT", "KEY_U"], @["KEY_A"], @["KEY_9"], @["KEY_LEFTSHIFT", "KEY_1"]]

  test "a character with no key is refused":
    expect ValueError: discard keysForChar('\t')
    expect ValueError: discard keysForChar('~')

# Synthetic screens in the colours measured on the test VM's real frames
# (2026-11-29): the secure desktop dims the wallpaper's top-right corner to
# about (40, 54, 63) around the prompt's white body; the normal desktop's
# corner is about (127, 171, 200); Agent Harbor's dark window about (5, 7, 13).
proc screenPpm(w, h: int, corner, centre: (int, int, int)): string =
  result = "P6\n# made by t_uac_prompt\n" & $w & " " & $h & "\n255\n"
  for y in 0 ..< h:
    for x in 0 ..< w:
      let inCentre = abs(x - w div 2) < w div 6 and abs(y - h div 2) < h div 6
      let c = if inCentre: centre else: corner
      result.add(char(c[0])); result.add(char(c[1])); result.add(char(c[2]))

suite "secure desktop layout":
  test "the prompt on the dimmed secure desktop":
    check looksLikeSecureDesktopPrompt(screenPpm(320, 200, (40, 54, 63), (255, 255, 255)))
  test "the normal desktop with a light dialog is not":
    check not looksLikeSecureDesktopPrompt(screenPpm(320, 200, (127, 171, 200), (240, 240, 240)))
  test "a dark full-screen window is not":
    check not looksLikeSecureDesktopPrompt(screenPpm(320, 200, (5, 7, 13), (20, 20, 20)))
  test "a dark window with a white centre is not":
    check not looksLikeSecureDesktopPrompt(screenPpm(320, 200, (5, 7, 13), (255, 255, 255)))
  test "a dimmed screen without the prompt is not":
    check not looksLikeSecureDesktopPrompt(screenPpm(320, 200, (40, 54, 63), (40, 54, 63)))
  test "anything but a binary PPM is refused":
    expect ValueError: discard looksLikeSecureDesktopPrompt("\x89PNG\r\n")
    expect ValueError: discard looksLikeSecureDesktopPrompt("P6\n10 10\n255\nshort")

suite "credential keys":
  let known = @[("uac-admin", "Ab1!"), ("admin", "Cd2!")]
  # The standard user's prompt as OCR read it on the test VM (2026-11-29):
  # the golden's own "admin" is preselected, its password field focused.
  let real = @["User Account Control", "Do you want to allow this app to make",
    "changes to your device?", "B a3fa8.msi", "Verified publisher: Agent Harbor E2E Test",
    "File origin: Hard drive on this computer", "Show more details",
    "To continue, enter an admin usemame and password.", "admin",
    "REPRO-N226DFJUD\\admin", "More choices"]
  test "the preselected administrator is one we know: its password, then Enter":
    let (who, k) = credentialKeys(real, known)
    check who == "admin"
    check k == chordsForText("Cd2!") & @[@["KEY_ENTER"]]
  test "uac-admin preselected":
    let (who, k) = credentialKeys(@["To continue, enter an admin username and password.", "uac-admin", "PC\\uac-admin", "More choices"], known)
    check who == "uac-admin"
    check k == chordsForText("Ab1!") & @[@["KEY_ENTER"]]
  test "a user name field: the first known account's name, Tab, its password, Enter":
    let (who, k) = credentialKeys(@["To continue, enter an admin username and password.", "User name", "Password"], known)
    check who == "uac-admin"
    check k == chordsForText("uac-admin") & @[@["KEY_TAB"]] & chordsForText("Ab1!") & @[@["KEY_ENTER"]]
  test "an account we do not know is refused, nothing typed":
    expect ValueError:
      discard credentialKeys(@["To continue, enter an admin username and password.", "someone", "PC\\someone"], known)
  test "a line that only contains a known name is not that account":
    expect ValueError:
      discard credentialKeys(@["To continue, enter an admin username and password.", "notadmin"], known)

suite "package name":
  test "the installer-cache names OCR read on the test VM":
    # The prompt's icon reads as a stray "B", and OCR sometimes drops the
    # dot (2026-11-29, uac-user runs 1 and 2).
    check looksLikeMsiName("1b0413.msi")
    check looksLikeMsiName("B a3fa8.msi")
    check looksLikeMsiName("B 94e33msi")
    check looksLikeMsiName("B | sddfamsi")  # "8ddfa.msi": 8 read as s, the dot dropped
  test "other programs are not":
    check not looksLikeMsiName("Windows Command Processor")
    check not looksLikeMsiName("")
    check not looksLikeMsiName("msi")

suite "a prompt that vanishes unanswered":
  test "consent.exe seen, then gone, with no answer: vanished at that sample":
    # The uac-user accept step of 2026-11-29 (run 4): consent.exe started,
    # the prompt was cancelled before an answer, and the runner kept
    # polling until its 15-minute timeout.
    var w = ConsentWatch()
    check w.observe(false) == cwWaiting
    check w.observe(false) == cwWaiting
    check w.observe(true) == cwRunning
    check w.observe(true) == cwRunning
    check w.observe(false) == cwVanished
  test "consent.exe never seen: still waiting":
    var w = ConsentWatch()
    for i in 1 .. 5: check w.observe(false) == cwWaiting
  test "after the answer, consent.exe exiting is the prompt closing, not vanishing":
    var w = ConsentWatch()
    check w.observe(true) == cwRunning
    w.answered = true
    check w.observe(false) == cwClosed

  test "msiexec's exit code from an install step's record":
    # evidence-user-1/guest/install/result.json (excerpt): the prompt timed out.
    check stepMsiexecExitCode("""{"step":"install","user":"REPRO-N226DFJUD\\uac-user","elevated":false,"msiexecExitCode":1602,"error":null}""") == some(1602)
  test "msiexec's exit code from an update step's record":
    # evidence-admin-8/guest/decline/result.json (excerpt).
    check stepMsiexecExitCode("""{"step":"update","apply":{"exitCode":13,"finished":{"event":"finished","msiexecExitCode":1602,"status":13}},"error":null}""") == some(1602)
  test "no exit code yet, or no record":
    check stepMsiexecExitCode("""{"step":"update","apply":null,"error":"stage failed"}""") == none(int)
    check stepMsiexecExitCode("") == none(int)
    check stepMsiexecExitCode("\xEF\xBB\xBF{\"msiexecExitCode\":1625}") == some(1625)  # PowerShell writes a BOM

  test "the failure names the cause":
    check vanishedMessage("accept", some(1602)) ==
      "accept: consent.exe was seen and has exited, and no answer was sent: the prompt was cancelled without one (msiexec exit code 1602)"
    check vanishedMessage("install", none(int)) ==
      "install: consent.exe was seen and has exited, and no answer was sent: the prompt was cancelled without one (msiexec exit code not known yet)"

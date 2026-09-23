; Copyright 2025 Schelling Point Labs Inc
; SPDX-License-Identifier: AGPL-3.0-only
;
; Custom NSIS include for the Agent Harbor Windows installer.
;
; Responsibilities:
;   1. Detect WinFsp at install time. AgentHarborFS on Windows is hosted by
;      WinFsp (see specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md and
;      specs/Sandboxing/Local-Sandboxing-on-Windows.md §3
;      "Windows prerequisites"). Without it, AgentHarborFS mounts and the
;      hidden fallback mounts used by the sandbox will not work.
;   2. If WinFsp is missing, show the user a clear message with the
;      official download link. The check is non-fatal so the GUI still
;      installs and can guide the user.
;
; Detection strategy:
;   WinFsp registers itself under
;     HKLM\SOFTWARE\WinFsp
;   on both x64 and x86 hives. The "InstallDir" value is the canonical
;   sentinel. We check both the 64-bit and 32-bit views because some
;   older WinFsp installers wrote into the 32-bit view.

!macro customInit
  ; Under silent/automated installs (/S), skip the interactive MessageBox prompt
  ; matching the MSI silent (/qn) behavior.
  ${IfNot} ${Silent}
    ; Check 64-bit hive first
    SetRegView 64
    ReadRegStr $0 HKLM "SOFTWARE\WinFsp" "InstallDir"
    ${If} $0 == ""
      ; Fall back to 32-bit hive
      SetRegView 32
      ReadRegStr $0 HKLM "SOFTWARE\WinFsp" "InstallDir"
      SetRegView 64
    ${EndIf}

    ${If} $0 == ""
      MessageBox MB_YESNO|MB_ICONEXCLAMATION \
        "Agent Harbor requires WinFsp for filesystem isolation and sandboxing.$\r$\n$\r$\nWinFsp does not appear to be installed on this system.$\r$\n$\r$\nYou can continue the installation now and install WinFsp later from:$\r$\n    https://winfsp.dev/$\r$\n$\r$\nWithout WinFsp, AgentHarborFS mounts and sandbox sessions will not work.$\r$\n$\r$\nDo you want to continue installing Agent Harbor anyway?" \
        /SD IDYES IDYES winfsp_continue
      ; User chose No -> abort install
      Abort
      winfsp_continue:
    ${EndIf}
  ${EndIf}
!macroend

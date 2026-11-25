# Agent Harbor install script for Windows
# https://install.agent-harbor.com/windows
#
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words Ekus Lanman LASTEXITCODE msiexec Msiexec NAVIMATICS noni nteractive oids osslsigncode pscustomobject WDAC
#
# Installs Agent Harbor's signed per-user MSI from downloads.agent-harbor.com,
# after checking its SHA-256 against the release's SHA256SUMS and its
# Authenticode signature against Agent Harbor's publisher. The behaviour is
# specified in specs/Packaging.md, "Windows Install Script"; when the
# specification changes, this script changes with it.
#
#   irm https://install.agent-harbor.com/windows | iex
#   & ([scriptblock]::Create((irm https://install.agent-harbor.com/windows))) -Yes
#   powershell -NoProfile -ExecutionPolicy Bypass -File install.ps1 -DryRun
#
# Structure. `irm | iex` runs this text in the CALLER's own scope, so nothing
# here may define a function or variable that outlives the run, change
# $ErrorActionPreference or strict mode, or call `exit` (which would close the
# user's window). So every definition lives in one script block,
# $AhInstallerDefinitions, which runs in a child scope and is removed
# afterwards. Dot-sourced (`. .\install.ps1`, as the Pester tests in
# tests/install-script-windows do), the script defines its functions in the
# caller's scope and runs nothing.
#
# Each Windows dependency (the registry, Get-AuthenticodeSignature, msiexec,
# the network, the console) sits behind one small function, a "seam", so the
# tests mock those and nothing else. Every other function is plain logic.
#
# The source is ASCII on purpose: Windows PowerShell 5.1 decodes a response
# without a charset as Latin-1, so any other byte would be read differently
# depending on how it was fetched. The box characters of the completion
# message are built from their code points at run time.

$AhInstallerDefinitions = {

    # ------------------------------------------------------------------
    # Constants. The bundler (scripts/bundle-install-script.sh) substitutes
    # the two provenance lines and nothing else.
    # ------------------------------------------------------------------
    $AhBuildCommitSha = ''
    $AhBuildPrUrl = ''

    # Channel 3 of specs/Packaging.md (Public Release Channels).
    $AhDownloadsBase = 'https://downloads.agent-harbor.com'

    # Agent Harbor's publisher: the subject O= of the signing certificate
    # (operator decision WQ4, 2026-11-21) and the durable identity EKU of the
    # Azure Artifact Signing account. Artifact Signing certificates last a
    # few days, so neither the subject's CN nor a thumbprint is pinned; the
    # identity EKU is what stays the same from one certificate to the next.
    #
    # The EKU is EMPTY until the first signed release exists: no signing
    # certificate has been issued yet, so its value is unknown, and an empty
    # value refuses every MSI (fail closed). Record it from the first signed
    # release (docs/contributors/how-to-add-windows-signing-secrets.md, "After
    # the first signed release").
    $AhPublisherOrganization = 'Schelling Point Labs Inc'
    $AhPublisherIdentityEku = ''

    # WinFsp, the prerequisite (specs/Packaging.md, WinFsp Dependency
    # Handling): the version of scripts/windows-devenv/toolchain-versions.env
    # (DIY_WINFSP_VERSION), its upstream MSI, that MSI's SHA-256 and its
    # publisher's O=. The hash and the publisher were read from the release
    # asset on 2026-11-21 (osslsigncode verify: signer "O=NAVIMATICS LLC",
    # DigiCert EV code signing, DigiCert timestamp).
    $AhWinFspVersion = '2.1.25156'
    $AhWinFspUrl = 'https://github.com/winfsp/winfsp/releases/download/v2.1/winfsp-2.1.25156.msi'
    $AhWinFspSha256 = '073a70e00f77423e34bed98b86e600def93393ba5822204fac57a29324db9f7a'
    $AhWinFspOrganization = 'NAVIMATICS LLC'

    # Free space needed on the drive of %TEMP% and of %LOCALAPPDATA%.
    $AhMinimumFreeBytes = [long] 2GB
    # Downloads are retried twice on a network error, this many seconds apart.
    $AhRetryDelaySeconds = 2

    # ==================================================================
    # Seams: the Windows dependencies. The tests mock exactly these.
    # ==================================================================

    # The running PowerShell: edition, version, operating system and
    # language mode. Reads only what Constrained Language Mode allows.
    function Get-AhHostInfo {
        $edition = "$($PSVersionTable.PSEdition)"
        $isWindowsHost = $true
        if ($edition -eq 'Core') { $isWindowsHost = [bool] (Get-Variable -Name IsWindows -ValueOnly -ErrorAction SilentlyContinue) }
        [pscustomobject]@{
            Edition      = $edition
            Version      = $PSVersionTable.PSVersion
            IsWindows    = $isWindowsHost
            LanguageMode = "$($ExecutionContext.SessionState.LanguageMode)"
        }
    }

    # True when running as LocalSystem (S-1-5-18), as in an MDM push.
    function Test-AhRunningAsSystem {
        [Security.Principal.WindowsIdentity]::GetCurrent().User.Value -eq 'S-1-5-18'
    }

    # The Windows build number and product type (WinNT, ServerNT, LanmanNT).
    function Get-AhWindowsBuild {
        $cv = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
        $po = Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\ProductOptions'
        [pscustomobject]@{ Build = [int] $cv.CurrentBuildNumber; ProductType = "$($po.ProductType)" }
    }

    # The machine's native architecture. Not $env:PROCESSOR_ARCHITECTURE,
    # which is the process's own: an x64 PowerShell under emulation on an
    # arm64 machine sees AMD64 there, but ARM64 in this machine-wide value.
    function Get-AhNativeArchitecture {
        "$((Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment').PROCESSOR_ARCHITECTURE)"
    }

    # The uninstall entries named Agent Harbor, per user and per machine, in
    # both registry views. The MSI's DisplayName is "Agent Harbor". The NSIS
    # installer that earlier releases also built (per machine only; the MSI is
    # the only Windows installer since 2026-11-25) named itself with the
    # version ("Agent Harbor 0.6.17"), so such an installation is still found.
    function Get-AhInstalledProducts {
        $roots = @(
            @{ Path = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall'; Scope = 'User' }
            @{ Path = 'HKCU:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'; Scope = 'User' }
            @{ Path = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall'; Scope = 'Machine' }
            @{ Path = 'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'; Scope = 'Machine' }
        )
        $found = @()
        foreach ($root in $roots) {
            foreach ($key in @(Get-ChildItem -LiteralPath $root.Path -ErrorAction SilentlyContinue)) {
                $p = Get-ItemProperty -LiteralPath $key.PSPath -ErrorAction SilentlyContinue
                if ($null -eq $p) { continue }
                $name = $p.PSObject.Properties['DisplayName']
                if ($null -eq $name -or "$($name.Value)" -notmatch '^Agent Harbor( \d[0-9.]*)?$') { continue }
                $get = { param($n) $q = $p.PSObject.Properties[$n]; if ($q) { "$($q.Value)" } else { '' } }
                $found += [pscustomobject]@{
                    DisplayName      = "$($name.Value)"
                    DisplayVersion   = (& $get 'DisplayVersion')
                    Scope            = $root.Scope
                    WindowsInstaller = ((& $get 'WindowsInstaller') -eq '1')
                    InstallLocation  = (& $get 'InstallLocation')
                }
            }
        }
        $found
    }

    # WinFsp is installed when HKLM\SOFTWARE\WinFsp\InstallDir exists, in
    # either registry view.
    function Test-AhWinFsp {
        foreach ($k in 'HKLM:\SOFTWARE\WinFsp', 'HKLM:\SOFTWARE\WOW6432Node\WinFsp') {
            $p = Get-ItemProperty -LiteralPath $k -ErrorAction SilentlyContinue
            if ($p -and $p.PSObject.Properties['InstallDir'] -and "$($p.InstallDir)" -ne '') { return $true }
        }
        $false
    }

    # The Authenticode signature of a file (Windows only).
    function Get-AhSignature {
        param([string] $Path)
        Get-AuthenticodeSignature -LiteralPath $Path
    }

    # Runs msiexec.exe with the given arguments and returns its exit code.
    # -Elevate asks for administrator rights (the UAC prompt); a declined
    # prompt is ERROR_CANCELLED, 1223.
    function Invoke-AhMsiexec {
        param([string[]] $ArgumentList, [switch] $Elevate)
        try {
            if ($Elevate) {
                $p = Start-Process -FilePath 'msiexec.exe' -ArgumentList $ArgumentList -Verb RunAs -Wait -PassThru
            } else {
                $p = Start-Process -FilePath 'msiexec.exe' -ArgumentList $ArgumentList -Wait -PassThru
            }
            return [int] $p.ExitCode
        } catch {
            if ($Elevate) { return 1223 }
            throw
        }
    }

    # One HTTP GET: with -OutFile it saves the body there, otherwise it
    # returns the body as text. A failure is thrown with the HTTP status in
    # the exception's Data['AhHttpStatus'] (0 for a network error).
    #   https://learn.microsoft.com/powershell/module/microsoft.powershell.utility/invoke-webrequest
    function Invoke-AhWebRequest {
        param([string] $Uri, [string] $OutFile)
        $request = @{ Uri = $Uri; UseBasicParsing = $true; ErrorAction = 'Stop' }
        # Windows PowerShell 5.1 does not read HTTPS_PROXY (7 does); pass it.
        $proxy = $env:HTTPS_PROXY
        if (-not $proxy) { $proxy = $env:https_proxy }
        if ($proxy) { $request.Proxy = $proxy; $request.ProxyUseDefaultCredentials = $true }
        # The progress bar slows a large download on 5.1 several times over.
        $ProgressPreference = 'SilentlyContinue'
        try {
            if ($OutFile) {
                Invoke-WebRequest @request -OutFile $OutFile
                return
            }
            $content = (Invoke-WebRequest @request).Content
            if ($content -is [byte[]]) { $content = [Text.Encoding]::UTF8.GetString($content) }
            return [string] $content
        } catch {
            $status = 0
            $response = $_.Exception.PSObject.Properties['Response']
            if ($response -and $response.Value) {
                try { $status = [int] $response.Value.StatusCode } catch { $status = 0 }
            }
            $e = [System.Exception]::new("$Uri could not be downloaded: $($_.Exception.Message)", $_.Exception)
            $e.Data['AhHttpStatus'] = $status
            throw $e
        }
    }

    # True when there is someone to ask: an interactive session whose input
    # is not redirected and that was not started with -NonInteractive.
    function Test-AhInteractive {
        if (-not [Environment]::UserInteractive) { return $false }
        try { if ([Console]::IsInputRedirected) { return $false } } catch { return $false }
        foreach ($a in [Environment]::GetCommandLineArgs()) { if ($a -match '^-noni(nteractive)?$') { return $false } }
        $true
    }

    # Asks a question on the console and returns the answer.
    function Read-AhAnswer {
        param([string] $Prompt)
        Write-Host -NoNewline "$Prompt "
        Read-Host
    }

    function Test-AhConsoleUtf8 {
        try { [Console]::OutputEncoding.CodePage -eq 65001 } catch { $false }
    }

    # Free bytes on the drive that holds a path.
    function Get-AhFreeBytes {
        param([string] $Path)
        [long] ([IO.DriveInfo]::new([IO.Path]::GetPathRoot($Path))).AvailableFreeSpace
    }

    # Makes a directory readable by the current user only, plus SYSTEM and
    # the Administrators group, with inheritance from %TEMP% cut off. That is
    # the default ACL of a user profile, so no other user gains access, and
    # both extra principals are needed: the Windows Installer service runs as
    # LocalSystem and opens the package from its source path (a folder SYSTEM
    # cannot read fails with error 2203, "cannot open database file"), and an
    # over-the-shoulder UAC elevation runs WinFsp's msiexec as another
    # (administrator) account. Well-known SIDs, so the names' language does
    # not matter.
    #   https://learn.microsoft.com/windows/win32/msi/error-codes
    #   https://learn.microsoft.com/windows-server/identity/ad-ds/manage/understand-security-identifiers
    function Set-AhOwnerOnlyAcl {
        param([string] $Path)
        $acl = New-Object System.Security.AccessControl.DirectorySecurity
        $acl.SetAccessRuleProtection($true, $false)
        $principals = @(
            [Security.Principal.WindowsIdentity]::GetCurrent().User
            (New-Object System.Security.Principal.SecurityIdentifier('S-1-5-18'))
            (New-Object System.Security.Principal.SecurityIdentifier('S-1-5-32-544'))
        )
        foreach ($sid in $principals) {
            $acl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')))
        }
        Set-Acl -LiteralPath $Path -AclObject $acl
    }

    function Get-AhLocalAppData { [Environment]::GetFolderPath('LocalApplicationData') }

    # The directories a NEW session's PATH holds: the user Path (HKCU\Environment)
    # and the machine Path, expanded. This session's $env:Path predates the
    # installation.
    function Get-AhNewSessionPath {
        $dirs = @()
        foreach ($scope in 'User', 'Machine') {
            $value = [Environment]::GetEnvironmentVariable('Path', $scope)
            if ($value) { $dirs += @($value -split ';' | Where-Object { $_ } | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_) }) }
        }
        $dirs
    }

    # Runs `<exe> --version` and returns its output; throws on a non-zero exit.
    function Invoke-AhVersionCommand {
        param([string] $Path)
        $out = (& $Path --version 2>&1 | Out-String).Trim()
        if ($LASTEXITCODE -ne 0) { throw "$Path --version exited with $LASTEXITCODE" }
        $out
    }

    # ServicePointManager.SecurityProtocol, as an integer (5.1 only).
    function Get-AhSecurityProtocol { [int] [Net.ServicePointManager]::SecurityProtocol }
    function Set-AhSecurityProtocol {
        param([int] $Value)
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType] $Value
    }

    # On 5.1 the system proxy gets the user's default network credentials, so
    # an authenticating corporate proxy works; the previous value is
    # returned, to be restored.
    function Set-AhProxyDefaultCredentials {
        try {
            $proxy = [Net.WebRequest]::DefaultWebProxy
            if ($null -eq $proxy) { return $null }
            $saved = @{ Proxy = $proxy; Credentials = $proxy.Credentials }
            $proxy.Credentials = [Net.CredentialCache]::DefaultNetworkCredentials
            return $saved
        } catch { return $null }
    }
    function Restore-AhProxyCredentials {
        param($Saved)
        if ($null -ne $Saved) { try { $Saved.Proxy.Credentials = $Saved.Credentials } catch { $null = $_ } }
    }

    # Every line the script prints goes through here.
    function Write-AhHost {
        param([string] $Text, [string] $Color)
        if ($Color -and -not $env:NO_COLOR) { Write-Host $Text -ForegroundColor $Color } else { Write-Host $Text }
    }

    # ==================================================================
    # Logic.
    # ==================================================================

    # Stops the run with an exit status and a message (caught by Invoke-AhInstall).
    function Stop-AhInstall {
        param([int] $Code, [string] $Message)
        $e = [System.Exception]::new($Message)
        $e.Data['AhExitCode'] = $Code
        throw $e
    }

    function Write-AhMessage {
        param($Ctx, [ValidateSet('info', 'warn', 'error', 'plain', 'debug')] [string] $Level, [string] $Text)
        switch ($Level) {
            'info' { $line = "[INFO] $Text"; $color = 'Cyan' }
            'warn' { $line = "[WARN] $Text"; $color = 'Yellow' }
            'error' { $line = "[ERROR] $Text"; $color = 'Red' }
            'debug' { $line = "[DEBUG] $Text"; $color = 'DarkGray' }
            default { $line = $Text; $color = '' }
        }
        if ($null -ne $Ctx) { $Ctx.Log.Add($line) }
        if ($Level -eq 'debug' -and -not ($Ctx -and $Ctx.Options -and $Ctx.Options.VerboseOutput)) { return }
        Write-AhHost -Text $line -Color $color
    }

    function Get-AhUsage {
        @(
            'Agent Harbor install script for Windows'
            ''
            'Usage:'
            '  irm https://install.agent-harbor.com/windows | iex'
            '  & ([scriptblock]::Create((irm https://install.agent-harbor.com/windows))) [options]'
            '  powershell -NoProfile -ExecutionPolicy Bypass -File install.ps1 [options]'
            ''
            'Options:'
            '  -Version <v>        latest (default) or a release such as 0.7.0 or v0.7.0 (AH_INSTALL_VERSION)'
            '  -Yes, -NoConfirm    answer every prompt yes: the upgrade and the WinFsp install (AH_INSTALL_YES=true)'
            '  -DryRun             print every command that would change the system, and change nothing (AH_INSTALL_DRY_RUN=true)'
            '  -Verbose            debug output'
            '  -Help               print this help'
            ''
            'Installs the signed per-user MSI from https://downloads.agent-harbor.com/windows/ after checking'
            'its SHA-256 and its Authenticode signature. Run a downloaded copy with -ExecutionPolicy Bypass for'
            'that process only; the script never changes the execution policy.'
            ''
            'To uninstall: Settings > Apps > Installed apps > Agent Harbor, or msiexec /x <ProductCode>'
            '(the ProductCode is the name of the Agent Harbor key under'
            'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall).'
        )
    }

    function Test-AhTrue {
        param($Value)
        "$Value" -match '^(?i:true|1|yes)$'
    }

    # The -Version format: latest, or a release version with an optional v
    # and an optional pre-release suffix. \z, not $, so a trailing newline
    # does not pass. Nothing else can reach a URL.
    function Test-AhVersionFormat {
        param([string] $Version)
        $Version -cmatch '^(latest|v?(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?)\z'
    }

    # Parses the options, which arrive as plain strings (the script has no
    # param block, so that an unknown one reaches this function instead of
    # failing PowerShell's parameter binding). Options are case-insensitive,
    # as PowerShell's are. The AH_INSTALL_ variables give the defaults.
    function ConvertFrom-AhArguments {
        param([string[]] $Arguments = @(), [hashtable] $Environment = @{})
        $o = [pscustomobject]@{ Version = 'latest'; Yes = $false; DryRun = $false; Help = $false; VerboseOutput = $false; Error = $null }
        $versionError = "-Version must be 'latest' or a release version such as 0.7.0."
        if ($Environment.ContainsKey('AH_INSTALL_VERSION') -and "$($Environment['AH_INSTALL_VERSION'])" -ne '') {
            $o.Version = "$($Environment['AH_INSTALL_VERSION'])"
            if (-not (Test-AhVersionFormat -Version $o.Version)) { $o.Error = "AH_INSTALL_VERSION must be 'latest' or a release version such as 0.7.0."; return $o }
        }
        if ($Environment.ContainsKey('AH_INSTALL_YES')) { $o.Yes = Test-AhTrue $Environment['AH_INSTALL_YES'] }
        if ($Environment.ContainsKey('AH_INSTALL_DRY_RUN')) { $o.DryRun = Test-AhTrue $Environment['AH_INSTALL_DRY_RUN'] }
        $i = 0
        while ($i -lt $Arguments.Count) {
            $a = "$($Arguments[$i])"
            if ($a -match '^-(?i:version):(.*)$') {
                $o.Version = $Matches[1]
                if (-not (Test-AhVersionFormat -Version $o.Version)) { $o.Error = $versionError; return $o }
            } elseif ($a -match '^-(?i:version)$') {
                if ($i + 1 -ge $Arguments.Count) { $o.Error = '-Version needs a value.'; return $o }
                $i++
                $o.Version = "$($Arguments[$i])"
                if (-not (Test-AhVersionFormat -Version $o.Version)) { $o.Error = $versionError; return $o }
            } elseif ($a -match '^-(?i:yes|noconfirm)$') {
                $o.Yes = $true
            } elseif ($a -match '^-(?i:dryrun)$') {
                $o.DryRun = $true
            } elseif ($a -match '^-(?i:verbose)$') {
                $o.VerboseOutput = $true
            } elseif ($a -match '^-(?i:help|\?)$') {
                $o.Help = $true
            } else {
                # Printed only up to 40 safe characters: the argument may be anything.
                $shown = ($a -replace '[^\x21-\x7e]', '?')
                if ($shown.Length -gt 40) { $shown = $shown.Substring(0, 40) + '...' }
                $o.Error = "Unknown argument: $shown"
                return $o
            }
            $i++
        }
        $o
    }

    # PROCESSOR_ARCHITECTURE to the MSI's architecture, or $null.
    function Resolve-AhArchitecture {
        param([string] $Native)
        switch -regex ($Native) {
            '^(?i:amd64)$' { return 'x64' }
            '^(?i:arm64)$' { return 'arm64' }
        }
        $null
    }

    # Windows 10 22H2 (19045) or later, Windows 11; Windows Server 2022
    # (20348) or later (operator decision WQ7).
    function Test-AhWindowsBuildSupported {
        param([int] $Build, [string] $ProductType)
        if ($ProductType -eq 'WinNT') { return $Build -ge 19045 }
        $Build -ge 20348
    }

    # Parses a SHA256SUMS file, GNU sha256sum's format: "<64 lowercase hex>
    # <space><space or *><file name>", one line per file. Returns name -> hash.
    # Refuses anything else, a file name that is a path, and a name listed
    # twice. Errors start with "SHA256SUMS: ".
    #   https://www.gnu.org/software/coreutils/manual/html_node/md5sum-invocation.html
    function ConvertFrom-AhSha256Sums {
        param([string] $Text)
        $sums = [ordered]@{}
        $n = 0
        foreach ($raw in ($Text -split "`n")) {
            $n++
            $line = $raw.TrimEnd("`r")
            if ($line -eq '') { continue }
            if ($line -cnotmatch '^([0-9a-f]{64}) [ *]([A-Za-z0-9][A-Za-z0-9._+-]*)\z') { throw "SHA256SUMS: line $n is malformed" }
            $hash = $Matches[1]; $name = $Matches[2]
            if ($name.Contains('..')) { throw "SHA256SUMS: line $n names a path" }
            if ($sums.Contains($name)) { throw "SHA256SUMS: $name is listed twice" }
            $sums[$name] = $hash
        }
        if ($sums.Count -eq 0) { throw 'SHA256SUMS: the file lists no file' }
        $sums
    }

    # The release for an architecture: the one line AgentHarbor-<ver>-<arch>.msi
    # of SHA256SUMS. With a requested version, the line must be of it.
    function Select-AhRelease {
        param($Sums, [string] $Architecture, [string] $RequestedVersion)
        $hits = @()
        foreach ($name in $Sums.Keys) {
            if ($name -cmatch "^AgentHarbor-(.+)-$Architecture\.msi\z") {
                $hits += [pscustomobject]@{ Version = $Matches[1]; FileName = $name; Hash = $Sums[$name] }
            }
        }
        if ($hits.Count -eq 0) { throw "SHA256SUMS: no $Architecture MSI is listed" }
        if ($hits.Count -gt 1) { throw "SHA256SUMS: more than one $Architecture MSI is listed" }
        $r = $hits[0]
        if ($r.Version -eq 'latest' -or -not (Test-AhVersionFormat -Version $r.Version) -or $r.Version.StartsWith('v')) { throw "SHA256SUMS: $($r.FileName) carries no valid version" }
        if ($RequestedVersion -ne 'latest' -and $r.Version -ne $RequestedVersion.TrimStart('v')) { throw "SHA256SUMS: it lists $($r.FileName), not version $($RequestedVersion.TrimStart('v'))" }
        $r
    }

    # The O= of an X.500 subject such as 'CN=x, O="A, Inc", C=US'.
    function Get-AhSubjectOrganization {
        param([string] $Subject)
        $parts = @(); $cur = ''; $quoted = $false
        foreach ($ch in $Subject.ToCharArray()) {
            if ($ch -eq '"') { $quoted = -not $quoted; $cur += $ch }
            elseif ($ch -eq ',' -and -not $quoted) { $parts += $cur; $cur = '' }
            else { $cur += $ch }
        }
        $parts += $cur
        foreach ($p in $parts) {
            $t = $p.Trim()
            if ($t -cmatch '^O=(.*)\z') {
                $v = $Matches[1]
                if ($v.Length -ge 2 -and $v.StartsWith('"') -and $v.EndsWith('"')) { $v = $v.Substring(1, $v.Length - 2).Replace('""', '"') }
                return $v
            }
        }
        $null
    }

    # The enhanced key usage OIDs of a certificate, from its EKU extension.
    function Get-AhCertificateEkus {
        param($Certificate)
        $oids = @()
        foreach ($ext in @($Certificate.Extensions)) {
            if ($ext.Oid.Value -ne '2.5.29.37') { continue }
            $eku = $ext
            if ($eku -isnot [System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]) {
                $eku = [System.Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($ext, $ext.Critical)
            }
            foreach ($o in $eku.EnhancedKeyUsages) { $oids += $o.Value }
        }
        $oids
    }

    # Whether an Authenticode result is acceptable: Status Valid (the chain
    # reaches a trusted root and the file is unchanged since it was signed),
    # the signer's O=, the identity EKU (unless -NoEkuCheck) and a timestamp,
    # without which the signature stops validating when the short-lived
    # certificate expires.
    #   https://learn.microsoft.com/dotnet/api/system.management.automation.signaturestatus
    function Get-AhSignatureVerdict {
        param($Signature, [string] $Organization, [string] $IdentityEku, [switch] $NoEkuCheck)
        $no = { param($r) [pscustomobject]@{ Ok = $false; Reason = $r } }
        if ($null -eq $Signature) { return & $no 'no signature' }
        $status = "$($Signature.Status)"
        if ($status -ne 'Valid') { return & $no "status $status" }
        $cert = $Signature.SignerCertificate
        if ($null -eq $cert) { return & $no 'no signer certificate' }
        $org = Get-AhSubjectOrganization -Subject "$($cert.Subject)"
        if ($org -cne $Organization) { return & $no "signed by O=$org" }
        if (-not $NoEkuCheck) {
            if ([string]::IsNullOrEmpty($IdentityEku)) { return & $no "this install script does not know the publisher's signing identity yet, because no signed Windows release exists" }
            if (@(Get-AhCertificateEkus -Certificate $cert) -notcontains $IdentityEku) { return & $no "the certificate lacks the publisher's identity EKU" }
        }
        if ($null -eq $Signature.TimeStamperCertificate) { return & $no 'the signature has no timestamp' }
        [pscustomobject]@{ Ok = $true; Reason = '' }
    }

    # Compares two versions by their first three numbers (MSI versions have
    # no pre-release part, so 0.7.0-rc.1 and 0.7.0 compare equal): -1, 0 or 1.
    function Compare-AhVersion {
        param([string] $Left, [string] $Right)
        $num = {
            param($v)
            $core = ("$v".TrimStart('v') -split '-')[0]
            $p = @($core -split '\.' | ForEach-Object { $x = 0; if ([int]::TryParse($_, [ref] $x)) { $x } else { 0 } })
            while ($p.Count -lt 3) { $p += 0 }
            , $p[0..2]
        }
        $a = & $num $Left; $b = & $num $Right
        for ($i = 0; $i -lt 3; $i++) {
            if ($a[$i] -lt $b[$i]) { return -1 }
            if ($a[$i] -gt $b[$i]) { return 1 }
        }
        0
    }

    # What to do about an existing installation: fresh, current, upgrade,
    # newer, machine (per machine: an MSI installed for all users, or the
    # legacy NSIS installer) or other (per user, but not by the MSI).
    function Get-AhExistingDecision {
        param($Products, [string] $TargetVersion)
        $all = @($Products | Where-Object { $null -ne $_ })
        if ($all.Count -eq 0) { return [pscustomobject]@{ Action = 'fresh'; Installed = $null } }
        $machine = @($all | Where-Object { $_.Scope -eq 'Machine' })
        if ($machine.Count -gt 0) { return [pscustomobject]@{ Action = 'machine'; Installed = $machine[0] } }
        $other = @($all | Where-Object { -not $_.WindowsInstaller })
        if ($other.Count -gt 0) { return [pscustomobject]@{ Action = 'other'; Installed = $other[0] } }
        $p = $all[0]
        switch (Compare-AhVersion -Left $p.DisplayVersion -Right $TargetVersion) {
            -1 { return [pscustomobject]@{ Action = 'upgrade'; Installed = $p } }
            0 { return [pscustomobject]@{ Action = 'current'; Installed = $p } }
            default { return [pscustomobject]@{ Action = 'newer'; Installed = $p } }
        }
    }

    # msiexec's exit code to the script's exit status and message.
    #   https://learn.microsoft.com/windows/win32/msi/error-codes
    function Get-AhMsiexecOutcome {
        param([int] $Code, [string] $LogPath)
        switch ($Code) {
            0 { return [pscustomobject]@{ Exit = 0; RestartNeeded = $false; Message = '' } }
            3010 { return [pscustomobject]@{ Exit = 0; RestartNeeded = $true; Message = '' } }
            1602 { return [pscustomobject]@{ Exit = 1; RestartNeeded = $false; Message = 'The installation was cancelled (msiexec exit code 1602). Nothing was installed.' } }
            1618 { return [pscustomobject]@{ Exit = 1; RestartNeeded = $false; Message = 'Another installation is in progress (msiexec exit code 1618): try again when it finishes. Nothing was installed.' } }
        }
        [pscustomobject]@{ Exit = 1; RestartNeeded = $false; Message = "msiexec failed with exit code $Code. The log is at $LogPath" }
    }

    # The completion message (specs/Packaging.md, Windows Install Script,
    # step 9). The wording is the POSIX script's (install/install.sh).
    function Format-AhCompletionMessage {
        param([string] $AhExe, [bool] $AhOnPath, [bool] $Utf8, [bool] $WinFspMissing, [bool] $RestartNeeded)
        if ($Utf8) {
            $h = [string] [char] 0x2500
            $v = [string] [char] 0x2502
            $box = @(
                ([string] [char] 0x256D + ($h * 41) + [char] 0x256E)
                ($v + '  Agent Harbor installation complete! ' + [char]::ConvertFromUtf32(0x2705) + '  ' + $v)
                ([string] [char] 0x2570 + ($h * 41) + [char] 0x256F)
            )
        } else {
            $box = @(('+' + ('-' * 41) + '+'), '|  Agent Harbor installation complete!    |', ('+' + ('-' * 41) + '+'))
        }
        $ah = if ($AhOnPath) { 'ah' } else { "& `"$AhExe`"" }
        $m = @($box) + @('')
        if ($WinFspMissing) { $m += @('WinFsp is not installed: AgentHarborFS and sandbox sessions need it. Install it from https://winfsp.dev/ .', '') }
        if ($RestartNeeded) { $m += @('Restart Windows to finish the installation.', '') }
        $m += @(
            'Next steps:'
            '  1. Run onboarding wizard:'
            "     $ah onboard"
            ''
            '  2. Launch TUI dashboard:'
            "     $ah tui"
            ''
            "For help: $ah --help"
            'The Agent Harbor app is in the Start menu.'
            'To uninstall: Settings > Apps > Installed apps > Agent Harbor'
        )
        , $m
    }

    # Asks a yes/no question; the default answers an empty line.
    function Read-AhYesNo {
        param([string] $Prompt, [bool] $Default)
        $answer = "$(Read-AhAnswer -Prompt $Prompt)".Trim().ToLowerInvariant()
        if ($answer -eq '') { return $Default }
        $answer -eq 'y' -or $answer -eq 'yes'
    }

    # A GET with retries: twice more on a network or server error, never on
    # a 4xx answer. Returns the text, or saves the file with -OutFile.
    function Invoke-AhRequest {
        param([string] $Uri, [string] $OutFile)
        for ($attempt = 1; ; $attempt++) {
            try {
                if ($OutFile) { Invoke-AhWebRequest -Uri $Uri -OutFile $OutFile; return }
                return (Invoke-AhWebRequest -Uri $Uri)
            } catch {
                $status = 0
                if ($_.Exception.Data.Contains('AhHttpStatus')) { $status = [int] $_.Exception.Data['AhHttpStatus'] }
                if (($status -ge 400 -and $status -lt 500) -or $attempt -ge 3) { throw }
                if ($AhRetryDelaySeconds -gt 0) { Start-Sleep -Seconds $AhRetryDelaySeconds }
            }
        }
    }

    function Get-AhHttpStatus {
        param($ErrorRecord)
        if ($ErrorRecord.Exception.Data.Contains('AhHttpStatus')) { return [int] $ErrorRecord.Exception.Data['AhHttpStatus'] }
        0
    }

    # Prints a command that changes the system, in -DryRun (and the log).
    function Write-AhCommand {
        param($Ctx, [string] $Command)
        if ($Ctx.DryRun) { Write-AhMessage -Ctx $Ctx -Level plain -Text "  + $Command" } else { $Ctx.Log.Add("+ $Command") }
    }

    function New-AhTempDirectory {
        $dir = Join-Path ([IO.Path]::GetTempPath()) ('agent-harbor-install-' + [guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $dir
        Set-AhOwnerOnlyAcl -Path $dir
        $dir
    }

    # Downloads a file into the private temporary directory, checks its
    # SHA-256 and its signature, and returns its path. Deletes it and stops
    # on any mismatch. The checksum comes first: it proves the file is the
    # one published; the signature proves who built it.
    function Get-AhVerifiedFile {
        # $FailureHint, when given, ends the message of a failed download.
        param($Ctx, [string] $Uri, [string] $FileName, [string] $Sha256, [string] $Organization, [string] $IdentityEku, [switch] $NoEkuCheck, [string] $FailureHint)
        if ($null -eq $Ctx.TempDir) { $Ctx.TempDir = New-AhTempDirectory }
        $path = Join-Path $Ctx.TempDir $FileName
        Write-AhCommand -Ctx $Ctx -Command "Invoke-WebRequest -UseBasicParsing -Uri $Uri -OutFile $path"
        try {
            Invoke-AhRequest -Uri $Uri -OutFile $path
        } catch {
            # No HTTP status means no answer at all (DNS, TCP, TLS): say so,
            # with the transport's own reason, instead of "HTTP 0".
            $status = Get-AhHttpStatus $_
            $why = if ($status -gt 0) { "HTTP $status" } else { "the server could not be reached: $($_.Exception.Message)" }
            $hint = if ($FailureHint) { " $FailureHint" } else { '' }
            Stop-AhInstall -Code 1 -Message "$Uri could not be downloaded ($why). Nothing was installed.$hint"
        }
        $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant()
        if ($actual -cne $Sha256) {
            Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
            Stop-AhInstall -Code 1 -Message "The download does not match its published checksum. Nothing was installed. (${FileName}: expected $Sha256, got $actual)"
        }
        $verdict = Get-AhSignatureVerdict -Signature (Get-AhSignature -Path $path) -Organization $Organization -IdentityEku $IdentityEku -NoEkuCheck:$NoEkuCheck
        if (-not $verdict.Ok) {
            Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
            Stop-AhInstall -Code 1 -Message "The download is not signed by $Organization ($($verdict.Reason)). Nothing was installed."
        }
        Write-AhMessage -Ctx $Ctx -Level info -Text "$FileName matches its checksum and is signed by $Organization."
        $path
    }

    function Format-AhMsiexecArguments {
        param([string] $Msi, [string] $Log)
        @('/i', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$Log`"")
    }

    # Step 5: WinFsp, the per-machine prerequisite.
    function Install-AhWinFsp {
        param($Ctx)
        if (Test-AhWinFsp) { Write-AhMessage -Ctx $Ctx -Level debug -Text 'WinFsp is installed.'; return }
        $file = "winfsp-$AhWinFspVersion.msi"
        Write-AhMessage -Ctx $Ctx -Level info -Text "WinFsp is not installed. AgentHarborFS and sandbox sessions need it. It is a driver, installed for all users, so its installer asks for administrator rights once."
        if ($Ctx.DryRun) {
            Write-AhCommand -Ctx $Ctx -Command "Invoke-WebRequest -UseBasicParsing -Uri $AhWinFspUrl -OutFile <temp>\$file"
            Write-AhCommand -Ctx $Ctx -Command ("Start-Process -Verb RunAs -Wait -FilePath msiexec.exe -ArgumentList '" + ((Format-AhMsiexecArguments -Msi "<temp>\$file" -Log '<log-dir>\winfsp-msiexec.log') -join ' ') + "'")
            return
        }
        $install = $false
        if ($Ctx.Options.Yes) {
            $install = $true
        } elseif (Test-AhInteractive) {
            Write-AhMessage -Ctx $Ctx -Level info -Text "It runs: msiexec.exe /i $file /qn /norestart (elevated), from $AhWinFspUrl"
            $install = Read-AhYesNo -Prompt "[CONFIRM] Install WinFsp $AhWinFspVersion now? [Y/n]" -Default $true
        } else {
            Write-AhMessage -Ctx $Ctx -Level warn -Text 'There is no terminal to ask on, so WinFsp is not installed. Run the installer with -Yes to install it.'
        }
        if (-not $install) { $Ctx.WinFspMissing = $true; return }
        # R3 (a), Approved by Zahary Karadjov, 2026-11-23: a WinFsp download
        # that fails, like one that fails its checks, stops with exit status 1
        # before anything is installed (specs/Packaging.md, Windows Install
        # Script step 5), rather than leaving Agent Harbor without its driver.
        $msi = Get-AhVerifiedFile -Ctx $Ctx -Uri $AhWinFspUrl -FileName $file -Sha256 $AhWinFspSha256 -Organization $AhWinFspOrganization -NoEkuCheck -FailureHint 'Run the installer again, or install WinFsp from https://winfsp.dev/ first.'
        $log = Join-Path $Ctx.LogDir "$($Ctx.Stamp)-winfsp-msiexec.log"
        $Ctx.MsiLogs.Add($log)
        $msiArgs = Format-AhMsiexecArguments -Msi $msi -Log $log
        Write-AhCommand -Ctx $Ctx -Command ("Start-Process -Verb RunAs -Wait -FilePath msiexec.exe -ArgumentList '" + ($msiArgs -join ' ') + "'")
        $code = Invoke-AhMsiexec -ArgumentList $msiArgs -Elevate
        $Ctx.Log.Add("WinFsp msiexec exit code: $code")
        if ($code -eq 0 -or $code -eq 3010) {
            if ($code -eq 3010) { $Ctx.RestartNeeded = $true }
            Write-AhMessage -Ctx $Ctx -Level info -Text "WinFsp $AhWinFspVersion installed."
            return
        }
        $why = if ($code -eq 1223) { 'the administrator prompt was declined' } else { "msiexec exit code $code" }
        Write-AhMessage -Ctx $Ctx -Level warn -Text "WinFsp was not installed ($why). Agent Harbor is installed without it."
        $Ctx.WinFspMissing = $true
    }

    # The installation, step by step (specs/Packaging.md, Windows Install
    # Script, steps 1 to 9). Sets $Ctx.ExitCode, or stops with Stop-AhInstall.
    function Invoke-AhInstallSteps {
        param($Ctx)
        $o = ConvertFrom-AhArguments -Arguments $Ctx.Arguments -Environment $Ctx.Environment
        if ($o.Error) {
            Write-AhMessage -Ctx $Ctx -Level error -Text $o.Error
            foreach ($l in Get-AhUsage) { Write-AhMessage -Ctx $Ctx -Level plain -Text $l }
            Write-AhMessage -Ctx $Ctx -Level plain -Text 'Nothing was installed.'
            $Ctx.ExitCode = 2
            return
        }
        $Ctx.Options = $o
        if ($o.Help) {
            foreach ($l in Get-AhUsage) { Write-AhMessage -Ctx $Ctx -Level plain -Text $l }
            return
        }
        $Ctx.DryRun = $o.DryRun
        if ($AhBuildCommitSha) { Write-AhMessage -Ctx $Ctx -Level debug -Text "Install script built from $AhBuildCommitSha $AhBuildPrUrl" }

        # 1. PowerShell.
        $h = Get-AhHostInfo
        if (-not $h.IsWindows) { Stop-AhInstall -Code 1 -Message 'This install script is for Windows. On Linux and macOS run: curl -fsSL https://install.agent-harbor.com | sh. Nothing was installed.' }
        if ($h.LanguageMode -ne 'FullLanguage') {
            Stop-AhInstall -Code 1 -Message "PowerShell runs in $($h.LanguageMode) mode here (AppLocker or WDAC), which forbids the .NET calls this script needs. An administrator can install the Agent Harbor MSI from https://downloads.agent-harbor.com/windows/ directly. Nothing was installed."
        }
        $major = $h.Version.Major; $minor = $h.Version.Minor
        $supported = if ($h.Edition -eq 'Desktop') { $major -eq 5 -and $minor -ge 1 } else { $major -gt 7 -or ($major -eq 7 -and $minor -ge 2) }
        if (-not $supported) { Stop-AhInstall -Code 1 -Message "This install script needs Windows PowerShell 5.1 or PowerShell 7.2 or later; this is $($h.Edition) $major.$minor. Nothing was installed." }
        if (Test-AhRunningAsSystem) {
            Stop-AhInstall -Code 1 -Message 'This install script installs for the calling user and does not run as SYSTEM. For a managed deployment, install the Agent Harbor MSI with your deployment tool. Nothing was installed.'
        }
        if ($h.Edition -eq 'Desktop') {
            # TLS 1.2, OR-ed with what is enabled, so TLS 1.3 stays available.
            # Restored when the script ends.
            $Ctx.TlsSaved = Get-AhSecurityProtocol
            Set-AhSecurityProtocol -Value ($Ctx.TlsSaved -bor 3072)
            $Ctx.ProxySaved = Set-AhProxyDefaultCredentials
        }

        # 2. The host.
        $w = Get-AhWindowsBuild
        if (-not (Test-AhWindowsBuildSupported -Build $w.Build -ProductType $w.ProductType)) {
            Stop-AhInstall -Code 1 -Message "Agent Harbor needs Windows 10 22H2 (build 19045) or later, Windows 11, or Windows Server 2022 (build 20348) or later; this is build $($w.Build). Nothing was installed."
        }
        $native = Get-AhNativeArchitecture
        $arch = Resolve-AhArchitecture -Native $native
        if (-not $arch) { Stop-AhInstall -Code 1 -Message "Agent Harbor for Windows is built for x64 and arm64; this machine is $native. Nothing was installed." }
        if (-not $Ctx.DryRun) {
            $Ctx.LogDir = Join-Path (Join-Path (Get-AhLocalAppData) 'Agent Harbor') 'install-logs'
            $Ctx.LogPath = Join-Path $Ctx.LogDir "$($Ctx.Stamp).log"
        }

        # 3. The release, from SHA256SUMS alone.
        $requested = $o.Version
        $sumsUrl = if ($requested -eq 'latest') { "$AhDownloadsBase/windows/latest/SHA256SUMS" } else { "$AhDownloadsBase/windows/v$($requested.TrimStart('v'))/SHA256SUMS" }
        try {
            $text = Invoke-AhRequest -Uri $sumsUrl
        } catch {
            $status = Get-AhHttpStatus $_
            if ($status -eq 404 -and $requested -eq 'latest') { Stop-AhInstall -Code 1 -Message "No Windows release is published yet ($sumsUrl answers 404). Nothing was installed." }
            if ($status -eq 404) { Stop-AhInstall -Code 1 -Message "Agent Harbor $($requested.TrimStart('v')) is not published for Windows ($sumsUrl answers 404). Nothing was installed." }
            Stop-AhInstall -Code 1 -Message "$sumsUrl could not be read (HTTP $status): $($_.Exception.Message). Nothing was installed."
        }
        try {
            $sums = ConvertFrom-AhSha256Sums -Text $text
            if ($arch -eq 'arm64' -and -not @($sums.Keys | Where-Object { $_ -like '*-arm64.msi' })) {
                Stop-AhInstall -Code 1 -Message 'Agent Harbor for Windows on Arm (arm64) is not released yet: no arm64 build is published yet. Nothing was installed.'
            }
            $release = Select-AhRelease -Sums $sums -Architecture $arch -RequestedVersion $requested
        } catch {
            if ($_.Exception.Data.Contains('AhExitCode')) { throw }
            Stop-AhInstall -Code 1 -Message "$sumsUrl cannot be used: $($_.Exception.Message). Nothing was installed."
        }
        $version = $release.Version
        Write-AhMessage -Ctx $Ctx -Level info -Text "Agent Harbor $version for Windows ($arch)."

        # 4. An existing installation.
        $decision = Get-AhExistingDecision -Products (Get-AhInstalledProducts) -TargetVersion $version
        $installed = if ($decision.Installed) { $decision.Installed.DisplayVersion } else { '' }
        $what = "Agent Harbor $installed is installed"
        switch ($decision.Action) {
            'machine' {
                $how = if ($decision.Installed.WindowsInstaller) { 'by an MSI installed for all users' } else { 'for all users, by the Agent Harbor Setup (NSIS) installer of an earlier release' }
                Stop-AhInstall -Code 1 -Message "$what $how. Uninstall it from Settings > Apps > Installed apps first: a per-user installation beside it would be a second installation with its own activation store. Nothing was installed."
            }
            'other' { Stop-AhInstall -Code 1 -Message "$what by another installer than the MSI. Uninstall it from Settings > Apps > Installed apps first. Nothing was installed." }
            'newer' { Stop-AhInstall -Code 1 -Message "$what, which is newer than $version. Uninstall it first to install an older version. Nothing was installed." }
            'current' {
                $which = if ($requested -eq 'latest') { 'the latest version' } else { 'the requested version' }
                Write-AhMessage -Ctx $Ctx -Level info -Text "Agent Harbor $version is installed and is $which. Nothing was changed."
                return
            }
            'upgrade' {
                if ($Ctx.DryRun) {
                    Write-AhMessage -Ctx $Ctx -Level info -Text "$what; the commands below would upgrade it."
                } elseif ($o.Yes) {
                    Write-AhMessage -Ctx $Ctx -Level info -Text "$what; upgrading it (-Yes)."
                } elseif (-not (Test-AhInteractive)) {
                    Write-AhMessage -Ctx $Ctx -Level info -Text "$what. Nothing was changed: there is no terminal to ask on. Run the installer with -Yes to upgrade it."
                    return
                } elseif (-not (Read-AhYesNo -Prompt "$what. Upgrade? [y/N]" -Default $false)) {
                    Write-AhMessage -Ctx $Ctx -Level info -Text "$what. Nothing was changed."
                    return
                }
            }
        }

        $msiUrl = "$AhDownloadsBase/windows/v$version/$($release.FileName)"
        if ($Ctx.DryRun) {
            Install-AhWinFsp -Ctx $Ctx
            Write-AhCommand -Ctx $Ctx -Command "Invoke-WebRequest -UseBasicParsing -Uri $msiUrl -OutFile <temp>\$($release.FileName)"
            Write-AhCommand -Ctx $Ctx -Command ('msiexec.exe ' + ((Format-AhMsiexecArguments -Msi "<temp>\$($release.FileName)" -Log '<log-dir>\agent-harbor-msiexec.log') -join ' '))
            Write-AhMessage -Ctx $Ctx -Level info -Text 'Dry run: nothing was changed'
            return
        }

        $null = New-Item -ItemType Directory -Path $Ctx.LogDir -Force
        foreach ($place in @([IO.Path]::GetTempPath(), (Get-AhLocalAppData))) {
            if ((Get-AhFreeBytes -Path $place) -lt $AhMinimumFreeBytes) {
                Stop-AhInstall -Code 1 -Message "There is less than 2 GB free on the drive of $place. Nothing was installed."
            }
        }

        # 5. WinFsp.
        Install-AhWinFsp -Ctx $Ctx

        # 6. Download and verify.
        $msi = Get-AhVerifiedFile -Ctx $Ctx -Uri $msiUrl -FileName $release.FileName -Sha256 $release.Hash -Organization $AhPublisherOrganization -IdentityEku $AhPublisherIdentityEku

        # 7. Install or upgrade, per user: no elevation.
        $log = Join-Path $Ctx.LogDir "$($Ctx.Stamp)-agent-harbor-msiexec.log"
        $Ctx.MsiLogs.Add($log)
        $msiArgs = Format-AhMsiexecArguments -Msi $msi -Log $log
        Write-AhCommand -Ctx $Ctx -Command ('msiexec.exe ' + ($msiArgs -join ' '))
        $code = Invoke-AhMsiexec -ArgumentList $msiArgs
        $Ctx.Log.Add("msiexec exit code: $code")
        $outcome = Get-AhMsiexecOutcome -Code $code -LogPath $Ctx.LogPath
        if ($outcome.Exit -ne 0) { Stop-AhInstall -Code $outcome.Exit -Message $outcome.Message }
        if ($outcome.RestartNeeded) { $Ctx.RestartNeeded = $true }

        # 8. Verify.
        $entry = @(@(Get-AhInstalledProducts) | Where-Object { $_ -and $_.Scope -eq 'User' -and $_.WindowsInstaller }) | Select-Object -First 1
        if ($null -eq $entry) { Stop-AhInstall -Code 1 -Message "msiexec succeeded, but Windows lists no Agent Harbor installation for this user. The log is at $($Ctx.LogPath)" }
        $location = $entry.InstallLocation
        if (-not $location) { $location = (Get-AhLocalAppData).TrimEnd('\') + '\Programs\Agent Harbor' }
        # Windows paths, joined with '\' as written (Join-Path would use the
        # test host's '/', and this is the path the completion message prints).
        $cli = $location.TrimEnd('\') + '\resources\cli'
        $ahExe = "$cli\ah.exe"
        try {
            $ahVersion = Invoke-AhVersionCommand -Path $ahExe
            $null = Invoke-AhVersionCommand -Path "$cli\oq.exe"
        } catch {
            Stop-AhInstall -Code 1 -Message "The installed Agent Harbor does not run: $($_.Exception.Message). The log is at $($Ctx.LogPath)"
        }
        if ("$ahVersion" -notmatch "(^|\s)v?$([regex]::Escape($version))(\s|$)") {
            Stop-AhInstall -Code 1 -Message "The installed ah.exe reports '$ahVersion', not $version. The log is at $($Ctx.LogPath)"
        }

        # 9. Done.
        $onPath = $false
        foreach ($d in @(Get-AhNewSessionPath)) { if ($d -and (Test-Path -LiteralPath (Join-Path $d 'ah.exe'))) { $onPath = $true; break } }
        foreach ($l in (Format-AhCompletionMessage -AhExe $ahExe -AhOnPath $onPath -Utf8 (Test-AhConsoleUtf8) -WinFspMissing $Ctx.WinFspMissing -RestartNeeded $Ctx.RestartNeeded)) {
            Write-AhMessage -Ctx $Ctx -Level plain -Text $l
        }
    }

    # Writes the run's log, followed by the msiexec logs, which it replaces.
    function Write-AhRunLog {
        param($Ctx)
        if (-not $Ctx.LogPath -or -not (Test-Path -LiteralPath $Ctx.LogDir)) { return }
        $lines = [System.Collections.Generic.List[string]]::new()
        $lines.AddRange([string[]] $Ctx.Log)
        foreach ($m in $Ctx.MsiLogs) {
            if (Test-Path -LiteralPath $m) {
                $lines.Add(''); $lines.Add("==== $m ====")
                foreach ($l in @(Get-Content -LiteralPath $m -ErrorAction SilentlyContinue)) { $lines.Add("$l") }
                Remove-Item -LiteralPath $m -Force -ErrorAction SilentlyContinue
            }
        }
        [IO.File]::WriteAllLines($Ctx.LogPath, $lines)
    }

    # The entry point: runs the steps and returns the exit status, 0, 1 or 2.
    # Leaves the session as it found it: strict mode and the error
    # preference are this function's own, and TLS and proxy credentials are
    # restored.
    function Invoke-AhInstall {
        param([string[]] $Arguments = @(), [hashtable] $Environment)
        Set-StrictMode -Version 2.0
        $ErrorActionPreference = 'Stop'
        if ($null -eq $Environment) {
            $Environment = @{}
            foreach ($e in [Environment]::GetEnvironmentVariables().GetEnumerator()) { $Environment["$($e.Key)"] = "$($e.Value)" }
        }
        $ctx = [pscustomobject]@{
            Arguments = $Arguments; Environment = $Environment; Options = $null; DryRun = $false; ExitCode = 0
            Log = [System.Collections.Generic.List[string]]::new(); MsiLogs = [System.Collections.Generic.List[string]]::new()
            Stamp = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss') + 'Z'
            LogDir = $null; LogPath = $null; TempDir = $null; TlsSaved = $null; ProxySaved = $null
            WinFspMissing = $false; RestartNeeded = $false
        }
        try {
            $null = Invoke-AhInstallSteps -Ctx $ctx
        } catch {
            if ($_.Exception.Data.Contains('AhExitCode')) {
                $ctx.ExitCode = [int] $_.Exception.Data['AhExitCode']
                Write-AhMessage -Ctx $ctx -Level error -Text $_.Exception.Message
            } else {
                $ctx.ExitCode = 1
                Write-AhMessage -Ctx $ctx -Level error -Text "Unexpected error: $($_.Exception.Message) Nothing was installed."
            }
            if ($ctx.LogPath -and $_.Exception.Message -notmatch 'The log is at') { Write-AhMessage -Ctx $ctx -Level plain -Text "The log is at $($ctx.LogPath)" }
        } finally {
            if ($ctx.TempDir) { Remove-Item -LiteralPath $ctx.TempDir -Recurse -Force -ErrorAction SilentlyContinue }
            if ($null -ne $ctx.TlsSaved) { Set-AhSecurityProtocol -Value $ctx.TlsSaved }
            Restore-AhProxyCredentials -Saved $ctx.ProxySaved
            try { Write-AhRunLog -Ctx $ctx } catch { Write-AhHost -Text "[WARN] The log could not be written: $($_.Exception.Message)" -Color Yellow }
        }
        [int] $ctx.ExitCode
    }
}

if ($MyInvocation.InvocationName -eq '.') {
    # Dot-sourced (the tests): define the functions here and run nothing.
    . $AhInstallerDefinitions
    Remove-Variable -Name AhInstallerDefinitions
} else {
    # Run: everything in a child scope. Under `irm | iex` there is no
    # invocation name and $args is the caller's, so no arguments are taken.
    $global:LASTEXITCODE = & {
        param($Definitions, [string] $InvocationName, [object[]] $Arguments)
        . $Definitions
        if ($InvocationName -eq '' -or $null -eq $Arguments) { $Arguments = @() }
        Invoke-AhInstall -Arguments ([string[]] @($Arguments | ForEach-Object { "$_" }))
    } $AhInstallerDefinitions $MyInvocation.InvocationName $args
    Remove-Variable -Name AhInstallerDefinitions
    # Only a script file exits: under iex or a script block that would close
    # the caller's window.
    if ($MyInvocation.MyCommand.CommandType -eq 'ExternalScript') { exit $global:LASTEXITCODE }
}

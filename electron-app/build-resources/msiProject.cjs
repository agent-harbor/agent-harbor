// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// electron-builder `msiProjectCreated` hook for the Agent Harbor MSI installer
// (named msiWinFsp.cjs before BPP-M2u added the package guard).
//
// Purpose
// -------
// The MSI is Agent Harbor's only Windows installer (MSI1 (b), Approved by
// Zahary Karadjov, 2026-11-25; specs/Packaging.md, Windows Packaging). This
// hook gives it the WinFsp prerequisite check and puts the CLI on Path.
// AgentHarborFS on Windows is hosted by WinFsp (specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md and
// specs/Sandboxing/Local-Sandboxing-on-Windows.md §3). Without WinFsp,
// AgentHarborFS mounts and the sandbox's hidden fallback mounts silently fail.
//
// WinFsp is intentionally NOT bundled — it is a separately-maintained,
// signed kernel-mode driver from https://winfsp.dev/.
//
// Why a hook instead of a static .wxs
// -----------------------------------
// electron-builder's `msi` target compiles a single, hard-coded WiX template
// (node_modules/app-builder-lib/templates/msi/template.xml) — there is no
// config option to swap in a custom .wxs. The supported extension point is
// the `msiProjectCreated` hook (app-builder-lib `callMsiProjectCreated`),
// which hands us the generated `project.wxs` before WiX `candle`/`light`
// compile it. We splice a WiX fragment into that file here.
//
// What is injected
// ----------------
//   1. A <Property> + two <RegistrySearch> entries that probe
//      HKLM\SOFTWARE\WinFsp\InstallDir in both the 64-bit and 32-bit
//      registry views (older WinFsp installers wrote into the 32-bit view).
//      The property WINFSPINSTALLED is set iff WinFsp is present.
//   2. A non-fatal JScript <CustomAction> that, when WinFsp is absent and the
//      install is running with a UI (UILevel >= 4 — full UI), shows a warning
//      dialog with the official download URL https://winfsp.dev/. It is
//      scheduled in the InstallUISequence with Return="ignore" so it can NEVER
//      abort the install ("warn, don't hard-block"). Under silent MDM/Intune
//      installs (/qn) the dialog is suppressed by the UILevel guard so the
//      deployment never hangs.
//   3. The CLI on Path (IS-M11, WQ8, Approved by Zahary Karadjov,
//      2026-11-21: "fix it in the MSI"; the per-machine half by MSI1 (b),
//      2026-11-25: "Fix the per-machine Path component"). Two components in
//      APPLICATIONFOLDER whose <Environment> appends
//      [APPLICATIONFOLDER]resources\cli — where electron-builder.yml installs
//      ah.exe and oq.exe — to PATH and removes it on uninstall
//      (Permanent="no"). Windows Installer broadcasts WM_SETTINGCHANGE, so a
//      new terminal finds `ah`.
//        - Per user: the user's PATH (HKCU\Environment; System="no"), with an
//          HKCU key path, as a per-user component needs (ICE38).
//        - Per machine: the machine's PATH (System="yes"), with an HKLM key
//          path. Before 2026-11-25 a per-machine install wrote the
//          installing user's PATH instead, so other users had no `ah`.
//      The MSI is dual-purpose (ALLUSERS=2, MSIINSTALLPERUSER=1), so which
//      one a given install needs is known only at install time: each
//      component carries a <Condition> on the resolved scope (PER_MACHINE
//      below), and exactly one of them is installed. A component's condition
//      is evaluated when it is first installed; an installation keeps its
//      scope for repairs, upgrades and removal, so it keeps its component.
//      Both GUIDs are fixed so a major upgrade and uninstall find the same
//      components. <ComponentRef>s in ProductFeature, the template's only
//      feature, install them.
//      https://wixtoolset.org/docs/v3/xsd/wix/environment/
//      https://learn.microsoft.com/en-us/windows/win32/msi/environment-table
//      https://learn.microsoft.com/en-us/windows/win32/msi/single-package-authoring
//      https://learn.microsoft.com/en-us/windows/win32/msi/conditional-statement-syntax
//   4. The package guard (BPP-M2u, UPD2 (b), Approved by Zahary Karadjov,
//      2026-11-25; specs/Packaging.md, "Windows Updates"). Installing,
//      upgrading or repairing never force-closes Agent Harbor, on any route
//      (a manual install, the install script, Intune or SCCM, the updater):
//        - MSIRESTARTMANAGERCONTROL=Disable: Windows Installer never asks
//          Restart Manager to shut an application down; a file still in use
//          is replaced at the next restart (exit code 3010) instead.
//          https://learn.microsoft.com/en-us/windows/win32/msi/msirestartmanagercontrol
//        - MajorUpgrade Schedule="afterInstallInitialize": the old product
//          is removed inside the new package's transaction, so a refusal by
//          its guard rolls the whole upgrade back.
//          https://wixtoolset.org/docs/v3/xsd/wix/majorupgrade/
//        - The custom actions of ah_msi_guard.dll (crates/ah-windows-updater/
//          msi-guard), the DLL named by AH_MSI_GUARD_DLL, stored in the
//          Binary table: AhGuardPrepare (immediate, before InstallInitialize)
//          collects the directories to watch (APPLICATIONFOLDER, and the
//          installed location of the product being upgraded or removed) and
//          the mode; AhRefuseWhileRunning (deferred, Impersonate="no", so it
//          runs as LocalSystem and sees every session's processes; right
//          after RemoveExistingProducts, see the sequence below) fails an
//          install, upgrade or repair with
//          1603 while any process runs from those directories, killing
//          nothing, and on a final uninstall (REMOVE=ALL without
//          UPGRADINGPRODUCTCODE) only warns: it logs the processes, and with
//          a user interface offers OK (continue) or Cancel (1602).
//          A native DLL, not JScript as the WinFsp warning is, because script
//          custom actions fail where Windows Script Host is disabled and
//          cannot read other sessions' image paths.
//          https://learn.microsoft.com/en-us/windows/win32/msi/custom-action-in-script-execution-mode
//        - ARPINSTALLLOCATION = [APPLICATIONFOLDER]: Windows Installer
//          records the installation directory as the product's
//          InstallLocation, which the updater and the guard read to find the
//          installation the running app belongs to.
//          https://learn.microsoft.com/en-us/windows/win32/msi/arpinstalllocation
//
// The `.cjs` extension is required: electron-app/package.json declares
// `type: module`, so a `.js` hook would be parsed as ESM and electron-builder
// could not load it (same reason customSign.cjs / afterPack.cjs are
// `.cjs`).

// Electron Builder loads this hook as CommonJS; use the module-scoped loader explicitly.
const fs = module.require('node:fs');

// Sentinel comment used to (a) make the injection idempotent and (b) let the
// packaging contract test assert the fragment is present.
const MARKER = '<!-- agent-harbor: WinFsp prerequisite check -->';

// JScript shown to the user when WinFsp is missing. Session.Message with
// msiMessageTypeUser (0x03000000) renders a message box under a UI install
// and is a harmless no-op under a silent install. Kept as a single string so
// it embeds cleanly inside the WiX <CustomAction> element.
const WARNING_TEXT =
  'Agent Harbor requires WinFsp for filesystem isolation and sandboxing.\\n\\n' +
  'WinFsp does not appear to be installed on this system.\\n\\n' +
  'You can continue the installation now and install WinFsp later from:\\n' +
  '    https://winfsp.dev/\\n\\n' +
  'Without WinFsp, AgentHarborFS mounts and sandbox sessions will not work.';

// The WiX fragment. Placed immediately before </Product>.
//
// RegistrySearch Win64 yes/no selects the 64-bit vs 32-bit registry view.
// The JScript custom action is Execute="immediate" Return="ignore" and is
// sequenced only in InstallUISequence so it never runs (and never blocks)
// during a silent install.
function fragment() {
  return `
    ${MARKER}
    <Property Id="WINFSPINSTALLED" Secure="yes">
      <RegistrySearch Id="WinFspInstallDir64"
                      Root="HKLM"
                      Key="SOFTWARE\\WinFsp"
                      Name="InstallDir"
                      Type="raw"
                      Win64="yes"/>
    </Property>
    <Property Id="WINFSPINSTALLED32" Secure="yes">
      <RegistrySearch Id="WinFspInstallDir32"
                      Root="HKLM"
                      Key="SOFTWARE\\WinFsp"
                      Name="InstallDir"
                      Type="raw"
                      Win64="no"/>
    </Property>
    <SetProperty Id="WINFSPINSTALLED" Value="[WINFSPINSTALLED32]" After="AppSearch">
      <![CDATA[NOT WINFSPINSTALLED AND WINFSPINSTALLED32]]>
    </SetProperty>
    <CustomAction Id="WarnWinFspMissing"
                  Script="jscript"
                  Execute="immediate"
                  Return="ignore">
      <![CDATA[
        try {
          var DOWNLOAD_URL = "https://winfsp.dev/";
          var message = "${WARNING_TEXT}" + "\\n\\nDownload: " + DOWNLOAD_URL;
          // Build a record whose template field [1] carries the message text.
          var rec = Session.Installer.CreateRecord(1);
          rec.StringData(0) = "[1]";
          rec.StringData(1) = message;
          // msiMessageTypeUser (0x03000000) | MB_OK (0) | MB_ICONWARNING (0x30)
          Session.Message(0x03000000 | 0x00000030, rec);
        } catch (e) {
          // Never fail the install because of the advisory dialog.
        }
      ]]>
    </CustomAction>
    <InstallUISequence>
      <!-- Warn only on a fresh, attended install when WinFsp is absent.
           UILevel >= 4 means full UI, so silent (/qn) installs are skipped. -->
      <Custom Action="WarnWinFspMissing" After="AppSearch">
        <![CDATA[NOT Installed AND NOT WINFSPINSTALLED AND UILevel >= 4]]>
      </Custom>
    </InstallUISequence>
    <!-- agent-harbor: the CLI directory on the Path of the install scope (WQ8) -->
    <DirectoryRef Id="APPLICATIONFOLDER">
      <Component Id="${CLI_PATH_COMPONENT}" Guid="${CLI_PATH_COMPONENT_GUID}">
        <Condition><![CDATA[NOT (${PER_MACHINE})]]></Condition>
        <RegistryValue Root="HKCU"
                       Key="Software\\Agent Harbor\\Installer"
                       Name="CliOnUserPath"
                       Type="integer"
                       Value="1"
                       KeyPath="yes"/>
        <Environment Id="AgentHarborCliUserPathEntry"
                     Name="PATH"
                     Value="[APPLICATIONFOLDER]resources\\cli"
                     Action="set"
                     Part="last"
                     System="no"
                     Permanent="no"/>
      </Component>
      <Component Id="${CLI_MACHINE_PATH_COMPONENT}" Guid="${CLI_MACHINE_PATH_COMPONENT_GUID}">
        <Condition><![CDATA[${PER_MACHINE}]]></Condition>
        <RegistryValue Root="HKLM"
                       Key="Software\\Agent Harbor\\Installer"
                       Name="CliOnMachinePath"
                       Type="integer"
                       Value="1"
                       KeyPath="yes"/>
        <Environment Id="AgentHarborCliMachinePathEntry"
                     Name="PATH"
                     Value="[APPLICATIONFOLDER]resources\\cli"
                     Action="set"
                     Part="last"
                     System="yes"
                     Permanent="no"/>
      </Component>
    </DirectoryRef>
`;
}

// The Path components, and the references that install them.
const CLI_PATH_COMPONENT = 'AgentHarborCliUserPath';
const CLI_MACHINE_PATH_COMPONENT = 'AgentHarborCliMachinePath';
// Fixed for the life of the product: Windows Installer identifies a
// component by its GUID across upgrades and at uninstall.
const CLI_PATH_COMPONENT_GUID = '{3FB400B3-D15C-4801-B618-F4A422B28202}';
const CLI_MACHINE_PATH_COMPONENT_GUID = '{FB0F048B-BB6D-440F-9FAD-8B4F2ACCBE78}';

// True exactly when the install is per machine, for every way its scope is
// set: the scope dialog publishes ALLUSERS "" (just for you) or 1 (everyone);
// on the command line, ALLUSERS=1, or ALLUSERS=2 with MSIINSTALLPERUSER=""
// (the package's defaults, ALLUSERS=2 and MSIINSTALLPERUSER=1, are per
// user). A property that is unset compares as "", which equals no integer.
// tests/msi_user_path_hook_test.py evaluates it for each of these cases.
const PER_MACHINE = 'ALLUSERS = 1 OR (ALLUSERS = 2 AND NOT (MSIINSTALLPERUSER = 1))';

// Adds a <ComponentRef/> for each Path component to
// <Feature Id="ProductFeature">. Throws when the template has no such
// feature, rather than build an MSI whose Path components nothing installs.
function addComponentToProductFeature(wxs) {
  const feature = /<Feature\s+Id="ProductFeature"[^>]*>/.exec(wxs);
  if (!feature) {
    throw new Error(
      'msiProject: could not find <Feature Id="ProductFeature"> in generated project.wxs — ' +
        'electron-builder MSI template layout changed; update this hook.',
    );
  }
  const at = feature.index + feature[0].length;
  return (
    wxs.slice(0, at) +
    `\n      <ComponentRef Id="${CLI_PATH_COMPONENT}"/>` +
    `\n      <ComponentRef Id="${CLI_MACHINE_PATH_COMPONENT}"/>` +
    wxs.slice(at)
  );
}

// Sentinel of the package guard's fragment, for idempotence and the tests.
const GUARD_MARKER = '<!-- agent-harbor: package guard (UPD2) -->';

// The package guard's WiX, placed before </Product>. `dll` is the absolute
// path of ah_msi_guard.dll; WiX copies it into the Binary table.
function guardFragment(dll) {
  return `
    ${GUARD_MARKER}
    <Property Id="MSIRESTARTMANAGERCONTROL" Value="Disable"/>
    <SetProperty Id="ARPINSTALLLOCATION" Value="[APPLICATIONFOLDER]" After="CostFinalize"/>
    <Binary Id="AhMsiGuard" SourceFile="${escapeXmlAttribute(dll)}"/>
    <CustomAction Id="AhGuardPrepare"
                  BinaryKey="AhMsiGuard"
                  DllEntry="AhGuardPrepare"
                  Execute="immediate"
                  Return="check"/>
    <CustomAction Id="AhRefuseWhileRunning"
                  BinaryKey="AhMsiGuard"
                  DllEntry="AhRefuseWhileRunning"
                  Execute="deferred"
                  Impersonate="no"
                  Return="check"/>
    <InstallExecuteSequence>
      <!-- Unconditioned: on install, upgrade, repair and uninstall alike.
           The DLL refuses, or on a final uninstall warns (UPD2 (b)). -->
      <Custom Action="AhGuardPrepare" Before="InstallInitialize"/>
      <!-- After RemoveExistingProducts, not before: Windows Installer refuses
           a package that writes any execution-script action (a deferred
           custom action) between InstallInitialize and a RemoveExistingProducts
           scheduled afterInstallInitialize (error 2613). On an upgrade, the
           installed product's own guard runs first, inside its removal; this
           one guards a fresh install and a repair. Both run before any file
           of the installation is touched. -->
      <Custom Action="AhRefuseWhileRunning" After="RemoveExistingProducts"/>
    </InstallExecuteSequence>
`;
}

function escapeXmlAttribute(value) {
  return value.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;');
}

// The guard DLL, built by `just build-cli-windows-<arch>` and named by the
// build-electron-windows recipes. The build fails without it rather than
// produce an MSI that could force-close Agent Harbor.
function guardDllPath() {
  const dll = process.env.AH_MSI_GUARD_DLL || '';
  if (!dll || !fs.existsSync(dll)) {
    throw new Error(
      `msiProject: AH_MSI_GUARD_DLL must name the built ah_msi_guard.dll (got "${dll}"); ` +
        'build it with `just build-cli-windows-x64` (or -arm64) and build the MSI through the ' +
        'build-electron-windows recipes, which set it.',
    );
  }
  return dll;
}

// <MajorUpgrade .../> of the template, rescheduled so the old product is
// removed inside this package's transaction, after the guard. Throws when the
// template has no MajorUpgrade, or already schedules it.
function scheduleMajorUpgrade(wxs) {
  const upgrades = wxs.match(/<MajorUpgrade\b[^>]*\/>/g) || [];
  if (upgrades.length !== 1 || /\bSchedule=/.test(upgrades[0])) {
    throw new Error(
      'msiProject: expected exactly one unscheduled <MajorUpgrade/> in generated project.wxs — ' +
        'electron-builder MSI template layout changed; update this hook.',
    );
  }
  return wxs.replace(
    upgrades[0],
    upgrades[0].replace(/\s*\/>$/, ' Schedule="afterInstallInitialize"/>'),
  );
}

exports.default = async function (projectWxsPath) {
  let wxs = fs.readFileSync(projectWxsPath, 'utf8');

  if (wxs.includes(MARKER)) {
    // Already patched (e.g. re-run) — keep the operation idempotent.
    console.log('msiProject: WinFsp check already present in project.wxs');
    return;
  }
  const dll = guardDllPath();
  if (wxs.includes('<InstallExecuteSequence')) {
    throw new Error(
      'msiProject: generated project.wxs already has an <InstallExecuteSequence> — ' +
        'electron-builder MSI template layout changed; update this hook.',
    );
  }

  const closeTag = '</Product>';
  const idx = wxs.lastIndexOf(closeTag);
  if (idx === -1) {
    throw new Error(
      'msiProject: could not find </Product> in generated project.wxs — ' +
        'electron-builder MSI template layout changed; update this hook.',
    );
  }

  // Both edits are computed before anything is written, so a layout the hook
  // does not recognise leaves project.wxs untouched.
  wxs =
    scheduleMajorUpgrade(addComponentToProductFeature(wxs.slice(0, idx))) +
    fragment() +
    guardFragment(dll) +
    '  ' +
    wxs.slice(idx);
  fs.writeFileSync(projectWxsPath, wxs);
  console.log(
    'msiProject: injected the WinFsp prerequisite check, the per-user and per-machine Path entries and the package guard into project.wxs',
  );
};

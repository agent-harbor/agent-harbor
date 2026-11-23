// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// electron-builder `msiProjectCreated` hook for the Agent Harbor MSI installer.
//
// Purpose
// -------
// Brings the MSI installer to parity with the NSIS installer's WinFsp
// prerequisite check (see build-resources/installer.nsh). AgentHarborFS on Windows
// is hosted by WinFsp (specs/AgentHarborFS/AgentHarborFS-WinFsp-Adapter.md and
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
//      registry views (older WinFsp installers wrote into the 32-bit view) —
//      mirroring the SetRegView 64 / SetRegView 32 logic in installer.nsh.
//      The property WINFSPINSTALLED is set iff WinFsp is present.
//   2. A non-fatal JScript <CustomAction> that, when WinFsp is absent and the
//      install is running with a UI (UILevel >= 4 — full UI), shows a warning
//      dialog with the official download URL https://winfsp.dev/. It is
//      scheduled in the InstallUISequence with Return="ignore" so it can NEVER
//      abort the install (matching the NSIS "warn, don't hard-block"
//      behavior). Under silent MDM/Intune installs (/qn) the dialog is
//      suppressed by the UILevel guard so the deployment never hangs.
//   3. The CLI on the user's Path (IS-M11, WQ8, Approved by Zahary Karadjov,
//      2026-11-21: "fix it in the MSI"). A component in APPLICATIONFOLDER
//      whose <Environment> appends [APPLICATIONFOLDER]resources\cli — where
//      electron-builder.yml installs ah.exe and oq.exe — to the per-user PATH
//      (HKCU\Environment; System="no"), and removes it on uninstall
//      (Permanent="no"). Windows Installer broadcasts WM_SETTINGCHANGE, so a
//      new terminal finds `ah`. The component's key path is an HKCU registry
//      value, as a per-user component needs (ICE38), and its GUID is fixed so
//      a major upgrade and uninstall find the same component. A <ComponentRef>
//      in ProductFeature, the template's only feature, installs it.
//      https://wixtoolset.org/docs/v3/xsd/wix/environment/
//      https://learn.microsoft.com/en-us/windows/win32/msi/environment-table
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
    <!-- agent-harbor: the CLI directory on the user's Path (WQ8) -->
    <DirectoryRef Id="APPLICATIONFOLDER">
      <Component Id="${CLI_PATH_COMPONENT}" Guid="${CLI_PATH_COMPONENT_GUID}">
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
    </DirectoryRef>
`;
}

// The Path component, and the reference that installs it.
const CLI_PATH_COMPONENT = 'AgentHarborCliUserPath';
// Fixed for the life of the product: Windows Installer identifies the
// component by this GUID across upgrades and at uninstall.
const CLI_PATH_COMPONENT_GUID = '{3FB400B3-D15C-4801-B618-F4A422B28202}';

// Adds <ComponentRef Id=CLI_PATH_COMPONENT/> to <Feature Id="ProductFeature">.
// Throws when the template has no such feature, rather than build an MSI whose
// Path component nothing installs.
function addComponentToProductFeature(wxs) {
  const feature = /<Feature\s+Id="ProductFeature"[^>]*>/.exec(wxs);
  if (!feature) {
    throw new Error(
      'msiWinFsp: could not find <Feature Id="ProductFeature"> in generated project.wxs — ' +
        'electron-builder MSI template layout changed; update this hook.',
    );
  }
  const at = feature.index + feature[0].length;
  return wxs.slice(0, at) + `\n      <ComponentRef Id="${CLI_PATH_COMPONENT}"/>` + wxs.slice(at);
}

exports.default = async function (projectWxsPath) {
  let wxs = fs.readFileSync(projectWxsPath, 'utf8');

  if (wxs.includes(MARKER)) {
    // Already patched (e.g. re-run) — keep the operation idempotent.
    console.log('msiWinFsp: WinFsp check already present in project.wxs');
    return;
  }

  const closeTag = '</Product>';
  const idx = wxs.lastIndexOf(closeTag);
  if (idx === -1) {
    throw new Error(
      'msiWinFsp: could not find </Product> in generated project.wxs — ' +
        'electron-builder MSI template layout changed; update this hook.',
    );
  }

  // Both edits are computed before anything is written, so a layout the hook
  // does not recognise leaves project.wxs untouched.
  wxs = addComponentToProductFeature(wxs.slice(0, idx)) + fragment() + '  ' + wxs.slice(idx);
  fs.writeFileSync(projectWxsPath, wxs);
  console.log(
    'msiWinFsp: injected the WinFsp prerequisite check and the user Path entry into project.wxs',
  );
};

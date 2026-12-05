// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS: a helper bundle, `~/Applications/AH URL Handler.app`, declaring the
//! scheme in `CFBundleURLTypes`, registered with Launch Services and made the
//! scheme's default handler (`specs/Handling-AH-URL-Scheme.md` § macOS,
//! AUL-AREQ6).
//!
//! The bundle's executable is a copy of the handler, and `Contents/Resources/
//! ah-path` records the `ah` it runs: Launch Services starts an application
//! with a minimal `PATH`. macOS delivers the link as an Apple event, which the
//! handler run from the bundle receives ([`crate::macos_events`]).
//!
//! References: Apple's "Defining a custom URL scheme for your app"
//! (<https://developer.apple.com/documentation/xcode/defining-a-custom-url-scheme-for-your-app>),
//! the `CFBundleURLTypes` key
//! (<https://developer.apple.com/documentation/bundleresources/information-property-list/cfbundleurltypes>)
//! and `LSSetDefaultHandlerForURLScheme`
//! (<https://developer.apple.com/documentation/coreservices/1447760-lssetdefaulthandlerforurlscheme>).

use std::path::{Path, PathBuf};

use super::Handler;

/// The helper bundle's identifier.
pub const BUNDLE_ID: &str = "com.agentharbor.url-handler";
/// The desktop app's identifier (`electron-app/electron-builder.yml` `appId`).
pub const APP_BUNDLE_ID: &str = "com.agentharbor.AgentHarbor";
/// The bundle's directory name.
pub const BUNDLE_NAME: &str = "AH URL Handler.app";
/// The executable's name inside the bundle.
pub const EXECUTABLE: &str = "ah-url-handler";
/// Where the bundle records the `ah` it runs, relative to `Contents`.
pub const AH_PATH_FILE: &str = "Resources/ah-path";

/// The bundle's `Info.plist`, at `version`.
pub fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>{BUNDLE_ID}</string>
  <key>CFBundleName</key>
  <string>AH URL Handler</string>
  <key>CFBundleExecutable</key>
  <string>{EXECUTABLE}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
  <key>CFBundleVersion</key>
  <string>{version}</string>
  <key>LSUIElement</key>
  <true/>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleURLName</key>
      <string>Agent Harbor link</string>
      <key>CFBundleURLSchemes</key>
      <array>
        <string>{scheme}</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
"#,
        scheme = crate::SCHEME,
    )
}

/// Who a bundle identifier names.
pub fn classify(bundle_id: Option<&str>) -> Handler {
    match bundle_id.map(str::trim) {
        None | Some("") => Handler::None,
        Some(id) if id.eq_ignore_ascii_case(BUNDLE_ID) => Handler::ThisHandler,
        Some(id) if id.eq_ignore_ascii_case(APP_BUNDLE_ID) => Handler::App(id.to_string()),
        Some(id) => Handler::Other(id.to_string()),
    }
}

/// `~/Applications/AH URL Handler.app` under `home`.
pub fn bundle_path(home: &Path) -> PathBuf {
    home.join("Applications").join(BUNDLE_NAME)
}

/// The `ah` the bundle at `contents` (its `Contents` directory) records.
pub fn recorded_ah(contents: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(contents.join(AH_PATH_FILE)).ok()?;
    // A macOS absolute path (`/...`), checked as text: `PathBuf::is_absolute`
    // requires a drive prefix on Windows, which this never has, even though
    // this helper is pure filesystem work tested on every system.
    let text = text.trim();
    text.starts_with('/').then(|| PathBuf::from(text))
}

/// Write the bundle at `bundle` for the handler at `exe` and the `ah` at
/// `ah`: its `Info.plist`, the executable (a copy of `exe`) and the recorded
/// `ah`. Pure filesystem work, tested on every system.
pub fn write_bundle(
    bundle: &Path,
    exe: &Path,
    ah: Option<&Path>,
    version: &str,
) -> Result<(), String> {
    let contents = bundle.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    for dir in [&macos, &resources] {
        std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    }
    let plist = contents.join("Info.plist");
    std::fs::write(&plist, info_plist(version))
        .map_err(|err| format!("{}: {err}", plist.display()))?;
    let target = macos.join(EXECUTABLE);
    // A copy, not a link: Launch Services runs the bundle's own executable,
    // and the handler must find the bundle as its main bundle.
    let staged = macos.join(format!(".{EXECUTABLE}.new"));
    std::fs::copy(exe, &staged).map_err(|err| format!("{}: {err}", staged.display()))?;
    std::fs::rename(&staged, &target).map_err(|err| format!("{}: {err}", target.display()))?;
    let recorded = contents.join(AH_PATH_FILE);
    match ah {
        Some(ah) => std::fs::write(&recorded, format!("{}\n", ah.display()))
            .map_err(|err| format!("{}: {err}", recorded.display()))?,
        None => {
            let _ = std::fs::remove_file(&recorded);
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod apply {
    use std::process::{Command, Stdio};

    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};

    use super::*;
    use crate::register::refuse_over_app;

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSSetDefaultHandlerForURLScheme(scheme: CFStringRef, bundle_id: CFStringRef) -> i32;
        fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
    }

    const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/\
                              LaunchServices.framework/Support/lsregister";

    fn home() -> Result<PathBuf, String> {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())
    }

    fn lsregister(args: &[&str], bundle: &Path) -> Result<(), String> {
        let status = Command::new(LSREGISTER)
            .args(args)
            .arg(bundle)
            .stdin(Stdio::null())
            .status()
            .map_err(|err| format!("could not run lsregister: {err}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("lsregister {} failed ({status})", args.join(" ")))
        }
    }

    pub fn current_handler() -> Result<Handler, String> {
        let scheme = CFString::new(crate::SCHEME);
        // SAFETY: a valid CFString; the result follows the create rule.
        let id = unsafe { LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef()) };
        if id.is_null() {
            return Ok(Handler::None);
        }
        // SAFETY: a non-null CFStringRef this call owns.
        let id = unsafe { CFString::wrap_under_create_rule(id) }.to_string();
        Ok(classify(Some(&id)))
    }

    pub fn register(exe: &Path, ah: Option<&Path>, force: bool) -> Result<String, String> {
        if let Handler::App(name) = current_handler()? {
            if !force {
                return Err(refuse_over_app(&name));
            }
        }
        let bundle = bundle_path(&home()?);
        write_bundle(&bundle, exe, ah, env!("CARGO_PKG_VERSION"))?;
        lsregister(&["-f"], &bundle)?;
        let scheme = CFString::new(crate::SCHEME);
        let id = CFString::new(BUNDLE_ID);
        // SAFETY: two valid CFStrings for the duration of the call.
        let status = unsafe {
            LSSetDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef(), id.as_concrete_TypeRef())
        };
        if status != 0 {
            return Err(format!(
                "Launch Services refused the default handler (OSStatus {status})"
            ));
        }
        Ok(format!(
            "registered {} as the handler of agent-harbor:// links",
            bundle.display()
        ))
    }

    pub fn unregister() -> Result<String, String> {
        let bundle = bundle_path(&home()?);
        if !bundle.exists() {
            return Ok("ah-url-handler was not registered".to_string());
        }
        // Launch Services forgets the bundle; with it gone, the scheme falls
        // back to whichever other application declares it, or to none.
        let _ = lsregister(&["-u"], &bundle);
        std::fs::remove_dir_all(&bundle).map_err(|err| format!("{}: {err}", bundle.display()))?;
        Ok(format!("removed {}", bundle.display()))
    }
}

#[cfg(target_os = "macos")]
pub use apply::{current_handler, register, unregister};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plist_declares_the_scheme_and_hides_the_dock_icon() {
        let plist = info_plist("0.6.20");
        assert!(plist.contains("<key>CFBundleURLSchemes</key>\n      <array>\n        <string>agent-harbor</string>"), "{plist}");
        assert!(plist.contains(
            "<key>CFBundleIdentifier</key>\n  <string>com.agentharbor.url-handler</string>"
        ));
        assert!(plist.contains("<key>CFBundleExecutable</key>\n  <string>ah-url-handler</string>"));
        assert!(plist.contains("<key>LSUIElement</key>\n  <true/>"));
        assert!(plist.contains("<string>0.6.20</string>"));
    }

    #[test]
    fn the_handlers_are_told_apart_by_their_bundle_ids() {
        assert_eq!(classify(None), Handler::None);
        assert_eq!(
            classify(Some("com.agentharbor.url-handler")),
            Handler::ThisHandler
        );
        // Launch Services may report the identifier in lower case.
        assert_eq!(
            classify(Some("com.agentharbor.agentharbor")),
            Handler::App("com.agentharbor.agentharbor".to_string())
        );
        assert_eq!(
            classify(Some("com.apple.Safari")),
            Handler::Other("com.apple.Safari".to_string())
        );
    }

    #[test]
    fn the_bundle_holds_the_plist_a_copy_of_the_handler_and_the_recorded_ah() {
        let home = tempfile::tempdir().unwrap();
        let exe = home.path().join("ah-url-handler");
        std::fs::write(&exe, b"handler").unwrap();
        let bundle = bundle_path(home.path());
        assert!(bundle.ends_with("Applications/AH URL Handler.app"));
        write_bundle(&bundle, &exe, Some(Path::new("/opt/ah/bin/ah")), "1.2.3").unwrap();
        let contents = bundle.join("Contents");
        assert_eq!(
            std::fs::read(contents.join("MacOS/ah-url-handler")).unwrap(),
            b"handler"
        );
        assert_eq!(
            std::fs::read_to_string(contents.join("Info.plist")).unwrap(),
            info_plist("1.2.3")
        );
        assert_eq!(
            recorded_ah(&contents),
            Some(PathBuf::from("/opt/ah/bin/ah"))
        );
        // Registering again replaces the executable and forgets an `ah` it
        // no longer knows.
        std::fs::write(&exe, b"newer").unwrap();
        write_bundle(&bundle, &exe, None, "1.2.4").unwrap();
        assert_eq!(
            std::fs::read(contents.join("MacOS/ah-url-handler")).unwrap(),
            b"newer"
        );
        assert_eq!(recorded_ah(&contents), None);
    }
}

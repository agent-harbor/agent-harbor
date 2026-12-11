// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows: the scheme under `HKCU\Software\Classes\agent-harbor`, per user
//! and without elevation (`specs/Handling-AH-URL-Scheme.md` § Windows,
//! AUL-AREQ6).
//!
//! Reference: "Registering an Application to a URI Scheme"
//! (<https://learn.microsoft.com/en-us/previous-versions/windows/internet-explorer/ie-developer/platform-apis/aa767914(v=vs.85)>).
//! The merged view the shell reads (`HKEY_CLASSES_ROOT`) takes a key under
//! `HKCU\Software\Classes` before the machine's, so a per-user registration
//! wins over a per-machine install of the app; `register` therefore checks
//! both before it writes.

use std::path::Path;

use super::Handler;

/// The scheme's key under `HKEY_CURRENT_USER` (and `HKEY_LOCAL_MACHINE`).
pub const KEY: &str = r"Software\Classes\agent-harbor";

/// One value `register` writes: its key (under `HKEY_CURRENT_USER`), its name
/// (`""` for the key's default value) and its string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Value {
    pub key: String,
    pub name: &'static str,
    pub data: String,
}

/// The values `register` writes for the handler at `exe`.
pub fn registry_plan(exe: &Path) -> Vec<Value> {
    let exe = exe.display();
    let value = |key: String, name, data: String| Value { key, name, data };
    vec![
        value(KEY.to_string(), "", "URL:Agent Harbor".to_string()),
        value(KEY.to_string(), "URL Protocol", String::new()),
        value(format!(r"{KEY}\DefaultIcon"), "", format!("\"{exe}\",0")),
        value(
            format!(r"{KEY}\shell\open\command"),
            "",
            format!("\"{exe}\" \"%1\""),
        ),
    ]
}

/// Who a `shell\open\command` names.
pub fn classify(command: Option<&str>) -> Handler {
    let Some(command) = command.map(str::trim).filter(|command| !command.is_empty()) else {
        return Handler::None;
    };
    let lower = command.to_ascii_lowercase();
    if lower.contains("ah-url-handler") {
        Handler::ThisHandler
    } else if lower.contains("agent harbor.exe") || lower.contains("agent-harbor-gui") {
        Handler::App(command.to_string())
    } else {
        Handler::Other(command.to_string())
    }
}

#[cfg(windows)]
mod apply {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
        RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
    };

    use super::*;
    use crate::register::refuse_over_app;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// The default value of `key` under `root`; `None` when absent.
    fn read_default(root: HKEY, key: &str) -> Option<String> {
        let key = wide(key);
        let mut buffer = vec![0u16; 2048];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: NUL-terminated key; a null value name reads the default
        // value; the buffer and its byte length are valid.
        let status = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                std::ptr::null(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let chars = (bytes as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buffer[..chars]))
    }

    fn command_under(root: HKEY) -> Option<String> {
        read_default(root, &format!(r"{KEY}\shell\open\command"))
    }

    /// The handler the shell uses: the user's key first, then the machine's.
    pub fn current_handler() -> Result<Handler, String> {
        let command =
            command_under(HKEY_CURRENT_USER).or_else(|| command_under(HKEY_LOCAL_MACHINE));
        Ok(classify(command.as_deref()))
    }

    fn set(value: &Value) -> Result<(), String> {
        let key = wide(&value.key);
        let mut handle: HKEY = std::ptr::null_mut();
        // SAFETY: NUL-terminated key; `handle` receives the opened key.
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &mut handle,
                std::ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(format!(r"HKCU\{}: error {status}", value.key));
        }
        let name = wide(value.name);
        let data = wide(&value.data);
        // SAFETY: an open key; NUL-terminated name; the data with its NUL,
        // its length in bytes.
        let status = unsafe {
            RegSetValueExW(
                handle,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        // SAFETY: the key opened above.
        unsafe { RegCloseKey(handle) };
        if status != ERROR_SUCCESS {
            return Err(format!(
                r"HKCU\{} {:?}: error {status}",
                value.key, value.name
            ));
        }
        Ok(())
    }

    pub fn register(exe: &Path, force: bool) -> Result<String, String> {
        if let Handler::App(name) = current_handler()? {
            if !force {
                return Err(refuse_over_app(&name));
            }
        }
        for value in registry_plan(exe) {
            set(&value)?;
        }
        Ok(format!(
            r"registered HKCU\{KEY} for {} as the handler of agent-harbor:// links",
            exe.display()
        ))
    }

    /// Removes the user's key when it is this handler's; a key the app or
    /// another application wrote is left alone.
    pub fn unregister() -> Result<String, String> {
        if classify(command_under(HKEY_CURRENT_USER).as_deref()) != Handler::ThisHandler {
            return Ok("ah-url-handler was not registered".to_string());
        }
        let key = wide(KEY);
        // SAFETY: NUL-terminated key under an open predefined key.
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            return Err(format!(r"HKCU\{KEY}: error {status}"));
        }
        Ok(format!(r"removed HKCU\{KEY}"))
    }
}

#[cfg(windows)]
pub use apply::{current_handler, register, unregister};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_marks_a_url_protocol_and_runs_the_handler_with_the_link() {
        let plan = registry_plan(Path::new(
            r"C:\Users\a b\AppData\Local\ah\ah-url-handler.exe",
        ));
        let get = |key: &str, name: &str| {
            plan.iter()
                .find(|value| value.key == key && value.name == name)
                .map(|value| value.data.as_str())
        };
        assert_eq!(get(KEY, ""), Some("URL:Agent Harbor"));
        assert_eq!(
            get(KEY, "URL Protocol"),
            Some(""),
            "the marker the shell looks for"
        );
        assert_eq!(
            get(r"Software\Classes\agent-harbor\shell\open\command", ""),
            Some(r#""C:\Users\a b\AppData\Local\ah\ah-url-handler.exe" "%1""#)
        );
        assert_eq!(
            get(r"Software\Classes\agent-harbor\DefaultIcon", ""),
            Some(r#""C:\Users\a b\AppData\Local\ah\ah-url-handler.exe",0"#)
        );
        assert_eq!(plan.len(), 4);
    }

    #[test]
    fn the_handlers_are_told_apart_by_their_commands() {
        assert_eq!(classify(None), Handler::None);
        assert_eq!(classify(Some("  ")), Handler::None);
        assert_eq!(
            classify(Some(r#""C:\x\AH-URL-HANDLER.exe" "%1""#)),
            Handler::ThisHandler
        );
        assert!(matches!(
            classify(Some(
                r#""C:\Program Files\Agent Harbor\Agent Harbor.exe" "%1""#
            )),
            Handler::App(_)
        ));
        assert!(matches!(
            classify(Some(r#""C:\other.exe" "%1""#)),
            Handler::Other(_)
        ));
    }
}

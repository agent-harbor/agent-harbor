// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS: run a `#!/usr/bin/env NAME` script through its interpreter
//! directly, so the propagated libraries reach it.
//!
//! The kernel runs such a script as `/usr/bin/env NAME script args…`, and
//! `/usr/bin/env` cannot take the libraries (an `arm64e` image run with
//! pointer authentication enabled; under SIP a restricted platform binary
//! that drops `DYLD_*`), so they are withheld from it and everything it runs
//! — npm installs every Node.js tool, the coding agents among them, behind
//! `#!/usr/bin/env node` — would run untraced. `env` only looks `NAME` up in
//! `PATH` and executes it with `[NAME, script, args…]`; when that interpreter
//! takes the libraries ([`exec_image_compat::env_script_interpreter`]), the
//! hooked exec does exactly that itself.

use std::ffi::{CStr, CString};

/// The rewritten exec: the interpreter, and the argument vector `env` would
/// have given it. Owns the strings the pointers name.
pub struct EnvScriptRewrite {
    interpreter: CString,
    _strings: Vec<CString>,
    argv: Vec<*mut libc::c_char>,
}

impl EnvScriptRewrite {
    /// For an exec of `path` (the path handed to `execve`/`posix_spawn`,
    /// which the kernel would pass the interpreter as the script) with
    /// `argv` and `envp` — `None` when `path` is not such a script or its
    /// interpreter would not take the libraries either.
    ///
    /// # Safety
    ///
    /// `path` is NULL or a valid C string; `argv` and `envp` are NULL or
    /// NULL-terminated arrays of valid C strings.
    pub unsafe fn for_exec(
        path: *const libc::c_char,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char,
    ) -> Option<Self> {
        if path.is_null() {
            return None;
        }
        let script = CStr::from_ptr(path);
        let found = exec_image_compat::env_script_interpreter(script, search_path(envp))?;
        let mut strings = vec![found.name, script.to_owned()];
        if !argv.is_null() && !(*argv).is_null() {
            let mut index = 1;
            loop {
                let arg = *argv.add(index);
                if arg.is_null() {
                    break;
                }
                strings.push(CStr::from_ptr(arg).to_owned());
                index += 1;
            }
        }
        let mut argv: Vec<*mut libc::c_char> =
            strings.iter().map(|string| string.as_ptr().cast_mut()).collect();
        argv.push(std::ptr::null_mut());
        Some(Self {
            interpreter: found.path,
            _strings: strings,
            argv,
        })
    }

    /// For a `posix_spawnp` of `file`, looked up in this process's `PATH` as
    /// that call does (`exec_image_compat::resolve_executable`: the C
    /// library's `getenv`, regular files the caller may execute).
    ///
    /// # Safety
    ///
    /// As [`Self::for_exec`].
    pub unsafe fn for_spawnp(
        file: *const libc::c_char,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char,
    ) -> Option<Self> {
        if file.is_null() {
            return None;
        }
        let resolved = exec_image_compat::resolve_executable(CStr::from_ptr(file))?;
        Self::for_exec(resolved.as_ptr(), argv, envp)
    }

    /// The interpreter to execute.
    pub fn path(&self) -> *const libc::c_char {
        self.interpreter.as_ptr()
    }

    /// `[NAME, script, args…, NULL]`.
    pub fn argv(&self) -> *const *mut libc::c_char {
        self.argv.as_ptr()
    }
}

/// The `PATH` value of `envp` (what `env` searches), if any.
unsafe fn search_path<'a>(envp: *const *mut libc::c_char) -> Option<&'a [u8]> {
    if envp.is_null() {
        return None;
    }
    let mut index = 0;
    loop {
        let entry = *envp.add(index);
        if entry.is_null() {
            return None;
        }
        if let Some(value) = CStr::from_ptr(entry).to_bytes().strip_prefix(b"PATH=") {
            return Some(value);
        }
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c_strings(words: &[&str]) -> (Vec<CString>, Vec<*mut libc::c_char>) {
        let strings: Vec<CString> =
            words.iter().map(|word| CString::new(*word).expect("C string")).collect();
        let mut pointers: Vec<*mut libc::c_char> =
            strings.iter().map(|string| string.as_ptr().cast_mut()).collect();
        pointers.push(std::ptr::null_mut());
        (strings, pointers)
    }

    fn words(argv: *const *mut libc::c_char) -> Vec<String> {
        let mut words = Vec::new();
        // SAFETY: a NULL-terminated array built by the rewrite.
        unsafe {
            let mut index = 0;
            while !(*argv.add(index)).is_null() {
                words.push(CStr::from_ptr(*argv.add(index)).to_string_lossy().into_owned());
                index += 1;
            }
        }
        words
    }

    /// The rewritten exec is what `env` would run: the interpreter found in
    /// the exec's own `PATH`, given `[NAME, script, args…]`; a script whose
    /// interpreter would not take the libraries is left alone.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn env_scripts_are_executed_through_their_interpreter() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        let interpreter = bin.join("ah-test-node");
        std::fs::copy(std::env::current_exe().expect("exe"), &interpreter).expect("copy");
        let script = dir.path().join("agent");
        std::fs::write(&script, "#!/usr/bin/env ah-test-node\nbody\n").expect("write");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let script_text = script.to_string_lossy().into_owned();
        let (_path_string, path) = c_strings(&[&script_text]);
        let (_argv_strings, argv) = c_strings(&["agent", "--print", "hello"]);
        let env_path = format!("PATH=/nonexistent:{}", bin.display());
        let (_env_strings, envp) = c_strings(&["HOME=/tmp", &env_path]);
        // SAFETY: valid NULL-terminated arrays of C strings.
        let rewrite = unsafe { EnvScriptRewrite::for_exec(path[0], argv.as_ptr(), envp.as_ptr()) }
            .expect("rewritten");
        // SAFETY: the rewrite owns a valid C string.
        let target = unsafe { CStr::from_ptr(rewrite.path()) };
        assert_eq!(
            target.to_bytes(),
            interpreter.as_os_str().as_encoded_bytes()
        );
        assert_eq!(
            words(rewrite.argv()),
            ["ah-test-node", script_text.as_str(), "--print", "hello"]
        );

        // Without the interpreter in the exec's PATH: left alone.
        let (_env_strings, bare) = c_strings(&["PATH=/nonexistent"]);
        // SAFETY: as above.
        assert!(
            unsafe { EnvScriptRewrite::for_exec(path[0], argv.as_ptr(), bare.as_ptr()) }.is_none()
        );
        // Not a script: left alone.
        let (_strings, zsh) = c_strings(&["/bin/zsh"]);
        // SAFETY: as above.
        assert!(
            unsafe { EnvScriptRewrite::for_exec(zsh[0], argv.as_ptr(), envp.as_ptr()) }.is_none()
        );
    }
}

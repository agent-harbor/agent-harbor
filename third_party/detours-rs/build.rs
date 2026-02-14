use std::path::PathBuf;
use std::process::Command;

fn main() {
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86_64".into());
    let detours_arch = map_detours_arch(&target_arch);
    let lib_dir = PathBuf::from(format!("detours/lib.{detours_arch}"));
    let lib_path = lib_dir.join("detours.lib");

    if !lib_path.exists() {
        build_detours(detours_arch);
    }

    if !lib_path.exists() {
        panic!("detours-rs: expected {}", lib_path.display());
    }

    let abs_lib_dir = std::fs::canonicalize(&lib_dir)
        .unwrap_or_else(|e| panic!("detours-rs: cannot resolve {}: {}", lib_dir.display(), e));
    println!("cargo:rustc-link-search=native={}", abs_lib_dir.display());
    println!("cargo:rustc-link-lib=static=detours");
}

fn map_detours_arch(target_arch: &str) -> &'static str {
    match target_arch {
        "x86_64" => "X64",
        "x86" => "X86",
        "aarch64" => "ARM64",
        "arm" => "ARM",
        other => panic!("detours-rs: unsupported target arch {other}"),
    }
}

fn map_vs_arch(target_arch: &str) -> &'static str {
    match target_arch {
        "X64" => "x64",
        "X86" => "x86",
        "ARM64" => "arm64",
        "ARM" => "arm",
        other => panic!("detours-rs: unsupported VS arch {other}"),
    }
}

fn find_vsdevcmd() -> PathBuf {
    if let Ok(path) = std::env::var("VSDEVCMD") {
        let p = PathBuf::from(path);
        if p.exists() {
            return p;
        }
    }

    let vswhere = std::env::var("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files (x86)"))
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");

    if vswhere.exists() {
        let output = Command::new(&vswhere)
            .args(["-latest", "-products", "*", "-property", "installationPath"])
            .output()
            .expect("detours-rs: failed to execute vswhere");
        if output.status.success() {
            let install = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !install.is_empty() {
                let candidate = PathBuf::from(install)
                    .join("Common7")
                    .join("Tools")
                    .join("VsDevCmd.bat");
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }

    let fallback =
        PathBuf::from(r"C:\Program Files\Microsoft Visual Studio\2022\BuildTools\Common7\Tools\VsDevCmd.bat");
    if fallback.exists() {
        return fallback;
    }

    panic!("detours-rs: could not locate VsDevCmd.bat");
}

fn build_detours(detours_arch: &str) {
    let vsdevcmd = find_vsdevcmd();
    let target = map_vs_arch(detours_arch);
    let host_arch = std::env::var("HOST")
        .ok()
        .and_then(|host| {
            if host.contains("x86_64") {
                Some("x64")
            } else if host.contains("aarch64") {
                Some("arm64")
            } else if host.contains("i686") {
                Some("x86")
            } else {
                None
            }
        })
        .unwrap_or("x64");
    let (nmake, msvc_tool_root) = find_nmake(&vsdevcmd, host_arch, target);
    let tool_bin = nmake.parent().expect("detours-rs: invalid nmake path");

    let mut vsdev = vsdevcmd.to_string_lossy().replace('/', "\\");
    if vsdev.starts_with(r"C:\Program Files (x86)\") {
        vsdev = vsdev.replacen(r"C:\Program Files (x86)\", r"C:\Progra~2\", 1);
    } else if vsdev.starts_with(r"C:\Program Files\") {
        vsdev = vsdev.replacen(r"C:\Program Files\", r"C:\Progra~1\", 1);
    }
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR must be set"));
    let script_path = out_dir.join("build_detours.cmd");
    let script = format!(
        "@echo off\r\ncall \"{}\" -no_logo -arch={} -host_arch={}\r\nif errorlevel 1 exit /b 1\r\nset \"PATH={};%PATH%\"\r\nset \"INCLUDE={}\\include;%INCLUDE%\"\r\nset \"LIB={}\\lib\\{};%LIB%\"\r\nset \"CC=cl\"\r\nset \"CXX=cl\"\r\n\"{}\"\r\n",
        vsdev,
        target,
        host_arch,
        tool_bin.display(),
        msvc_tool_root.display(),
        msvc_tool_root.display(),
        target,
        nmake.display()
    );
    std::fs::write(&script_path, script).expect("detours-rs: failed to write build script");

    let status = Command::new("cmd")
        .arg("/C")
        .arg(script_path)
        .current_dir("detours/src")
        .status()
        .expect("detours-rs: failed to run VS command prompt / nmake");
    if !status.success() {
        panic!("detours-rs: nmake failed with status {status}");
    }
}

fn find_nmake(vsdevcmd: &PathBuf, host_arch: &str, target_arch: &str) -> (PathBuf, PathBuf) {
    let buildtools_root = vsdevcmd
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .expect("detours-rs: invalid VsDevCmd path");
    let msvc_root = buildtools_root.join("VC").join("Tools").join("MSVC");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&msvc_root)
        .unwrap_or_else(|e| panic!("detours-rs: cannot read {}: {}", msvc_root.display(), e))
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    let latest = versions.pop().expect("detours-rs: no MSVC toolsets found");
    let host = match host_arch {
        "x64" => "Hostx64",
        "x86" => "Hostx86",
        "arm64" => "Hostarm64",
        "arm" => "Hostarm64",
        _ => "Hostx64",
    };
    let nmake = latest
        .join("bin")
        .join(host)
        .join(target_arch.to_ascii_lowercase())
        .join("nmake.exe");
    if nmake.exists() {
        return (nmake, latest);
    }
    panic!("detours-rs: nmake not found at {}", nmake.display());
}

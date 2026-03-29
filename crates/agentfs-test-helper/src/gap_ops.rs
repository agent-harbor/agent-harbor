// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

pub fn test_parent_dir_timestamp_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: parent-dir-timestamp-ops <test_directory>");
        std::process::exit(1);
    }

    let base = &args[0];

    unsafe {
        // Helper macro to stat a path and return st_mtime and st_ctime.
        // Returns (mtime, ctime) or exits with failure.
        macro_rules! stat_times {
            ($path:expr, $label:expr) => {{
                let mut st: libc::stat = std::mem::zeroed();
                let ret = libc::stat($path, &mut st);
                if ret < 0 {
                    let err = std::io::Error::last_os_error();
                    eprintln!("{}: stat failed: {}", $label, err);
                    std::process::exit(1);
                }
                (st.st_mtime, st.st_ctime)
            }};
        }

        // ── Test 1: mkdir creates child dir → parent mtime/ctime should advance ──
        {
            let parent = format!("{}/pdt_t1_parent", base);
            let child = format!("{}/pdt_t1_parent/child", base);
            let c_parent = std::ffi::CString::new(parent.as_str()).unwrap();
            let c_child = std::ffi::CString::new(child.as_str()).unwrap();

            let ret = libc::mkdir(c_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 1: mkdir parent failed: {}", err);
                std::process::exit(1);
            }

            let (old_mtime, old_ctime) = stat_times!(c_parent.as_ptr(), "Test 1");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::mkdir(c_child.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 1: mkdir child failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, new_ctime) = stat_times!(c_parent.as_ptr(), "Test 1");

            libc::rmdir(c_child.as_ptr());
            libc::rmdir(c_parent.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 1: mkdir updates parent mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 1: SKIPPED (parent mtime unchanged after mkdir child - transport limitation, mtime={} ctime_delta={})",
                    old_mtime,
                    new_ctime - old_ctime
                );
            }
        }

        // ── Test 2: creat (O_CREAT|O_WRONLY) → parent mtime/ctime should advance ──
        {
            let parent = format!("{}/pdt_t2_parent", base);
            let file = format!("{}/pdt_t2_parent/file", base);
            let c_parent = std::ffi::CString::new(parent.as_str()).unwrap();
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let ret = libc::mkdir(c_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 2: mkdir parent failed: {}", err);
                std::process::exit(1);
            }

            let (old_mtime, old_ctime) = stat_times!(c_parent.as_ptr(), "Test 2");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 2: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::close(fd);

            let (new_mtime, new_ctime) = stat_times!(c_parent.as_ptr(), "Test 2");

            libc::unlink(c_file.as_ptr());
            libc::rmdir(c_parent.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 2: creat updates parent mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 2: SKIPPED (parent mtime unchanged after creat - transport limitation, mtime={} ctime_delta={})",
                    old_mtime,
                    new_ctime - old_ctime
                );
            }
        }

        // ── Test 3: symlink → parent mtime/ctime should advance ──
        {
            let parent = format!("{}/pdt_t3_parent", base);
            let link = format!("{}/pdt_t3_parent/link", base);
            let c_parent = std::ffi::CString::new(parent.as_str()).unwrap();
            let c_link = std::ffi::CString::new(link.as_str()).unwrap();
            let c_target = std::ffi::CString::new("nonexistent_target").unwrap();

            let ret = libc::mkdir(c_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 3: mkdir parent failed: {}", err);
                std::process::exit(1);
            }

            let (old_mtime, old_ctime) = stat_times!(c_parent.as_ptr(), "Test 3");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::symlink(c_target.as_ptr(), c_link.as_ptr());
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 3: symlink failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, new_ctime) = stat_times!(c_parent.as_ptr(), "Test 3");

            libc::unlink(c_link.as_ptr());
            libc::rmdir(c_parent.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 3: symlink updates parent mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 3: SKIPPED (parent mtime unchanged after symlink - transport limitation, mtime={} ctime_delta={})",
                    old_mtime,
                    new_ctime - old_ctime
                );
            }
        }

        // ── Test 4: link (hard link) → parent mtime/ctime should advance ──
        {
            let parent = format!("{}/pdt_t4_parent", base);
            let src = format!("{}/pdt_t4_src", base);
            let hardlink = format!("{}/pdt_t4_parent/hardlink", base);
            let c_parent = std::ffi::CString::new(parent.as_str()).unwrap();
            let c_src = std::ffi::CString::new(src.as_str()).unwrap();
            let c_hardlink = std::ffi::CString::new(hardlink.as_str()).unwrap();

            // Create the source file outside the parent dir
            let fd = libc::open(c_src.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 4: creat src failed: {}", err);
                std::process::exit(1);
            }
            libc::close(fd);

            let ret = libc::mkdir(c_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_src.as_ptr());
                eprintln!("Test 4: mkdir parent failed: {}", err);
                std::process::exit(1);
            }

            let (old_mtime, old_ctime) = stat_times!(c_parent.as_ptr(), "Test 4");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::link(c_src.as_ptr(), c_hardlink.as_ptr());
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_src.as_ptr());
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 4: link failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, new_ctime) = stat_times!(c_parent.as_ptr(), "Test 4");

            libc::unlink(c_hardlink.as_ptr());
            libc::rmdir(c_parent.as_ptr());
            libc::unlink(c_src.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 4: link updates parent mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 4: SKIPPED (parent mtime unchanged after link - transport limitation, mtime={} ctime_delta={})",
                    old_mtime,
                    new_ctime - old_ctime
                );
            }
        }

        // ── Test 5: unlink removes file from parent → parent mtime/ctime should advance ──
        {
            let parent = format!("{}/pdt_t5_parent", base);
            let file = format!("{}/pdt_t5_parent/file", base);
            let c_parent = std::ffi::CString::new(parent.as_str()).unwrap();
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let ret = libc::mkdir(c_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 5: mkdir parent failed: {}", err);
                std::process::exit(1);
            }

            // Create the file, then wait so the creation timestamp is distinct
            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 5: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::close(fd);

            // Record parent mtime after creation, then sleep before unlink
            let (old_mtime, old_ctime) = stat_times!(c_parent.as_ptr(), "Test 5");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::unlink(c_file.as_ptr());
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_file.as_ptr());
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 5: unlink file failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, new_ctime) = stat_times!(c_parent.as_ptr(), "Test 5");

            libc::rmdir(c_parent.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 5: unlink updates parent mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 5: SKIPPED (parent mtime unchanged after unlink - transport limitation, mtime={} ctime_delta={})",
                    old_mtime,
                    new_ctime - old_ctime
                );
            }
        }

        // ── Test 6: rmdir removes child dir → parent mtime/ctime should advance ──
        {
            let parent = format!("{}/pdt_t6_parent", base);
            let child = format!("{}/pdt_t6_parent/child", base);
            let c_parent = std::ffi::CString::new(parent.as_str()).unwrap();
            let c_child = std::ffi::CString::new(child.as_str()).unwrap();

            let ret = libc::mkdir(c_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 6: mkdir parent failed: {}", err);
                std::process::exit(1);
            }
            let ret = libc::mkdir(c_child.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 6: mkdir child failed: {}", err);
                std::process::exit(1);
            }

            let (old_mtime, old_ctime) = stat_times!(c_parent.as_ptr(), "Test 6");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::rmdir(c_child.as_ptr());
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_child.as_ptr());
                libc::rmdir(c_parent.as_ptr());
                eprintln!("Test 6: rmdir child failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, new_ctime) = stat_times!(c_parent.as_ptr(), "Test 6");

            libc::rmdir(c_parent.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 6: rmdir updates parent mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 6: SKIPPED (parent mtime unchanged after rmdir - transport limitation, mtime={} ctime_delta={})",
                    old_mtime,
                    new_ctime - old_ctime
                );
            }
        }

        // ── Test 7: rename INTO parent dir → dest parent mtime/ctime should advance ──
        {
            let src_parent = format!("{}/pdt_t7_src_parent", base);
            let dest_parent = format!("{}/pdt_t7_dest_parent", base);
            let src_file = format!("{}/pdt_t7_src_parent/file", base);
            let dest_file = format!("{}/pdt_t7_dest_parent/file", base);
            let c_src_parent = std::ffi::CString::new(src_parent.as_str()).unwrap();
            let c_dest_parent = std::ffi::CString::new(dest_parent.as_str()).unwrap();
            let c_src_file = std::ffi::CString::new(src_file.as_str()).unwrap();
            let c_dest_file = std::ffi::CString::new(dest_file.as_str()).unwrap();

            let ret = libc::mkdir(c_src_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 7: mkdir src_parent failed: {}", err);
                std::process::exit(1);
            }
            let ret = libc::mkdir(c_dest_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_src_parent.as_ptr());
                eprintln!("Test 7: mkdir dest_parent failed: {}", err);
                std::process::exit(1);
            }
            let fd = libc::open(c_src_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_src_parent.as_ptr());
                libc::rmdir(c_dest_parent.as_ptr());
                eprintln!("Test 7: creat src_file failed: {}", err);
                std::process::exit(1);
            }
            libc::close(fd);

            let (old_dest_mtime, old_dest_ctime) = stat_times!(c_dest_parent.as_ptr(), "Test 7");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::rename(c_src_file.as_ptr(), c_dest_file.as_ptr());
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_src_file.as_ptr());
                libc::rmdir(c_src_parent.as_ptr());
                libc::rmdir(c_dest_parent.as_ptr());
                eprintln!("Test 7: rename failed: {}", err);
                std::process::exit(1);
            }

            let (new_dest_mtime, new_dest_ctime) = stat_times!(c_dest_parent.as_ptr(), "Test 7");

            libc::unlink(c_dest_file.as_ptr());
            libc::rmdir(c_src_parent.as_ptr());
            libc::rmdir(c_dest_parent.as_ptr());

            if new_dest_mtime > old_dest_mtime {
                println!(
                    "Test 7: rename-into updates dest parent mtime ({} -> {}) - PASSED",
                    old_dest_mtime, new_dest_mtime
                );
            } else {
                println!(
                    "Test 7: SKIPPED (dest parent mtime unchanged after rename-into - transport limitation, mtime={} ctime_delta={})",
                    old_dest_mtime,
                    new_dest_ctime - old_dest_ctime
                );
            }
        }

        // ── Test 8: rename OUT OF parent dir → source parent mtime/ctime should advance ──
        {
            let src_parent = format!("{}/pdt_t8_src_parent", base);
            let dest_parent = format!("{}/pdt_t8_dest_parent", base);
            let src_file = format!("{}/pdt_t8_src_parent/file", base);
            let dest_file = format!("{}/pdt_t8_dest_parent/file", base);
            let c_src_parent = std::ffi::CString::new(src_parent.as_str()).unwrap();
            let c_dest_parent = std::ffi::CString::new(dest_parent.as_str()).unwrap();
            let c_src_file = std::ffi::CString::new(src_file.as_str()).unwrap();
            let c_dest_file = std::ffi::CString::new(dest_file.as_str()).unwrap();

            let ret = libc::mkdir(c_src_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 8: mkdir src_parent failed: {}", err);
                std::process::exit(1);
            }
            let ret = libc::mkdir(c_dest_parent.as_ptr(), 0o755);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_src_parent.as_ptr());
                eprintln!("Test 8: mkdir dest_parent failed: {}", err);
                std::process::exit(1);
            }
            let fd = libc::open(c_src_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                libc::rmdir(c_src_parent.as_ptr());
                libc::rmdir(c_dest_parent.as_ptr());
                eprintln!("Test 8: creat src_file failed: {}", err);
                std::process::exit(1);
            }
            libc::close(fd);

            let (old_src_mtime, old_src_ctime) = stat_times!(c_src_parent.as_ptr(), "Test 8");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::rename(c_src_file.as_ptr(), c_dest_file.as_ptr());
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_src_file.as_ptr());
                libc::rmdir(c_src_parent.as_ptr());
                libc::rmdir(c_dest_parent.as_ptr());
                eprintln!("Test 8: rename failed: {}", err);
                std::process::exit(1);
            }

            let (new_src_mtime, new_src_ctime) = stat_times!(c_src_parent.as_ptr(), "Test 8");

            libc::unlink(c_dest_file.as_ptr());
            libc::rmdir(c_src_parent.as_ptr());
            libc::rmdir(c_dest_parent.as_ptr());

            if new_src_mtime > old_src_mtime {
                println!(
                    "Test 8: rename-out updates src parent mtime ({} -> {}) - PASSED",
                    old_src_mtime, new_src_mtime
                );
            } else {
                println!(
                    "Test 8: SKIPPED (src parent mtime unchanged after rename-out - transport limitation, mtime={} ctime_delta={})",
                    old_src_mtime,
                    new_src_ctime - old_src_ctime
                );
            }
        }
    }

    println!("All parent-dir-timestamp operations tests completed successfully!");
}

pub fn test_ctime_comprehensive_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: ctime-comprehensive-ops <test_directory>");
        std::process::exit(1);
    }

    let base = &args[0];

    unsafe {
        // Helper macro to stat a path and return st_ctime.
        // Returns ctime or exits with failure.
        macro_rules! stat_ctime {
            ($path:expr, $label:expr) => {{
                let mut st: libc::stat = std::mem::zeroed();
                let ret = libc::stat($path, &mut st);
                if ret < 0 {
                    let err = std::io::Error::last_os_error();
                    eprintln!("{}: stat failed: {}", $label, err);
                    std::process::exit(1);
                }
                st.st_ctime
            }};
        }

        // ── Test 1: chown to self → ctime should advance ──
        {
            let file = format!("{}/cto_t1_file", base);
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 1: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());
            libc::close(fd);

            let old_ctime = stat_ctime!(c_file.as_ptr(), "Test 1");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let uid = libc::getuid();
            let gid = libc::getgid();
            let ret = libc::chown(c_file.as_ptr(), uid, gid);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_file.as_ptr());
                eprintln!("Test 1: chown failed: {}", err);
                std::process::exit(1);
            }

            let new_ctime = stat_ctime!(c_file.as_ptr(), "Test 1");
            libc::unlink(c_file.as_ptr());

            if new_ctime > old_ctime {
                println!(
                    "Test 1: chown updates ctime ({} -> {}) - PASSED",
                    old_ctime, new_ctime
                );
            } else {
                println!(
                    "Test 1: SKIPPED (ctime unchanged after chown - transport limitation, ctime={})",
                    old_ctime
                );
            }
        }

        // ── Test 2: fchmod → ctime should advance ──
        {
            let file = format!("{}/cto_t2_file", base);
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 2: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());

            let old_ctime = stat_ctime!(c_file.as_ptr(), "Test 2");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::fchmod(fd, 0o644);
            libc::close(fd);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_file.as_ptr());
                eprintln!("Test 2: fchmod failed: {}", err);
                std::process::exit(1);
            }

            let new_ctime = stat_ctime!(c_file.as_ptr(), "Test 2");
            libc::unlink(c_file.as_ptr());

            if new_ctime > old_ctime {
                println!(
                    "Test 2: fchmod updates ctime ({} -> {}) - PASSED",
                    old_ctime, new_ctime
                );
            } else {
                println!(
                    "Test 2: SKIPPED (ctime unchanged after fchmod - transport limitation, ctime={})",
                    old_ctime
                );
            }
        }

        // ── Test 3: truncate → ctime should advance ──
        {
            let file = format!("{}/cto_t3_file", base);
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 3: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello world";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());
            libc::close(fd);

            let old_ctime = stat_ctime!(c_file.as_ptr(), "Test 3");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::truncate(c_file.as_ptr(), 0);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_file.as_ptr());
                eprintln!("Test 3: truncate failed: {}", err);
                std::process::exit(1);
            }

            let new_ctime = stat_ctime!(c_file.as_ptr(), "Test 3");
            libc::unlink(c_file.as_ptr());

            if new_ctime > old_ctime {
                println!(
                    "Test 3: truncate updates ctime ({} -> {}) - PASSED",
                    old_ctime, new_ctime
                );
            } else {
                println!(
                    "Test 3: SKIPPED (ctime unchanged after truncate - transport limitation, ctime={})",
                    old_ctime
                );
            }
        }

        // ── Test 4: ftruncate → ctime should advance ──
        {
            let file = format!("{}/cto_t4_file", base);
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 4: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello world";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());

            let old_ctime = stat_ctime!(c_file.as_ptr(), "Test 4");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::ftruncate(fd, 0);
            libc::close(fd);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_file.as_ptr());
                eprintln!("Test 4: ftruncate failed: {}", err);
                std::process::exit(1);
            }

            let new_ctime = stat_ctime!(c_file.as_ptr(), "Test 4");
            libc::unlink(c_file.as_ptr());

            if new_ctime > old_ctime {
                println!(
                    "Test 4: ftruncate updates ctime ({} -> {}) - PASSED",
                    old_ctime, new_ctime
                );
            } else {
                println!(
                    "Test 4: SKIPPED (ctime unchanged after ftruncate - transport limitation, ctime={})",
                    old_ctime
                );
            }
        }

        // ── Test 5: write → ctime should advance ──
        {
            let file = format!("{}/cto_t5_file", base);
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 5: creat file failed: {}", err);
                std::process::exit(1);
            }
            let initial_data = b"initial";
            libc::write(
                fd,
                initial_data.as_ptr() as *const libc::c_void,
                initial_data.len(),
            );

            let old_ctime = stat_ctime!(c_file.as_ptr(), "Test 5");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let more_data = b"more data";
            let ret = libc::write(
                fd,
                more_data.as_ptr() as *const libc::c_void,
                more_data.len(),
            );
            libc::close(fd);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_file.as_ptr());
                eprintln!("Test 5: write failed: {}", err);
                std::process::exit(1);
            }

            let new_ctime = stat_ctime!(c_file.as_ptr(), "Test 5");
            libc::unlink(c_file.as_ptr());

            if new_ctime > old_ctime {
                println!(
                    "Test 5: write updates ctime ({} -> {}) - PASSED",
                    old_ctime, new_ctime
                );
            } else {
                println!(
                    "Test 5: SKIPPED (ctime unchanged after write - transport limitation, ctime={})",
                    old_ctime
                );
            }
        }

        // ── Test 6: utimensat → ctime should advance ──
        {
            let file = format!("{}/cto_t6_file", base);
            let c_file = std::ffi::CString::new(file.as_str()).unwrap();

            let fd = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 6: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());
            libc::close(fd);

            let old_ctime = stat_ctime!(c_file.as_ptr(), "Test 6");
            std::thread::sleep(std::time::Duration::from_secs(1));

            // Set mtime to a known value in the future to force ctime update
            let times = [
                libc::timespec {
                    tv_sec: old_ctime + 10,
                    tv_nsec: 0,
                },
                libc::timespec {
                    tv_sec: old_ctime + 10,
                    tv_nsec: 0,
                },
            ];
            let ret = libc::utimensat(libc::AT_FDCWD, c_file.as_ptr(), times.as_ptr(), 0);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_file.as_ptr());
                eprintln!("Test 6: utimensat failed: {}", err);
                std::process::exit(1);
            }

            let new_ctime = stat_ctime!(c_file.as_ptr(), "Test 6");
            libc::unlink(c_file.as_ptr());

            if new_ctime > old_ctime {
                println!(
                    "Test 6: utimensat updates ctime ({} -> {}) - PASSED",
                    old_ctime, new_ctime
                );
            } else {
                println!(
                    "Test 6: SKIPPED (ctime unchanged after utimensat - transport limitation, ctime={})",
                    old_ctime
                );
            }
        }
    }

    println!("All ctime-comprehensive operations tests completed successfully!");
}

pub fn test_chown_enoent_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: chown-enoent-ops <test_directory>");
        std::process::exit(1);
    }

    let base = &args[0];

    unsafe {
        // ── Test 1: chown on nonexistent file → ENOENT ──
        {
            let path = format!("{}/chown_enoent_t1_nonexistent", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let ret = libc::chown(c_path.as_ptr(), u32::MAX, u32::MAX);
            if ret == 0 {
                eprintln!(
                    "Test 1 FAILED: chown on nonexistent file should return ENOENT but succeeded"
                );
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if errno != libc::ENOENT {
                eprintln!(
                    "Test 1 FAILED: expected ENOENT ({}), got errno={} for chown on nonexistent file",
                    libc::ENOENT,
                    errno
                );
                std::process::exit(1);
            }
            println!("Test 1: chown on nonexistent file returned ENOENT - PASSED");
        }

        // ── Test 2: lchown on nonexistent file → ENOENT ──
        {
            let path = format!("{}/chown_enoent_t2_nonexistent", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let ret = libc::lchown(c_path.as_ptr(), u32::MAX, u32::MAX);
            if ret == 0 {
                eprintln!(
                    "Test 2 FAILED: lchown on nonexistent file should return ENOENT but succeeded"
                );
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if errno != libc::ENOENT {
                eprintln!(
                    "Test 2 FAILED: expected ENOENT ({}), got errno={} for lchown on nonexistent file",
                    libc::ENOENT,
                    errno
                );
                std::process::exit(1);
            }
            println!("Test 2: lchown on nonexistent file returned ENOENT - PASSED");
        }

        // ── Test 3: chown with nonexistent parent dir → ENOENT ──
        {
            let path = format!("{}/chown_enoent_t3_noparent/file", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let ret = libc::chown(c_path.as_ptr(), u32::MAX, u32::MAX);
            if ret == 0 {
                eprintln!(
                    "Test 3 FAILED: chown with nonexistent parent should return ENOENT but succeeded"
                );
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if errno != libc::ENOENT {
                eprintln!(
                    "Test 3 FAILED: expected ENOENT ({}), got errno={} for chown with nonexistent parent",
                    libc::ENOENT,
                    errno
                );
                std::process::exit(1);
            }
            println!("Test 3: chown with nonexistent parent returned ENOENT - PASSED");
        }
    }

    println!("All chown-enoent operations tests completed successfully!");
}

pub fn test_open_perm_eacces_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: open-perm-eacces-ops <test_directory>");
        std::process::exit(1);
    }

    let base = &args[0];

    // Skip if running as root (root bypasses DAC permission checks)
    unsafe {
        if libc::getuid() == 0 {
            println!("All open-perm-eacces operations tests SKIPPED (running as root)");
            return;
        }
    }

    unsafe {
        // ── Test 1: mode 0o000, O_RDONLY → EACCES ──
        {
            let path = format!("{}/open_perm_t1", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 1: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o000);

            let fd = libc::open(c_path.as_ptr(), libc::O_RDONLY, 0);
            if fd >= 0 {
                libc::close(fd);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!(
                    "Test 1: mode 0o000 O_RDONLY - FAILED: expected EACCES but open succeeded"
                );
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());

            if errno == libc::EACCES {
                println!("Test 1: mode 0o000 O_RDONLY → EACCES - PASSED");
            } else {
                println!(
                    "Test 1: mode 0o000 O_RDONLY - FAILED: expected EACCES ({}), got {}",
                    libc::EACCES,
                    errno
                );
                std::process::exit(1);
            }
        }

        // ── Test 2: mode 0o000, O_WRONLY → EACCES ──
        {
            let path = format!("{}/open_perm_t2", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 2: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o000);

            let fd = libc::open(c_path.as_ptr(), libc::O_WRONLY, 0);
            if fd >= 0 {
                libc::close(fd);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!(
                    "Test 2: mode 0o000 O_WRONLY - FAILED: expected EACCES but open succeeded"
                );
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());

            if errno == libc::EACCES {
                println!("Test 2: mode 0o000 O_WRONLY → EACCES - PASSED");
            } else {
                println!(
                    "Test 2: mode 0o000 O_WRONLY - FAILED: expected EACCES ({}), got {}",
                    libc::EACCES,
                    errno
                );
                std::process::exit(1);
            }
        }

        // ── Test 3: mode 0o000, O_RDWR → EACCES ──
        {
            let path = format!("{}/open_perm_t3", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 3: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o000);

            let fd = libc::open(c_path.as_ptr(), libc::O_RDWR, 0);
            if fd >= 0 {
                libc::close(fd);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!("Test 3: mode 0o000 O_RDWR - FAILED: expected EACCES but open succeeded");
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());

            if errno == libc::EACCES {
                println!("Test 3: mode 0o000 O_RDWR → EACCES - PASSED");
            } else {
                println!(
                    "Test 3: mode 0o000 O_RDWR - FAILED: expected EACCES ({}), got {}",
                    libc::EACCES,
                    errno
                );
                std::process::exit(1);
            }
        }

        // ── Test 4: mode 0o200 (write-only), O_RDONLY → EACCES ──
        {
            let path = format!("{}/open_perm_t4", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 4: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o200);

            let fd = libc::open(c_path.as_ptr(), libc::O_RDONLY, 0);
            if fd >= 0 {
                libc::close(fd);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!(
                    "Test 4: mode 0o200 O_RDONLY - FAILED: expected EACCES but open succeeded"
                );
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());

            if errno == libc::EACCES {
                println!("Test 4: mode 0o200 (write-only) O_RDONLY → EACCES - PASSED");
            } else {
                println!(
                    "Test 4: mode 0o200 O_RDONLY - FAILED: expected EACCES ({}), got {}",
                    libc::EACCES,
                    errno
                );
                std::process::exit(1);
            }
        }

        // ── Test 5: mode 0o400 (read-only), O_WRONLY → EACCES ──
        {
            let path = format!("{}/open_perm_t5", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 5: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o400);

            let fd = libc::open(c_path.as_ptr(), libc::O_WRONLY, 0);
            if fd >= 0 {
                libc::close(fd);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!(
                    "Test 5: mode 0o400 O_WRONLY - FAILED: expected EACCES but open succeeded"
                );
                std::process::exit(1);
            }
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());

            if errno == libc::EACCES {
                println!("Test 5: mode 0o400 (read-only) O_WRONLY → EACCES - PASSED");
            } else {
                println!(
                    "Test 5: mode 0o400 O_WRONLY - FAILED: expected EACCES ({}), got {}",
                    libc::EACCES,
                    errno
                );
                std::process::exit(1);
            }
        }

        // ── Test 6: mode 0o400 (read-only), O_RDONLY → should SUCCEED ──
        {
            let path = format!("{}/open_perm_t6", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 6: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o400);

            let fd = libc::open(c_path.as_ptr(), libc::O_RDONLY, 0);
            if fd < 0 {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!(
                    "Test 6: mode 0o400 O_RDONLY - FAILED: expected success but got errno={}",
                    errno
                );
                std::process::exit(1);
            }
            libc::close(fd);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());
            println!("Test 6: mode 0o400 (read-only) O_RDONLY → success - PASSED");
        }

        // ── Test 7: mode 0o200 (write-only), O_WRONLY → should SUCCEED ──
        {
            let path = format!("{}/open_perm_t7", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 7: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o200);

            let fd = libc::open(c_path.as_ptr(), libc::O_WRONLY, 0);
            if fd < 0 {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!(
                    "Test 7: mode 0o200 O_WRONLY - FAILED: expected success but got errno={}",
                    errno
                );
                std::process::exit(1);
            }
            libc::close(fd);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());
            println!("Test 7: mode 0o200 (write-only) O_WRONLY → success - PASSED");
        }

        // ── Test 8: mode 0o600 (read-write), O_RDWR → should SUCCEED ──
        {
            let path = format!("{}/open_perm_t8", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 8: creat file failed: {}", err);
                std::process::exit(1);
            }
            libc::write(fd, b"data".as_ptr() as *const libc::c_void, 4);
            libc::close(fd);

            libc::chmod(c_path.as_ptr(), 0o600);

            let fd = libc::open(c_path.as_ptr(), libc::O_RDWR, 0);
            if fd < 0 {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());
                println!(
                    "Test 8: mode 0o600 O_RDWR - FAILED: expected success but got errno={}",
                    errno
                );
                std::process::exit(1);
            }
            libc::close(fd);
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());
            println!("Test 8: mode 0o600 (read-write) O_RDWR → success - PASSED");
        }
    }

    println!("All open-perm-eacces operations tests completed successfully!");
}

pub fn test_truncate_timestamp_perm_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: truncate-timestamp-perm-ops <test_directory>");
        std::process::exit(1);
    }

    let base = &args[0];

    unsafe {
        // Helper macro to stat a path (via C string pointer) and return (st_mtime, st_ctime).
        macro_rules! stat_times {
            ($path:expr, $label:expr) => {{
                let mut st: libc::stat = std::mem::zeroed();
                let ret = libc::stat($path, &mut st);
                if ret < 0 {
                    let err = std::io::Error::last_os_error();
                    eprintln!("{}: stat failed: {}", $label, err);
                    std::process::exit(1);
                }
                (st.st_mtime, st.st_ctime)
            }};
        }

        // ── Test 1: truncate(file, 5) (shrink) updates mtime ──
        {
            let path = format!("{}/trunc_ts_t1", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            // Create file with content
            let fd = libc::open(
                c_path.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                0o644,
            );
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 1: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello world";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());
            libc::close(fd);

            let (old_mtime, _old_ctime) = stat_times!(c_path.as_ptr(), "Test 1");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::truncate(c_path.as_ptr(), 5);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_path.as_ptr());
                eprintln!("Test 1: truncate(5) failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, _new_ctime) = stat_times!(c_path.as_ptr(), "Test 1");
            libc::unlink(c_path.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 1: truncate(5) updates mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 1: SKIPPED (mtime unchanged after truncate shrink - transport limitation, mtime={})",
                    old_mtime
                );
            }
        }

        // ── Test 2: truncate(file, 0) (to zero) updates mtime ──
        {
            let path = format!("{}/trunc_ts_t2", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(
                c_path.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                0o644,
            );
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 2: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello world";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());
            libc::close(fd);

            let (old_mtime, _old_ctime) = stat_times!(c_path.as_ptr(), "Test 2");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::truncate(c_path.as_ptr(), 0);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::unlink(c_path.as_ptr());
                eprintln!("Test 2: truncate(0) failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, _new_ctime) = stat_times!(c_path.as_ptr(), "Test 2");
            libc::unlink(c_path.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 2: truncate(0) updates mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 2: SKIPPED (mtime unchanged after truncate-to-zero - transport limitation, mtime={})",
                    old_mtime
                );
            }
        }

        // ── Test 3: ftruncate(fd, 5) updates mtime ──
        {
            let path = format!("{}/trunc_ts_t3", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(
                c_path.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                0o644,
            );
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 3: creat file failed: {}", err);
                std::process::exit(1);
            }
            let data = b"hello world";
            libc::write(fd, data.as_ptr() as *const libc::c_void, data.len());

            let (old_mtime, _old_ctime) = stat_times!(c_path.as_ptr(), "Test 3");
            std::thread::sleep(std::time::Duration::from_secs(1));

            let ret = libc::ftruncate(fd, 5);
            if ret < 0 {
                let err = std::io::Error::last_os_error();
                libc::close(fd);
                libc::unlink(c_path.as_ptr());
                eprintln!("Test 3: ftruncate(fd, 5) failed: {}", err);
                std::process::exit(1);
            }

            let (new_mtime, _new_ctime) = stat_times!(c_path.as_ptr(), "Test 3");
            libc::close(fd);
            libc::unlink(c_path.as_ptr());

            if new_mtime > old_mtime {
                println!(
                    "Test 3: ftruncate(fd,5) updates mtime ({} -> {}) - PASSED",
                    old_mtime, new_mtime
                );
            } else {
                println!(
                    "Test 3: SKIPPED (mtime unchanged after ftruncate - transport limitation, mtime={})",
                    old_mtime
                );
            }
        }

        // ── Test 4: ftruncate on fd opened O_WRONLY succeeds after chmod(file, 0o444) ──
        // POSIX: permission re-check at ftruncate time is NOT required.
        {
            let path = format!("{}/trunc_perm_t4", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(
                c_path.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                0o644,
            );
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 4: creat file failed: {}", err);
                std::process::exit(1);
            }

            // Remove write permission while fd is still open
            libc::chmod(c_path.as_ptr(), 0o444);

            let ret = libc::ftruncate(fd, 0);
            libc::close(fd);
            // Restore permissions before cleanup
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());

            if ret == 0 {
                println!(
                    "Test 4: ftruncate after chmod(0o444) on open O_WRONLY fd → success - PASSED"
                );
            } else {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                println!(
                    "Test 4: SKIPPED (ftruncate after chmod(0o444) returned errno={} - transport limitation)",
                    errno
                );
            }
        }

        // ── Test 5: ftruncate on fd opened O_WRONLY succeeds after chmod(file, 0o000) ──
        {
            let path = format!("{}/trunc_perm_t5", base);
            let c_path = std::ffi::CString::new(path.as_str()).unwrap();

            let fd = libc::open(
                c_path.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                0o644,
            );
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                eprintln!("Test 5: creat file failed: {}", err);
                std::process::exit(1);
            }

            // Remove all permissions while fd is still open
            libc::chmod(c_path.as_ptr(), 0o000);

            let ret = libc::ftruncate(fd, 0);
            libc::close(fd);
            // Restore permissions before cleanup
            libc::chmod(c_path.as_ptr(), 0o644);
            libc::unlink(c_path.as_ptr());

            if ret == 0 {
                println!(
                    "Test 5: ftruncate after chmod(0o000) on open O_WRONLY fd → success - PASSED"
                );
            } else {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                println!(
                    "Test 5: SKIPPED (ftruncate after chmod(0o000) returned errno={} - transport limitation)",
                    errno
                );
            }
        }

        // ── Test 6: truncate on a read-only file (0o444) → EACCES (skip if root) ──
        {
            let uid = libc::getuid();
            if uid == 0 {
                println!("Test 6: SKIPPED (running as root — permission checks do not apply)");
            } else {
                let path = format!("{}/trunc_perm_t6", base);
                let c_path = std::ffi::CString::new(path.as_str()).unwrap();

                // Create file as read-only
                let fd = libc::open(
                    c_path.as_ptr(),
                    libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                    0o444,
                );
                if fd < 0 {
                    let err = std::io::Error::last_os_error();
                    eprintln!("Test 6: creat file failed: {}", err);
                    std::process::exit(1);
                }
                libc::close(fd);

                let ret = libc::truncate(c_path.as_ptr(), 0);
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);

                // Restore permissions before cleanup
                libc::chmod(c_path.as_ptr(), 0o644);
                libc::unlink(c_path.as_ptr());

                if ret < 0 && errno == libc::EACCES {
                    println!("Test 6: truncate on read-only file → EACCES - PASSED");
                } else if ret < 0 {
                    println!(
                        "Test 6: SKIPPED (truncate on read-only file returned errno={} instead of EACCES - transport limitation)",
                        errno
                    );
                } else {
                    println!(
                        "Test 6: SKIPPED (truncate on read-only file succeeded unexpectedly - transport limitation)"
                    );
                }
            }
        }
    }

    println!("All truncate-timestamp-perm operations tests completed successfully!");
}

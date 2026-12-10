use std::path::{Path, PathBuf};

fn find_profile_dir(out_dir: &Path) -> Option<PathBuf> {
    let mut cur = out_dir;
    while let Some(parent) = cur.parent() {
        if cur.file_name().and_then(|n| n.to_str()) == Some("build") {
            return Some(parent.to_path_buf());
        }
        cur = parent;
    }
    None
}

#[cfg(target_os = "linux")]
fn find_cef_runtime_dir(profile_dir: &Path) -> Option<PathBuf> {
    // 1. Check CEF_PATH (including versioned subdirectories created by cef-dll-sys)
    if let Ok(cef_path) = std::env::var("CEF_PATH") {
        let base = PathBuf::from(cef_path);
        if base.join("libcef.so").is_file() {
            return Some(base);
        }
        if let Ok(entries) = std::fs::read_dir(&base) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("cef_linux_x86_64");
                if candidate.join("libcef.so").is_file() {
                    return Some(candidate);
                }
                let candidate_arm = entry.path().join("cef_linux_aarch64");
                if candidate_arm.join("libcef.so").is_file() {
                    return Some(candidate_arm);
                }
            }
        }
    }

    // 2. Fallback: cef-dll-sys copies runtime files to target/{profile}/build under newer Cargo layouts
    let build_dir = profile_dir.join("build");
    if build_dir.join("libcef.so").is_file() {
        return Some(build_dir);
    }

    None
}

#[cfg(target_os = "linux")]
fn link_cef_runtime_files(cef_dir: &Path, profile_dir: &Path) {
    use std::os::unix::fs::symlink;

    const RUNTIME_ENTRIES: &[&str] = &[
        "libcef.so",
        "libEGL.so",
        "libGLESv2.so",
        "libvk_swiftshader.so",
        "libvulkan.so.1",
        "vk_swiftshader_icd.json",
        "icudtl.dat",
        "v8_context_snapshot.bin",
        "snapshot_blob.bin",
        "resources.pak",
        "chrome_100_percent.pak",
        "chrome_200_percent.pak",
        "locales",
    ];

    for name in RUNTIME_ENTRIES {
        let src = cef_dir.join(name);
        if !src.exists() {
            continue;
        }
        let dst = profile_dir.join(name);
        if let Ok(meta) = std::fs::symlink_metadata(&dst) {
            if meta.file_type().is_symlink() {
                if std::fs::read_link(&dst).ok().as_deref() == Some(src.as_path()) {
                    continue;
                }
                let _ = std::fs::remove_file(&dst);
            } else {
                continue;
            }
        }
        let _ = symlink(&src, &dst);
    }
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=CEF_PATH");

    #[cfg(target_os = "linux")]
    {
        // Allow the rowser binary to locate libcef.so sitting next to it in target/{debug,release},
        // and ensure libcef.so precedes libc.so.6 in DT_NEEDED so CEF's close() interposer
        // resolves libc's close via dlsym(RTLD_NEXT, "close").
        println!("cargo::rustc-link-arg=-Wl,-rpath,$ORIGIN");
        println!("cargo::rustc-link-arg=-Wl,--disable-new-dtags");

        if let Ok(out_dir) = std::env::var("OUT_DIR")
            && let Some(profile_dir) = find_profile_dir(Path::new(&out_dir))
            && let Some(cef_dir) = find_cef_runtime_dir(&profile_dir)
        {
            link_cef_runtime_files(&cef_dir, &profile_dir);
            println!("cargo::rustc-link-search=native={}", cef_dir.display());
            println!("cargo::rustc-link-lib=dylib=cef");
        }
    }
}

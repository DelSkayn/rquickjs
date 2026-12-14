use std::{
    env,
    ffi::OsStr,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process,
};

const QUICKJS_TURBO_DEFAULT_VERSION: &str = "v0.17.0-turbo.13";

fn turbo_sdk_asset(target: &str, crt_static: bool) -> Option<(&'static str, &'static str)> {
    match target {
        "x86_64-unknown-linux-gnu" => Some((
            "linux-x86_64-sdk.tar.gz",
            "b59bfd78a77bdb736d8b92434bc53e02389d000522e329d9d12d9b6c799a5f7a",
        )),
        "aarch64-unknown-linux-gnu" => Some((
            "linux-aarch64-sdk.tar.gz",
            "fdd9eba9d7b475a1d45cff88e27ee7c48d2be276b837f81d85e54520635ce266",
        )),
        "x86_64-unknown-linux-musl" => Some((
            "linux-x86_64-musl-sdk.tar.gz",
            "747bee279066f6ac273e9d1583581381bd8ddb0f3ca8bd24e554d25406f782bd",
        )),
        "aarch64-unknown-linux-musl" => Some((
            "linux-aarch64-musl-sdk.tar.gz",
            "b728d73efa01ede2c44a05b4e7fe6c03bcf455459070935513fec80cfcda54c0",
        )),
        "aarch64-apple-darwin" => Some((
            "macos-arm64-sdk.tar.gz",
            "c0dc260c5c073d92ad8d3cbd53a335729a56b84c417d4782a53b2aa5a80a0d77",
        )),
        "x86_64-apple-darwin" => Some((
            "macos-x86_64-sdk.tar.gz",
            "cb132e1ff11d79fea6bcc321855f08d5a9a4a12468c7842b883abc3993687261",
        )),
        "x86_64-pc-windows-msvc" if crt_static => Some((
            "windows-x86_64-msvc-mt-sdk.zip",
            "f454fda609e2b8ab637d3b9a559a287edb1d89d00f0957fb190704fc975fca7b",
        )),
        "x86_64-pc-windows-msvc" => Some((
            "windows-x86_64-msvc-md-sdk.zip",
            "b998a86a307d2a91d62acfa443f2ec5fc48fb123bb3b420892bd6bd1e7ac7faa",
        )),
        "x86_64-pc-windows-gnu" => Some((
            "windows-x86_64-mingw-sdk.zip",
            "57af0b370108ca1e3612113a668d87ceaf2550b383ccb057e854e6806b05af80",
        )),
        _ => None,
    }
}

/// Minimal FIPS 180-4 SHA-256 implementation to verify downloaded SDK archives
/// without adding extra build-dependencies.
fn sha256_file_hex(path: &Path) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }

    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut file = fs::File::open(path).expect("failed to open SDK archive for SHA-256 check");
    let mut buf = [0u8; 8192];
    let mut block = [0u8; 64];
    let mut block_len = 0usize;
    let mut total_len = 0u64;

    loop {
        let n = file.read(&mut buf).expect("failed to read SDK archive");
        if n == 0 {
            break;
        }
        total_len += n as u64;
        let mut offset = 0;
        while offset < n {
            let take = (64 - block_len).min(n - offset);
            block[block_len..block_len + take].copy_from_slice(&buf[offset..offset + take]);
            block_len += take;
            offset += take;
            if block_len == 64 {
                compress(&mut state, &block);
                block_len = 0;
            }
        }
    }

    block[block_len] = 0x80;
    block_len += 1;
    if block_len > 56 {
        block[block_len..64].fill(0);
        compress(&mut state, &block);
        block_len = 0;
    }
    block[block_len..56].fill(0);
    block[56..64].copy_from_slice(&(total_len * 8).to_be_bytes());
    compress(&mut state, &block);

    let mut hex = String::with_capacity(64);
    for word in state {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{word:08x}");
    }
    hex
}

fn verify_archive_sha256(archive_path: &Path, expected: &str) {
    let actual = sha256_file_hex(archive_path);
    if !actual.eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(archive_path);
        panic!(
            "SHA-256 mismatch for {}: expected {}, got {}",
            archive_path.display(),
            expected,
            actual
        );
    }
}

fn download_turbo_sdk(out_dir: &Path, target: &str, crt_static: bool) -> PathBuf {
    let version = env::var("QUICKJS_TURBO_VERSION")
        .unwrap_or_else(|_| QUICKJS_TURBO_DEFAULT_VERSION.to_string());
    let (suffix, pinned_sha256) = turbo_sdk_asset(target, crt_static).unwrap_or_else(|| {
        panic!(
            "No prebuilt QuickJS-Turbo SDK for target `{target}`. \
             Set QUICKJS_TURBO_SOURCE_DIR to build from source."
        )
    });

    let expected_sha256 = if let Ok(custom) = env::var("QUICKJS_TURBO_SHA256") {
        Some(custom)
    } else if version == QUICKJS_TURBO_DEFAULT_VERSION {
        Some(pinned_sha256.to_string())
    } else {
        println!(
            "cargo:warning=QUICKJS_TURBO_VERSION={version} overrides default; \
             set QUICKJS_TURBO_SHA256 to verify archive integrity"
        );
        None
    };

    let sdk_dir = out_dir.join(format!("quickjs-turbo-{version}-{target}"));
    let lib_dir = sdk_dir.join("lib");
    if lib_dir.join("libqjs.a").exists() || lib_dir.join("qjs.lib").exists() {
        return sdk_dir;
    }

    fs::create_dir_all(&sdk_dir).unwrap();
    let archive_name = format!("quickjs-turbo-{version}-{suffix}");
    let archive_path = out_dir.join(&archive_name);

    if !archive_path.exists() {
        let tmp_path = out_dir.join(format!("{archive_name}.part"));
        let url = format!(
            "https://github.com/rowanellis-113/quickjs-turbo/releases/download/{version}/{archive_name}"
        );
        let status = process::Command::new("curl")
            .args([
                "-fsSL",
                "-o",
                tmp_path.to_string_lossy().as_ref(),
                url.as_str(),
            ])
            .status()
            .expect("failed to invoke curl to download QuickJS-Turbo SDK");
        assert!(
            status.success(),
            "failed to download QuickJS-Turbo SDK from {url}"
        );
        if let Some(expected) = expected_sha256.as_deref() {
            verify_archive_sha256(&tmp_path, expected);
        }
        fs::rename(&tmp_path, &archive_path).expect("failed to finalize downloaded SDK archive");
    } else if let Some(expected) = expected_sha256.as_deref() {
        verify_archive_sha256(&archive_path, expected);
    }

    let tar_bin = if cfg!(windows) && archive_name.ends_with(".zip") {
        let system_tar = Path::new(r"C:\Windows\System32\tar.exe");
        if system_tar.exists() {
            system_tar.as_os_str()
        } else {
            OsStr::new("tar")
        }
    } else {
        OsStr::new("tar")
    };
    let status = process::Command::new(tar_bin)
        .args([
            "-xf",
            archive_path.to_string_lossy().as_ref(),
            "--strip-components=1",
            "-C",
            sdk_dir.to_string_lossy().as_ref(),
        ])
        .status()
        .expect("failed to invoke tar to extract QuickJS-Turbo SDK");
    assert!(
        status.success(),
        "failed to extract QuickJS-Turbo SDK archive {}",
        archive_path.display()
    );
    sdk_dir
}

fn build_turbo_from_source(
    source_dir: &Path,
    out_dir: &Path,
    target_os: &str,
    crt_static: bool,
) -> PathBuf {
    let build_dir = out_dir.join("turbo-build");
    let install_dir = out_dir.join("turbo-sdk");
    let lib_dir = install_dir.join("lib");
    if lib_dir.join("libqjs.a").exists() || lib_dir.join("qjs.lib").exists() {
        return install_dir;
    }

    let mut cfg = process::Command::new("cmake");
    cfg.arg("-S")
        .arg(source_dir)
        .arg("-B")
        .arg(&build_dir)
        .arg("-G")
        .arg("Ninja")
        .arg("-DCMAKE_BUILD_TYPE=Release")
        .arg("-DQJS_BUILD_CLI=OFF")
        .arg("-DQJS_ENABLE_INSTALL=ON")
        .arg("-DCMAKE_INSTALL_LIBDIR=lib")
        .arg(format!("-DCMAKE_INSTALL_PREFIX={}", install_dir.display()));

    if target_os != "windows" {
        // Required so `rquickjs-macro` (a `-shared` proc-macro crate) can link `libqjs.a` on ELF.
        cfg.arg("-DCMAKE_POSITION_INDEPENDENT_CODE=ON");
    }
    if target_os == "linux"
        && env::var_os("CC").is_none()
        && process::Command::new("gcc-13")
            .arg("--version")
            .stdout(process::Stdio::null())
            .stderr(process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    {
        cfg.arg("-DCMAKE_C_COMPILER=gcc-13");
    }
    if target_os == "windows" {
        let crt = if crt_static {
            "MultiThreaded"
        } else {
            "MultiThreadedDLL"
        };
        cfg.arg(format!("-DCMAKE_MSVC_RUNTIME_LIBRARY={crt}"));
    }
    if target_os == "macos" {
        let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
        let arch = match target_arch.as_str() {
            "aarch64" => "arm64",
            "x86_64" => "x86_64",
            other => other,
        };
        cfg.arg(format!("-DCMAKE_OSX_ARCHITECTURES={arch}"));
    }

    let status = cfg
        .status()
        .expect("failed to invoke cmake for QuickJS-Turbo");
    assert!(status.success(), "cmake configure failed for QuickJS-Turbo");

    let status = process::Command::new("cmake")
        .args([
            "--build",
            build_dir.to_string_lossy().as_ref(),
            "--target",
            "qjs",
            "--parallel",
        ])
        .status()
        .expect("failed to build QuickJS-Turbo");
    assert!(status.success(), "cmake build failed for QuickJS-Turbo");

    let status = process::Command::new("cmake")
        .args(["--install", build_dir.to_string_lossy().as_ref()])
        .status()
        .expect("failed to install QuickJS-Turbo");
    assert!(status.success(), "cmake install failed for QuickJS-Turbo");

    install_dir
}

pub fn build(src_dir: &Path, out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=QUICKJS_TURBO_SDK_DIR");
    println!("cargo:rerun-if-env-changed=QUICKJS_TURBO_SOURCE_DIR");
    println!("cargo:rerun-if-env-changed=QUICKJS_TURBO_VERSION");
    println!("cargo:rerun-if-env-changed=QUICKJS_TURBO_SHA256");

    let target = env::var("TARGET").unwrap();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let crt_static = env::var("CARGO_CFG_TARGET_FEATURE")
        .map(|f| f.split(',').any(|feat| feat == "crt-static"))
        .unwrap_or(false);

    let (sdk_dir, is_external_sdk) = if let Ok(dir) = env::var("QUICKJS_TURBO_SDK_DIR") {
        (PathBuf::from(dir), true)
    } else if let Ok(dir) = env::var("QUICKJS_TURBO_SOURCE_DIR") {
        (
            build_turbo_from_source(Path::new(&dir), out_dir, &target_os, crt_static),
            false,
        )
    } else {
        (download_turbo_sdk(out_dir, &target, crt_static), false)
    };

    let lib_dir = sdk_dir.join("lib");
    let inc_dir = sdk_dir.join("include");
    let lib_file = if lib_dir.join("libqjs.a").exists() {
        lib_dir.join("libqjs.a")
    } else if lib_dir.join("qjs.lib").exists() {
        lib_dir.join("qjs.lib")
    } else {
        panic!(
            "QuickJS-Turbo SDK at {} is missing lib/libqjs.a or lib/qjs.lib",
            sdk_dir.display()
        );
    };

    if is_external_sdk {
        println!("cargo:rerun-if-changed={}", lib_file.display());
        let header = inc_dir.join("quickjs.h");
        if header.exists() {
            println!("cargo:rerun-if-changed={}", header.display());
        }
    }

    fs::copy(
        src_dir.join("quickjs-atom.h"),
        out_dir.join("quickjs-atom.h"),
    )
    .expect("Unable to copy quickjs-atom.h");
    fs::copy("quickjs.bind.h", out_dir.join("quickjs.bind.h"))
        .expect("Unable to copy quickjs.bind.h");

    let defines: Vec<(String, Option<&str>)> = vec![("_GNU_SOURCE".into(), None)];
    let bindgen_cflags = vec![
        format!("-I{}", inc_dir.display()),
        format!("-I{}", out_dir.display()),
    ];
    crate::bindgen(
        out_dir,
        out_dir.join("quickjs.bind.h"),
        &defines,
        bindgen_cflags,
    );

    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static=qjs");
    if target_os == "linux" {
        println!("cargo:rustc-link-lib=m");
        println!("cargo:rustc-link-lib=dl");
    } else if target_os == "android" {
        println!("cargo:rustc-link-lib=m");
    }
}

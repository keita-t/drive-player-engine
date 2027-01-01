//! Finds the FFmpeg libraries for the target and links them.

use std::{env, fs, path::Path, path::PathBuf};

/// The libraries, in the order a linker wants them, with the major version they have to have: that src/bindings.rs describes,
/// or, for libswresample, that libavcodec was built with. Only libavcodec uses that one, but GNU ld has to be shown it.
const LIBRARIES: [(&str, u32); 4] = [("avformat", 63), ("avcodec", 63), ("swresample", 7), ("avutil", 61)];

fn main() {
    let target = env::var("TARGET").unwrap();
    println!("cargo:rerun-if-env-changed=FFMPEG_PREFIX");
    println!("cargo:rerun-if-env-changed=DPE_BUILD_DIR");
    println!("cargo:rerun-if-changed=build.rs");

    let prefix = env::var_os("FFMPEG_PREFIX").map_or_else(|| default_prefix(&target), PathBuf::from);
    let (include, lib) = (prefix.join("include"), prefix.join("lib"));
    assert!(
        include.is_dir() && lib.is_dir(),
        "there is no FFmpeg for {target} in {}.\nRun `third-party/ffmpeg/build.sh {target}`, or set FFMPEG_PREFIX to where it is installed.",
        prefix.display(),
    );
    println!("cargo:rerun-if-changed={}", include.display());

    for (library, major) in LIBRARIES {
        check_version(&include, library, major);
        println!("cargo:rustc-link-lib=dylib={library}{}", suffix(&lib, library));
    }

    // Cargo lets programs it runs find shared libraries in its own target directory, and only there.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("lib");
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();
    for entry in fs::read_dir(&lib).unwrap().map(Result::unwrap) {
        if entry.path().is_file() {
            fs::copy(entry.path(), out.join(entry.file_name())).unwrap();
        }
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:lib_dir={}", lib.display());
}

/// Where third-party/ffmpeg/build.sh installs the build for `target`.
fn default_prefix(target: &str) -> PathBuf {
    let root = Path::new(&env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..").canonicalize().unwrap();
    let work = env::var_os("DPE_BUILD_DIR").map_or_else(|| root.join(".local_build"), PathBuf::from);
    work.join("ffmpeg").join(target)
}

/// The structures in src/bindings.rs are those of one major version, and reading another's through them would be reading
/// garbage.
fn check_version(include: &Path, library: &str, expected: u32) {
    let header = ["version_major.h", "version.h"].map(|name| include.join(format!("lib{library}")).join(name));
    let define = format!("#define LIB{}_VERSION_MAJOR", library.to_uppercase());
    let major: Option<u32> = header
        .iter()
        .filter_map(|header| fs::read_to_string(header).ok())
        .find_map(|text| text.lines().find_map(|line| line.strip_prefix(&define)?.trim().parse().ok()));
    assert_eq!(major, Some(expected), "lib{library} is not the version src/bindings.rs describes: run generate.sh");
}

/// What the recipe appends to the libraries' names, or nothing for an FFmpeg that was installed by other means.
fn suffix(lib: &Path, library: &str) -> &'static str {
    let ours = ["so", "dylib"].iter().any(|extension| lib.join(format!("lib{library}-dpe.{extension}")).exists());
    if ours { "-dpe" } else { "" }
}

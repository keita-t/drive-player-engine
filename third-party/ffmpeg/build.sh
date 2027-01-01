#!/usr/bin/env bash
# Builds the FFmpeg libraries the engine links, from the pinned release, under the LGPL 2.1 or later only.
#
#   third-party/ffmpeg/build.sh [target...]
#
# A target is a Rust target triple; without one, this machine's. Each is installed into
# .local_build/ffmpeg/<triple>/ (include/, lib/, build-info.txt), where crates/ffmpeg-sys looks for it. A target
# whose recipe has not changed since it was last built is left as it is. DPE_BUILD_DIR names another directory in
# place of .local_build, to this script and to that crate.
#
#   x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu, *-apple-darwin   the machine itself
#   aarch64-linux-android, x86_64-linux-android                           needs ANDROID_NDK_HOME or ANDROID_HOME
#
# Shared libraries, so that whoever receives the engine can replace FFmpeg with a build of their own, as the LGPL
# asks. Their names carry a suffix (libavcodec-dpe.so): a distribution's own FFmpeg often has the same
# version and is often configured under the GPL, and must never be loaded in their place.
set -euo pipefail

readonly HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly ROOT="$(cd "$HERE/../.." && pwd)"
readonly WORK="${DPE_BUILD_DIR:-$ROOT/.local_build}"
readonly SUFFIX="-dpe"
# The lowest Android version the libraries run on: DrivePlayer's minSdk.
readonly ANDROID_API=26

log() { printf '[ffmpeg] %s\n' "$*"; }
die() { printf '[ffmpeg] error: %s\n' "$*" >&2; exit 1; }

property() { sed -n "s/^$1=//p" "$HERE/source.properties"; }

readonly VERSION="$(property version)"
readonly URL="$(property url)"
readonly SHA256="$(property sha256)"
readonly SOURCE="$WORK/ffmpeg/src/ffmpeg-$VERSION"

sha256_of() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi | cut -d' ' -f1; }

jobs_count() { getconf _NPROCESSORS_ONLN 2>/dev/null || echo 2; }

host_triple() {
    case "$(uname -s)-$(uname -m)" in
        Linux-x86_64) echo x86_64-unknown-linux-gnu ;;
        Linux-aarch64) echo aarch64-unknown-linux-gnu ;;
        Darwin-x86_64) echo x86_64-apple-darwin ;;
        Darwin-arm64) echo aarch64-apple-darwin ;;
        *) die "no recipe for this machine ($(uname -s) $(uname -m)); name a target" ;;
    esac
}

fetch_source() {
    [ -f "$SOURCE/configure" ] && return
    local archive="$WORK/downloads/ffmpeg-$VERSION.tar.xz"
    mkdir -p "$(dirname "$archive")" "$(dirname "$SOURCE")"
    if [ ! -f "$archive" ] || [ "$(sha256_of "$archive")" != "$SHA256" ]; then
        log "downloading $URL"
        curl -fsSL --retry 3 -o "$archive.part" "$URL"
        mv "$archive.part" "$archive"
    fi
    [ "$(sha256_of "$archive")" = "$SHA256" ] || die "$archive is not the pinned release (source.properties)"
    log "extracting $(basename "$archive")"
    rm -rf "$SOURCE.part"
    mkdir -p "$SOURCE.part"
    tar -xf "$archive" -C "$SOURCE.part" --strip-components=1
    mv "$SOURCE.part" "$SOURCE"
}

# components.txt as configure's switches.
component_flags() {
    local kind name rest
    while read -r kind name rest; do
        case "$kind" in '' | '#'*) continue ;; esac
        [ -n "$name" ] && [ -z "$rest" ] || die "components.txt: cannot read '$kind $name $rest'"
        printf -- '--enable-%s=%s\n' "$kind" "$name"
    done < "$HERE/components.txt"
}

ndk_toolchain() {
    local ndk="${ANDROID_NDK_HOME:-}" host
    if [ -z "$ndk" ] && [ -n "${ANDROID_HOME:-}" ]; then
        ndk="$(find "$ANDROID_HOME/ndk" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | tail -1)"
    fi
    [ -n "$ndk" ] || die "an Android target needs ANDROID_NDK_HOME, or ANDROID_HOME with an installed NDK"
    host="$(find "$ndk/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -1)"
    [ -x "$host/bin/llvm-ar" ] || die "no LLVM toolchain under $ndk"
    echo "$host"
}

# What differs between targets, as configure's switches.
target_flags() {
    local target="$1" arch tools
    case "$target" in
        *-linux-android)
            arch="${target%%-*}"
            tools="$(ndk_toolchain)/bin"
            printf '%s\n' --enable-cross-compile --target-os=android "--arch=$arch" \
                "--cc=$tools/$arch-linux-android$ANDROID_API-clang" \
                "--ar=$tools/llvm-ar" "--nm=$tools/llvm-nm" "--ranlib=$tools/llvm-ranlib" "--strip=$tools/llvm-strip"
            # The x86 build is for the emulator alone, where its speed does not matter.
            [ "$arch" = x86_64 ] && echo --disable-x86asm
            ;;
        *)
            [ "$target" = "$(host_triple)" ] || die "no recipe for $target"
            case "$target" in
                x86_64-*) command -v nasm >/dev/null || { log "nasm is not installed: building without x86 assembly (slower decoding)" >&2; echo --disable-x86asm; } ;;
            esac
            ;;
    esac
    return 0
}

# FFmpeg decides its own license from its switches; what it says is checked, not assumed.
verify_license() {
    local config="$1/config.h" flag
    for flag in CONFIG_GPL CONFIG_GPLV3 CONFIG_LGPLV3 CONFIG_VERSION3 CONFIG_NONFREE; do
        ! grep -qx "#define $flag 1" "$config" || die "FFmpeg was configured with $flag on"
    done
    grep -qxF '#define FFMPEG_LICENSE "LGPL version 2.1 or later"' "$config" ||
        die "FFmpeg does not report LGPL 2.1 or later"
}

# Everything that decides what a build contains, so that a change to any of it builds again.
recipe_of() {
    { cat "$HERE/build.sh" "$HERE/components.txt" "$HERE/source.properties"; target_flags "$1" 2>/dev/null; } | sha256_of
}

build() {
    local target="$1" prefix="$WORK/ffmpeg/$1" build="$WORK/ffmpeg/build/$1" recipe
    local -a flags=()
    recipe="$(recipe_of "$target")"
    if [ "$(cat "$prefix/.recipe" 2>/dev/null)" = "$recipe" ]; then
        log "$target is up to date"
        return
    fi
    fetch_source
    while IFS= read -r flag; do flags+=("$flag"); done < <(target_flags "$target")
    while IFS= read -r flag; do flags+=("$flag"); done < <(component_flags)

    log "building FFmpeg $VERSION for $target"
    rm -rf "$build" "$prefix"
    mkdir -p "$build"
    (
        cd "$build"
        # --disable-autodetect keeps whatever this machine happens to have installed out of the libraries.
        "$SOURCE/configure" --prefix="$prefix" --build-suffix="$SUFFIX" \
            --enable-shared --disable-static --enable-pic \
            --disable-everything --disable-autodetect --disable-network \
            --disable-programs --disable-doc --disable-debug \
            --disable-avdevice --disable-avfilter --disable-swscale \
            "${flags[@]}" > configure.log 2>&1 || { tail -n 20 configure.log >&2; die "configure failed: $build/configure.log"; }
        verify_license .
        make -j"$(jobs_count)" > make.log 2>&1 || { tail -n 20 make.log >&2; die "make failed: $build/make.log"; }
        make install > install.log 2>&1 || die "install failed: $build/install.log"
    )
    {
        echo "FFmpeg $VERSION for $target"
        echo "source: $URL"
        echo "sha256: $SHA256"
        echo "license: LGPL version 2.1 or later"
        echo "configuration: $(sed -n 's/^#define FFMPEG_CONFIGURATION "\(.*\)"$/\1/p' "$build/config.h")"
    } > "$prefix/build-info.txt"
    cp "$SOURCE/COPYING.LGPLv2.1" "$prefix/"
    echo "$recipe" > "$prefix/.recipe"
    log "installed $prefix"
}

[ $# -gt 0 ] || set -- "$(host_triple)"
for target in "$@"; do build "$target"; done

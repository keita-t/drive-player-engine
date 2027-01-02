#!/usr/bin/env bash
# Writes src/bindings.rs from the headers of the FFmpeg that third-party/ffmpeg/build.sh installed for this machine.
#
#   crates/ffmpeg-sys/generate.sh
#
# The result is checked in, so that building the engine needs neither bindgen nor libclang. Run this after moving to
# another FFmpeg release, or when something more of its interface is needed. It needs bindgen (cargo install bindgen-cli)
# and clang with its library; without an installed one, the Android NDK's will do:
#
#   LLVM=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64
#   LIBCLANG_PATH=$LLVM/lib CLANG_PATH=$LLVM/bin/clang crates/ffmpeg-sys/generate.sh
#
# The structures are those of 64-bit targets. The assertions in the generated file keep any other from compiling.
set -euo pipefail

readonly HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly ROOT="$(cd "$HERE/../.." && pwd)"
readonly PREFIX="${FFMPEG_PREFIX:-${DPE_BUILD_DIR:-$ROOT/.local_build}/ffmpeg/$(rustc -vV | sed -n 's/^host: //p')}"
[ -d "$PREFIX/include/libavformat" ] || { echo "no FFmpeg headers under $PREFIX: run third-party/ffmpeg/build.sh" >&2; exit 1; }

functions=(
    # libavformat
    avformat_version avformat_alloc_context avformat_open_input avformat_close_input avformat_free_context
    avformat_find_stream_info av_find_best_stream av_read_frame avformat_seek_file
    avformat_index_get_entries_count avformat_index_get_entry avformat_index_get_entry_from_timestamp av_add_index_entry
    avio_alloc_context avio_context_free avio_read avio_seek av_demuxer_iterate
    # libavcodec
    avcodec_version avcodec_license avcodec_configuration avcodec_get_name
    avcodec_find_decoder avcodec_alloc_context3 avcodec_free_context avcodec_parameters_to_context avcodec_open2
    avcodec_send_packet avcodec_receive_frame avcodec_flush_buffers
    av_packet_alloc av_packet_free av_packet_unref av_codec_iterate av_codec_is_decoder
    # libavutil
    avutil_version av_frame_alloc av_frame_free av_frame_unref av_malloc av_free av_strerror
    av_rescale_q av_channel_layout_channel_from_index av_channel_layout_default av_log_set_level
    av_opt_set av_dict_get
)
# Enumerations of hundreds of values that the engine only passes along.
passed_along=(AVCodecID AVPixelFormat)

# Structures that are only pointed to, as far as the engine is concerned.
readonly POINTED_TO='AV(Class|BufferRef|Program|Chapter|StreamGroup|Profile|Dictionary)'

arguments=(--allowlist-type "$POINTED_TO" --opaque-type "$POINTED_TO")
arguments+=(--allowlist-var AV_INPUT_BUFFER_PADDING_SIZE)
for function in "${functions[@]}"; do arguments+=(--allowlist-function "$function"); done
for name in "${passed_along[@]}"; do arguments+=(--blocklist-type "$name" --raw-line "pub type $name = ::std::os::raw::c_int;"); done

bindgen "$HERE/wrapper.h" "${arguments[@]}" \
    --default-enum-style consts --no-prepend-enum-name --with-derive-default --no-doc-comments --use-core --merge-extern-blocks \
    --rust-target 1.85 --rust-edition 2024 --formatter rustfmt \
    -- -I"$PREFIX/include" > "$HERE/src/bindings.rs.part"
{
    echo "// Written by generate.sh from the headers of FFmpeg $(sed -n 's/^version=//p' "$ROOT/third-party/ffmpeg/source.properties"). Do not edit."
    cat "$HERE/src/bindings.rs.part"
} > "$HERE/src/bindings.rs"
rm "$HERE/src/bindings.rs.part"

#!/bin/bash
# RUSTC_WRAPPER of scripts/macos-app.sh: panic messages carry the paths of the
# source files, so replace the folders of this computer in them. A wrapper adds
# to the flags of RUSTFLAGS and .cargo/config.toml, whichever are in use.
rustc="$1"
shift
root="$(cd "$(dirname "$0")/.." && pwd -P)"
# A later prefix wins over an earlier one. BOXFISH_TARGET_DIR may go through a
# symlink, so it is replaced in both spellings.
remap=(
    "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
    "--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup"
    "--remap-path-prefix=$root=/boxfish"
    "--remap-path-prefix=$BOXFISH_TARGET_DIR=/target"
    "--remap-path-prefix=$(cd "$BOXFISH_TARGET_DIR" && pwd -P)=/target"
)
# macOS drops DYLD_* when it starts /bin/bash, and without it the strip step of
# rustc does not find libLLVM and leaves the symbols in.
export DYLD_FALLBACK_LIBRARY_PATH="$("$rustc" --print sysroot)/lib:/usr/local/lib:/usr/lib"
# The wrapper that was in RUSTC_WRAPPER before, such as sccache.
exec ${BOXFISH_INNER_WRAPPER:+"$BOXFISH_INNER_WRAPPER"} "$rustc" "$@" "${remap[@]}"

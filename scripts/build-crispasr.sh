#!/bin/bash
# Builds CrispASR's library with Vulkan, for Cohere Transcribe 2 (see
# engine/src/cohere.rs), and copies it with its ggml into the folder given:
#
#     scripts/build-crispasr.sh ~/.local/lib/minutes/crispasr
#
# The sources are kept in ~/.cache/minutes, so a second install only builds
# what changed. Needs cmake, a C++ compiler, glslc and the Vulkan headers,
# as whisper's Vulkan build does; SPIRV-Headers are fetched when missing.
set -euo pipefail

dest=${1:?usage: $0 <folder for libcrispasr.so>}
# Words to favour for Cohere (CrispStrobe/CrispASR#642), on top of upstream
# main: fixed, so what is built is what was measured. The fork's tag
# minutes-pin-1 keeps this commit should the branch be rewritten.
repo=https://github.com/Gheop/CrispASR.git
commit=f07cdbd67bd5bc8c4ba4491e301a3a47ab0a5e3f
spirv_repo=https://github.com/KhronosGroup/SPIRV-Headers.git
spirv_tag=vulkan-sdk-1.4.363.0

cache=${XDG_CACHE_HOME:-$HOME/.cache}/minutes
src=$cache/crispasr
mkdir -p "$cache"

fetch() { # repo commit dir
    [ -d "$3/.git" ] || git init -q "$3"
    if [ "$(git -C "$3" rev-parse -q --verify HEAD 2>/dev/null)" != "$2" ]; then
        git -C "$3" fetch -q --depth 1 "$1" "$2"
        git -C "$3" checkout -q --force FETCH_HEAD
    fi
}
fetch "$repo" "$commit" "$src"
git -C "$src" submodule --quiet update --init --depth 1 ggml third_party/c2pa-audio

prefix=()
if ! echo '#include <spirv/unified1/spirv.hpp>' | ${CXX:-c++} -x c++ -fsyntax-only - 2>/dev/null; then
    if [ ! -f "$cache/spirv/include/spirv/unified1/spirv.hpp" ]; then
        rm -rf "$cache/spirv-src"
        git clone -q --depth 1 --branch "$spirv_tag" "$spirv_repo" "$cache/spirv-src"
        cmake -S "$cache/spirv-src" -B "$cache/spirv-src/build" -DCMAKE_INSTALL_PREFIX="$cache/spirv" >/dev/null
        cmake --install "$cache/spirv-src/build" >/dev/null
    fi
    prefix=(-DCMAKE_PREFIX_PATH="$cache/spirv")
fi

# $ORIGIN: libcrispasr finds its ggml next to it, wherever it is copied.
cmake -S "$src" -B "$src/build" -DCMAKE_BUILD_TYPE=Release -DGGML_VULKAN=ON \
    -DCRISPASR_BUILD_TESTS=OFF -DCRISPASR_BUILD_EXAMPLES=OFF -DCRISPASR_BUILD_SERVER=OFF \
    -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON -DCMAKE_INSTALL_RPATH='$ORIGIN' "${prefix[@]}" >/dev/null
cmake --build "$src/build" -j"$(nproc)" --target crispasr-lib

mkdir -p "$dest"
find "$src/build" \( -name 'libcrispasr.so*' -o -name 'libggml*.so*' \) \( -type f -o -type l \) \
    -exec cp -P {} "$dest/" \;

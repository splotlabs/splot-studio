#!/usr/bin/env bash
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
#
# Builds the static libvmaf archive and collects the pinned JSON models and
# licence notices that Splot Studio uses, from the archive pinned in versions.env.
#
#   native/vmaf/build.sh linux-x86_64|windows-x86_64|macos-arm64
#   native/vmaf/build.sh --fetch-sources DESTINATION
#
# Runs natively on the target OS (Windows: Bash launched from a Visual Studio
# x64 Native Tools environment with meson, ninja and nasm). Writes out/<target>/:
# lib/, include/, models/, MANIFEST.json and licenses/.
#
# Written for bash 3.2 as well (macOS /bin/bash): no mapfile, no associative
# arrays, no empty-array expansion under `set -u`.
set -euo pipefail

usage() {
    echo "usage: $0 linux-x86_64|windows-x86_64|macos-arm64" >&2
    echo "       $0 --fetch-sources DESTINATION" >&2
    exit 2
}

die() {
    echo "build.sh: $*" >&2
    exit 1
}

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=versions.env disable=SC1091
source "$here/versions.env"

downloads=$here/work/downloads
target=${1:-}
case $target in
--fetch-sources)
    [[ $# -eq 2 && -n $2 ]] || usage
    ;;
linux-x86_64)
    [[ $# -eq 1 ]] || usage
    [[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] ||
        die "$target is built on Linux x86_64"
    ;;
windows-x86_64)
    [[ $# -eq 1 ]] || usage
    case $(uname -s) in
    MINGW* | MSYS* | CYGWIN*) ;;
    *) die "$target is built in Bash from a Visual Studio x64 Native Tools environment" ;;
    esac
    # Exercise a drive letter and a space on each native build.
    downloads=$(cygpath -m "$here/work/source archives")
    # Git Bash and MSYS2 can put GNU link before the tools from vcvars64.bat.
    [[ -n ${VCToolsInstallDir:-} ]] || die "Start Bash from the Visual Studio x64 Native Tools prompt."
    msvc=$(cygpath -u "$VCToolsInstallDir")/bin/Hostx64/x64
    export PATH="$msvc:$PATH"
    for tool in cl.exe link.exe; do
        resolved=$(command -v "$tool") || die "Cannot find $tool in $msvc."
        echo "MSVC $tool = $(cygpath -w "$resolved")"
        [[ $resolved -ef $msvc/$tool ]] || die "Expected $msvc/$tool. Found $resolved."
    done
    if [[ -n ${NASM_DIR:-} ]]; then
        nasm=$(command -v nasm.exe) || die "Cannot find nasm.exe in $NASM_DIR."
        [[ $nasm -ef $(cygpath -u "$NASM_DIR")/nasm.exe ]] || die "Expected NASM in $NASM_DIR. Found $nasm."
        echo "NASM $(cygpath -w "$nasm")"
        "$nasm" -v
    fi
    ;;
macos-arm64)
    [[ $# -eq 1 ]] || usage
    [[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] ||
        die "$target is built on macOS arm64"
    # Exported so both meson setup and meson compile target macOS 15.0.
    export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-15.0}
    ;;
*)
    usage
    ;;
esac

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

fetch() {
    local url=$1 want=$2 file part
    file=$downloads/vmaf-${VMAF_VERSION}.tar.gz
    if [[ -f $file && $(sha256 "$file") == "$want" ]]; then
        return
    fi
    part=$downloads/vmaf-${VMAF_VERSION}.tar.gz.part.$$
    rm -f "$part"
    curl --fail --location --proto '=https' --tlsv1.2 --retry 3 \
        --connect-timeout 10 --max-time 120 \
        --silent --show-error --output "$part" "$url"
    local got
    got=$(sha256 "$part")
    if [[ $got != "$want" ]]; then
        rm -f "$part"
        die "SHA-256 of $url is $got, versions.env pins $want"
    fi
    mv -f "$part" "$file"
}

first_line() {
    local text
    text=$("$@" 2>&1) || true
    text=${text%%$'\n'*}
    printf '%s' "${text//$'\r'/}"
}

json_str() {
    local s=$1
    s=${s//\\/\\\\}
    s=${s//\"/\\\"}
    s=${s//$'\t'/\\t}
    s=${s//$'\r'/}
    s=${s//$'\n'/\\n}
    printf '"%s"' "$s"
}

json_array() {
    local first=1 item
    printf '['
    for item in "$@"; do
        [[ $first == 1 ]] || printf ', '
        first=0
        json_str "$item"
    done
    printf ']'
}

mkdir -p "$downloads"
fetch "$VMAF_URL" "$VMAF_SHA256"

if [[ $target == --fetch-sources ]]; then
    destination=$2
    mkdir -p "$destination"
    cp "$downloads/vmaf-${VMAF_VERSION}.tar.gz" "$destination/"
    exit 0
fi

work=$here/work/$target-$$
stage=$here/out/.stage-$target-$$
out=$here/out/$target

cleanup() {
    rm -rf "$work" "$stage"
}
trap cleanup EXIT

mkdir -p "$work/src" "$here/out" "$stage/lib" "$stage/include" "$stage/models" "$stage/licenses/vmaf"
echo "Extracting $downloads/vmaf-${VMAF_VERSION}.tar.gz"
# GNU tar treats the colon in a Windows drive path as a remote host separator.
tar -xzf - -C "$work/src" < "$downloads/vmaf-${VMAF_VERSION}.tar.gz"
vmaf_src=$work/src/vmaf-$VMAF_VERSION
[[ -f $vmaf_src/libvmaf/meson.build ]] ||
    die "the archive did not unpack to vmaf-$VMAF_VERSION"

common_meson=(
    --buildtype=release
    --default-library=static
    -Dbuilt_in_models=false
    -Denable_float=false
    -Denable_cuda=false
    -Denable_tests=false
    -Denable_docs=false
    -Denable_tools=false
    -Denable_asm=true
)

build_variant() {
    local name=$1
    shift
    local build_dir=$work/build-$name
    local prefix=$work/prefix-$name
    meson setup "$build_dir" "$vmaf_src/libvmaf" \
        --prefix="$prefix" \
        --libdir=lib \
        "${common_meson[@]}" \
        "$@"
    meson compile -C "$build_dir"
    meson install -C "$build_dir"
}

case $target in
linux-x86_64)
    export CC=${CC:-gcc}
    export CXX=${CXX:-g++}
    variant_args=(-Dc_args=-fPIC -Dcpp_args=-fPIC)
    build_variant static "${variant_args[@]}"
    cp "$work/prefix-static/lib/libvmaf.a" "$stage/lib/libvmaf.a"
    cp -R "$work/prefix-static/include/libvmaf" "$stage/include/"
    lib_entries=$(printf '    "libvmaf.a": {"sha256": %s, "bytes": %s, "meson": %s}' \
        "$(json_str "$(sha256 "$stage/lib/libvmaf.a")")" \
        "$(wc -c <"$stage/lib/libvmaf.a" | tr -d ' ')" \
        "$(json_array "${common_meson[@]}" "${variant_args[@]}")")
    ;;
macos-arm64)
    export CC=${CC:-clang}
    export CXX=${CXX:-clang++}
    build_variant static
    cp "$work/prefix-static/lib/libvmaf.a" "$stage/lib/libvmaf.a"
    cp -R "$work/prefix-static/include/libvmaf" "$stage/include/"
    lib_entries=$(printf '    "libvmaf.a": {"sha256": %s, "bytes": %s, "meson": %s}' \
        "$(json_str "$(sha256 "$stage/lib/libvmaf.a")")" \
        "$(wc -c <"$stage/lib/libvmaf.a" | tr -d ' ')" \
        "$(json_array "${common_meson[@]}")")
    ;;
windows-x86_64)
    # Build both /MT (for packaged +crt-static builds) and /MD (for dev cargo test).
    python "$here/msvc/prepare.py" "$vmaf_src/libvmaf"
    common_meson+=('-Dc_args=-experimental:c11atomics -D_USE_MATH_DEFINES -FIintrin.h')
    export CC=cl
    export CXX=cl
    mt_args=(-Db_vscrt=mt)
    md_args=(-Db_vscrt=md)
    build_variant mt "${mt_args[@]}"
    build_variant md "${md_args[@]}"
    mt_lib=$work/prefix-mt/lib/libvmaf.a
    [[ -f $mt_lib ]] || mt_lib=$work/prefix-mt/lib/vmaf.lib
    md_lib=$work/prefix-md/lib/libvmaf.a
    [[ -f $md_lib ]] || md_lib=$work/prefix-md/lib/vmaf.lib
    [[ -f $mt_lib && -f $md_lib ]] || die "cannot locate built MSVC static libvmaf archives"
    cp "$mt_lib" "$stage/lib/vmaf-mt.lib"
    cp "$md_lib" "$stage/lib/vmaf-md.lib"
    cp -R "$work/prefix-mt/include/libvmaf" "$stage/include/"
    lib_entries=$(printf '    "vmaf-mt.lib": {"sha256": %s, "bytes": %s, "meson": %s},\n    "vmaf-md.lib": {"sha256": %s, "bytes": %s, "meson": %s}' \
        "$(json_str "$(sha256 "$stage/lib/vmaf-mt.lib")")" \
        "$(wc -c <"$stage/lib/vmaf-mt.lib" | tr -d ' ')" \
        "$(json_array "${common_meson[@]}" "${mt_args[@]}")" \
        "$(json_str "$(sha256 "$stage/lib/vmaf-md.lib")")" \
        "$(wc -c <"$stage/lib/vmaf-md.lib" | tr -d ' ')" \
        "$(json_array "${common_meson[@]}" "${md_args[@]}")")
    ;;
esac

# Verify and copy each pinned model JSON.
verify_model() {
    local file=$1 want=$2 src got
    src=$vmaf_src/model/$file
    [[ -f $src ]] || die "missing pinned model in source archive: $file"
    got=$(sha256 "$src")
    [[ $got == "$want" ]] || die "model $file SHA-256 is $got, versions.env pins $want"
    cp "$src" "$stage/models/$file"
}

verify_model "$MODEL_VMAF_V061_FILE" "$MODEL_VMAF_V061_SHA256"
verify_model "$MODEL_VMAF_V061NEG_FILE" "$MODEL_VMAF_V061NEG_SHA256"
verify_model "$MODEL_VMAF_4K_V061_FILE" "$MODEL_VMAF_4K_V061_SHA256"
verify_model "$MODEL_VMAF_4K_V061NEG_FILE" "$MODEL_VMAF_4K_V061NEG_SHA256"

# Collect upstream licence and full embedded third-party licence texts.
cp "$vmaf_src/LICENSE" "$stage/licenses/vmaf/LICENSE"
studio_commit=$(git -C "$here" rev-parse HEAD 2>/dev/null || echo unknown)
{
    cat <<'EOF'
Embedded third-party components in libvmaf
==========================================

1. libsvm (libvmaf/src/svm.cpp, libvmaf/src/svm.h)
Copyright (c) 2000-2023 Chih-Chung Chang and Chih-Jen Lin
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

3. Neither name of copyright holders nor the names of its contributors
may be used to endorse or promote products derived from this software
without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE REGENTS OR
CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

2. Image Quality Assessment (libvmaf/src/feature/iqa/)
EOF
    sed -n '1,32p' "$vmaf_src/libvmaf/src/feature/iqa/ssim_tools.c"
    printf '\n3. Xiph.Org PSNR-HVS (libvmaf/src/feature/third_party/xiph/psnr_hvs.c)\n'
    sed -n '1,27p' "$vmaf_src/libvmaf/src/feature/third_party/xiph/psnr_hvs.c"
    cat <<'EOF'

4. pdjson (libvmaf/src/pdjson.c, libvmaf/src/pdjson.h)
This is free and unencumbered software released into the public domain (Unlicense).
Anyone is free to copy, modify, publish, use, compile, sell, or distribute this
software, either in source code form or as a compiled binary, for any purpose,
commercial or non-commercial, and by any means.
THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
EOF
} >"$stage/licenses/vmaf/THIRD-PARTY.txt"

cat >"$stage/licenses/SOURCE.md" <<EOF
# libvmaf in Splot Studio

Splot Studio links static \`libvmaf\` from Netflix VMAF ${VMAF_TAG}, licensed
under the BSD+Patent licence (\`BSD-2-Clause-Patent\`, \`vmaf/LICENSE\`).
The pinned model JSON files under \`models/\` come from the same release under
the same licence. Full embedded third-party licence texts are in
\`vmaf/THIRD-PARTY.txt\`.

## Source

- Netflix VMAF: ${VMAF_URL}
  SHA-256 ${VMAF_SHA256}
- Build script and configuration: \`native/vmaf/\` in the Splot Studio source,
  commit ${studio_commit}. \`MANIFEST.json\` records the Meson flags, toolchain
  and pinned model hashes.
EOF

{
    printf '{\n'
    printf '  "target": %s,\n' "$(json_str "$target")"
    printf '  "built_utc": %s,\n' "$(json_str "$(date -u +%Y-%m-%dT%H:%M:%SZ)")"
    printf '  "host": %s,\n' "$(json_str "$(uname -srm)")"
    printf '  "studio_commit": %s,\n' "$(json_str "$studio_commit")"
    printf '  "vmaf": {\n'
    printf '    "tag": %s,\n' "$(json_str "$VMAF_TAG")"
    printf '    "version": %s,\n' "$(json_str "$VMAF_VERSION")"
    printf '    "reported_version": %s,\n' "$(json_str "$VMAF_REPORTED_VERSION")"
    printf '    "url": %s,\n' "$(json_str "$VMAF_URL")"
    printf '    "sha256": %s,\n' "$(json_str "$VMAF_SHA256")"
    printf '    "meson": %s,\n' "$(json_array "${common_meson[@]}")"
    printf '    "licence": "BSD-2-Clause-Patent"\n'
    printf '  },\n'
    printf '  "models": {\n'
    printf '    "vmaf_v0.6.1": {"file": %s, "sha256": %s},\n' \
        "$(json_str "$MODEL_VMAF_V061_FILE")" "$(json_str "$MODEL_VMAF_V061_SHA256")"
    printf '    "vmaf_v0.6.1neg": {"file": %s, "sha256": %s},\n' \
        "$(json_str "$MODEL_VMAF_V061NEG_FILE")" "$(json_str "$MODEL_VMAF_V061NEG_SHA256")"
    printf '    "vmaf_4k_v0.6.1": {"file": %s, "sha256": %s},\n' \
        "$(json_str "$MODEL_VMAF_4K_V061_FILE")" "$(json_str "$MODEL_VMAF_4K_V061_SHA256")"
    printf '    "vmaf_4k_v0.6.1neg": {"file": %s, "sha256": %s}\n' \
        "$(json_str "$MODEL_VMAF_4K_V061NEG_FILE")" "$(json_str "$MODEL_VMAF_4K_V061NEG_SHA256")"
    printf '  },\n'
    printf '  "toolchain": {\n'
    printf '    "meson": %s,\n' "$(json_str "$(first_line meson --version)")"
    printf '    "ninja": %s\n' "$(json_str "$(first_line ninja --version)")"
    printf '  },\n'
    printf '  "libraries": {\n'
    printf '%s\n' "$lib_entries"
    printf '  }\n'
    printf '}\n'
} >"$stage/MANIFEST.json"

# Replace the installed output only after every staged file is complete.
old=$here/out/.old-$target-$$
rm -rf "$old"
if [[ -d $out ]]; then
    mv "$out" "$old"
fi
mv "$stage" "$out"
rm -rf "$old"

echo "built $out (Netflix/vmaf $VMAF_TAG)"

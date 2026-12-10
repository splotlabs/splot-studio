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
# Runs natively on the target OS (Windows: a Visual Studio x64 Native Tools
# environment with bash, meson, ninja and nasm). Writes out/<target>/:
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
    *) die "$target is built on Windows x86_64 with Visual Studio MSVC tools" ;;
    esac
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
    local url=$1 want=$2 file
    file=$downloads/vmaf-${VMAF_VERSION}.tar.gz
    if [[ -f $file && $(sha256 "$file") == "$want" ]]; then
        return
    fi
    rm -f "$file" "$file.part"
    curl --fail --location --proto '=https' --tlsv1.2 --retry 3 \
        --connect-timeout 10 --max-time 120 \
        --silent --show-error --output "$file.part" "$url"
    local got
    got=$(sha256 "$file.part")
    if [[ $got != "$want" ]]; then
        rm -f "$file.part"
        die "SHA-256 of $url is $got, versions.env pins $want"
    fi
    mv "$file.part" "$file"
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

work=$here/work/$target
out=$here/out/$target

rm -rf "$work" "$out"
mkdir -p "$work/src" "$out/lib" "$out/include" "$out/models" "$out/licenses/vmaf"
tar -xzf "$downloads/vmaf-${VMAF_VERSION}.tar.gz" -C "$work/src"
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
    build_variant static -Dc_args=-fPIC -Dcpp_args=-fPIC
    cp "$work/prefix-static/lib/libvmaf.a" "$out/lib/libvmaf.a"
    cp -R "$work/prefix-static/include/libvmaf" "$out/include/"
    lib_entries="    \"libvmaf.a\": {\"sha256\": $(json_str "$(sha256 "$out/lib/libvmaf.a")"), \"bytes\": $(wc -c <"$out/lib/libvmaf.a" | tr -d ' ')}"
    ;;
macos-arm64)
    export CC=${CC:-clang}
    export CXX=${CXX:-clang++}
    build_variant static
    cp "$work/prefix-static/lib/libvmaf.a" "$out/lib/libvmaf.a"
    cp -R "$work/prefix-static/include/libvmaf" "$out/include/"
    lib_entries="    \"libvmaf.a\": {\"sha256\": $(json_str "$(sha256 "$out/lib/libvmaf.a")"), \"bytes\": $(wc -c <"$out/lib/libvmaf.a" | tr -d ' ')}"
    ;;
windows-x86_64)
    # Build both /MT (for packaged +crt-static builds) and /MD (for dev cargo test).
    export CC=cl
    export CXX=cl
    build_variant mt -Db_vscrt=mt
    build_variant md -Db_vscrt=md
    mt_lib=$work/prefix-mt/lib/libvmaf.a
    [[ -f $mt_lib ]] || mt_lib=$work/prefix-mt/lib/vmaf.lib
    md_lib=$work/prefix-md/lib/libvmaf.a
    [[ -f $md_lib ]] || md_lib=$work/prefix-md/lib/vmaf.lib
    [[ -f $mt_lib && -f $md_lib ]] || die "cannot locate built MSVC static libvmaf archives"
    cp "$mt_lib" "$out/lib/vmaf-mt.lib"
    cp "$md_lib" "$out/lib/vmaf-md.lib"
    cp -R "$work/prefix-mt/include/libvmaf" "$out/include/"
    lib_entries=$(printf '    "vmaf-mt.lib": {"sha256": %s, "bytes": %s},\n    "vmaf-md.lib": {"sha256": %s, "bytes": %s}' \
        "$(json_str "$(sha256 "$out/lib/vmaf-mt.lib")")" "$(wc -c <"$out/lib/vmaf-mt.lib" | tr -d ' ')" \
        "$(json_str "$(sha256 "$out/lib/vmaf-md.lib")")" "$(wc -c <"$out/lib/vmaf-md.lib" | tr -d ' ')")
    ;;
esac

# Verify and copy each pinned model JSON.
verify_model() {
    local file=$1 want=$2 src got
    src=$vmaf_src/model/$file
    [[ -f $src ]] || die "missing pinned model in source archive: $file"
    got=$(sha256 "$src")
    [[ $got == "$want" ]] || die "model $file SHA-256 is $got, versions.env pins $want"
    cp "$src" "$out/models/$file"
}

verify_model "$MODEL_VMAF_V061_FILE" "$MODEL_VMAF_V061_SHA256"
verify_model "$MODEL_VMAF_V061NEG_FILE" "$MODEL_VMAF_V061NEG_SHA256"
verify_model "$MODEL_VMAF_4K_V061_FILE" "$MODEL_VMAF_4K_V061_SHA256"
verify_model "$MODEL_VMAF_4K_V061NEG_FILE" "$MODEL_VMAF_4K_V061NEG_SHA256"

# Collect upstream licence and embedded third-party notices.
cp "$vmaf_src/LICENSE" "$out/licenses/vmaf/LICENSE"
studio_commit=$(git -C "$here" rev-parse HEAD 2>/dev/null || echo unknown)
cat >"$out/licenses/vmaf/THIRD-PARTY.txt" <<'EOF'
Embedded third-party components in libvmaf:

1. libsvm (libvmaf/src/svm.cpp, libvmaf/src/svm.h)
   Copyright (c) 2000-2023 Chih-Chung Chang and Chih-Jen Lin
   Licence: BSD-3-Clause

2. Image Quality Assessment (libvmaf/src/feature/iqa/)
   Copyright (c) 2011, Tom Distler (http://tdistler.com)
   Licence: BSD-3-Clause

3. Xiph.Org PSNR-HVS (libvmaf/src/feature/third_party/xiph/psnr_hvs.c)
   Copyright 2001-2012 Xiph.Org and contributors
   Licence: BSD-2-Clause

4. pdjson (libvmaf/src/pdjson.c, libvmaf/src/pdjson.h)
   Licence: Unlicense / Public Domain
EOF

cat >"$out/licenses/SOURCE.md" <<EOF
# libvmaf in Splot Studio

Splot Studio links static \`libvmaf\` from Netflix VMAF ${VMAF_TAG}, licensed
under the BSD+Patent licence (\`BSD-2-Clause-Patent\`, \`vmaf/LICENSE\`).
The pinned model JSON files under \`models/\` come from the same release under
the same licence. Embedded third-party notices are in \`vmaf/THIRD-PARTY.txt\`.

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
} >"$out/MANIFEST.json"

echo "built $out (Netflix/vmaf $VMAF_TAG)"

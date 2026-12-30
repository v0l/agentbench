#!/usr/bin/env bash
# Builds the libraries the window links for video and sound, and prints the environment a cargo
# build with `--features agentbench/static-ffmpeg` needs, one NAME=value per line.
#
#   packaging/media-libs.sh <folder>
#
# FFmpeg is a static LGPL build from a pinned vcpkg. On Linux the PipeWire client library is built
# too when the system one is older than the binding needs.
set -euo pipefail
mkdir -p "${1:?usage: media-libs.sh <folder>}"
OUT=$(cd "$1" && pwd)
VCPKG_REV=9533fbaf585901c1614020b8e7e283b510f6ce3d
PIPEWIRE=1.0.7
PIPEWIRE_SHA=9c45eef65e66224804ae8671849452a7f221e913813072b3aad346f20df666a8
FFMPEG='ffmpeg[core,avcodec,avfilter,avformat,swresample,swscale,dav1d]'

case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) TRIPLET=x64-linux; STOCK=triplets ;;
    Linux-aarch64) TRIPLET=arm64-linux; STOCK=triplets ;;
    Darwin-arm64) TRIPLET=arm64-osx; STOCK=triplets ;;
    MINGW*-x86_64|MSYS*-x86_64) TRIPLET=x64-windows-static-md; STOCK=triplets ;;
    *) echo "no FFmpeg build for $(uname -s) $(uname -m)" >&2; exit 1 ;;
esac

{
    if [ ! -d "$OUT/vcpkg/.git" ]; then
        git init -q "$OUT/vcpkg"
        git -C "$OUT/vcpkg" remote add origin https://github.com/microsoft/vcpkg.git
    fi
    git -C "$OUT/vcpkg" fetch -q --depth 1 origin "$VCPKG_REV"
    git -C "$OUT/vcpkg" checkout -q FETCH_HEAD
    [ -f "$OUT/vcpkg/$STOCK/$TRIPLET.cmake" ] || STOCK=triplets/community
    mkdir -p "$OUT/triplets"
    {
        echo "include(\"\${VCPKG_ROOT_DIR}/$STOCK/$TRIPLET.cmake\")"
        echo 'set(VCPKG_BUILD_TYPE release)'
        if [ "$TRIPLET" = arm64-osx ]; then
            echo "set(VCPKG_OSX_DEPLOYMENT_TARGET ${MACOSX_DEPLOYMENT_TARGET:-11.0})"
        fi
        if [ -n "${VCPKG_MSVC_TOOLSET:-}" ]; then
            echo "set(VCPKG_PLATFORM_TOOLSET_VERSION $VCPKG_MSVC_TOOLSET)"
        fi
    } > "$OUT/triplets/$TRIPLET.cmake"
    case "$TRIPLET" in
        *windows*)
            (cd "$OUT/vcpkg" && cmd.exe //d //c "bootstrap-vcpkg.bat -disableMetrics" < /dev/null)
            overlay=$(cygpath -m "$OUT/triplets") ;;
        *)
            "$OUT/vcpkg/bootstrap-vcpkg.sh" -disableMetrics
            overlay=$OUT/triplets ;;
    esac
    "$OUT/vcpkg/vcpkg" install "$FFMPEG" --triplet "$TRIPLET" --host-triplet "$TRIPLET" \
        --overlay-triplets="$overlay" --clean-after-build
} >&2

PKG=$OUT/vcpkg/installed/$TRIPLET/lib/pkgconfig
for lib in ffmpeg dav1d; do
    printf '%s, linked into the agentbench window\n\n' "$lib"
    cat "$OUT/vcpkg/installed/$TRIPLET/share/$lib/copyright"
done > "$OUT/THIRD_PARTY_LICENSES"
case "$TRIPLET" in
    *windows*)
        echo "VCPKG_ROOT=$(cygpath -w "$OUT/vcpkg")"
        exit 0 ;;
    *linux)
        if ! pkg-config --atleast-version=0.3.65 libpipewire-0.3; then
            {
                curl -fsSL --retry 3 -o "$OUT/pipewire.tar.gz" \
                    "https://gitlab.freedesktop.org/pipewire/pipewire/-/archive/$PIPEWIRE/pipewire-$PIPEWIRE.tar.gz"
                echo "$PIPEWIRE_SHA  $OUT/pipewire.tar.gz" | sha256sum -c -
                rm -rf "$OUT/pipewire-$PIPEWIRE"
                tar xzf "$OUT/pipewire.tar.gz" --no-same-owner -C "$OUT"
                meson setup "$OUT/pipewire-$PIPEWIRE/build" "$OUT/pipewire-$PIPEWIRE" --prefix="$OUT/pipewire" \
                    --libdir=lib -Dauto_features=disabled -Dsession-managers=[] -Dexamples=disabled -Dtests=disabled
                meson install -C "$OUT/pipewire-$PIPEWIRE/build"
            } >&2
            PKG=$OUT/pipewire/lib/pkgconfig:$PKG
        fi ;;
esac
echo "PKG_CONFIG_PATH=$PKG"

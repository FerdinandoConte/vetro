#!/usr/bin/env bash
# Builds Vetro's minimal LGPL FFmpeg for Windows x64 (issue #67, ADR-0020, ARCHITECTURE section 14):
# avutil-60.dll and avcodec-62.dll with only the hardware encoders Vetro opens (QSV, NVENC, AMF,
# Media Foundation for H.264, HEVC and AV1), the D3D11 and QSV hardware contexts, and the
# software HEVC decoder the encoder tests use to check the output. Nothing GPL, nothing nonfree,
# no external library except the hardware SDK headers and the oneVPL dispatcher.
#
# Cross-compiled on Linux x86_64 with the pinned llvm-mingw toolchain. Every input below is pinned
# by version and SHA-256; a mismatch stops the build before anything is compiled. The work folder
# is fixed (it ends up in FFmpeg's configuration string), the DLLs carry no PE timestamp, the zip is
# stored without compression and with fixed times: the same recipe gives the same bytes.
#
# Writes to <out-dir>:
#   vetro-ffmpeg-<version>-<rev>-win64.zip  bin/ (the two DLLs), licenses/<component>.txt,
#                                           BUILDINFO.txt (sources, configure line, imports),
#                                           closure.txt (every object and archive member linked)
#   ffmpeg-<version>.tar.xz, libvpl.tar.gz, nv-codec-headers.tar.gz, amf-headers.tar.gz
#                                           the source archives, exactly as pinned, of FFmpeg, the oneVPL
#                                           dispatcher (patched by one line below) and the two header SDKs
#   SHA256SUMS                              of all of the above (LGPL-2.1 section 4: source next to the binary)
# Needs: bash, curl, make, cmake, pkg-config, python3. Nothing is installed; runs as any user.
# Usage: tools/ffmpeg/build.sh <out-dir>
set -euo pipefail

OUT=$(realpath -m "${1:?usage: tools/ffmpeg/build.sh <out-dir>}")
W=/tmp/vetro-ffmpeg
FFMPEG_VERSION=8.1.4
REV=1 # bump when the recipe changes but the FFmpeg version does not
NAME=vetro-ffmpeg-$FFMPEG_VERSION-$REV-win64
LLVM_MINGW=llvm-mingw-20261202-ucrt-ubuntu-22.04-x86_64

# file|url|sha256. llvm-mingw 20261202 is LLVM llvmorg-23.1.7 with mingw-w64 44440eaf (its build
# scripts at that tag): the two licence files come from exactly those sources.
PINS="
llvm-mingw.tar.xz|https://github.com/mstorsjo/llvm-mingw/releases/download/20261202/$LLVM_MINGW.tar.xz|a6e2251b0e80035795726afe6b8f5be7c095826ff28434188ce18c4b82f0802b
ffmpeg-$FFMPEG_VERSION.tar.xz|https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz|8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
nv-codec-headers.tar.gz|https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/n12.1.14.0.tar.gz|2fefaa227d2a3b4170797796425a59d1dd2ed5fd231db9b4244468ba327acd0b
libvpl.tar.gz|https://github.com/intel/libvpl/archive/refs/tags/v2.17.0.tar.gz|4de3e2faf1e8307fb282e4a43f443191810f6a6b0a484fffa7995ba1c814c6ec
amf-headers.tar.gz|https://github.com/GPUOpen-LibrariesAndSDKs/AMF/releases/download/v1.4.36/AMF-headers-v1.4.36.tar.gz|ec07ee21b820a73f5bae224e92fd3c492f52732d4885f0637f48189afdd87564
llvm-LICENSE.TXT|https://raw.githubusercontent.com/llvm/llvm-project/llvmorg-23.1.7/libcxx/LICENSE.TXT|539dd7aed86e8a4f12cbdd0e6c50c189c7d74847e4fecc64ce2c6ee3a01da38b
mingw-w64-COPYING.txt|https://raw.githubusercontent.com/mingw-w64/mingw-w64/44440eafbd82db5accf0d0adb7ae07caf405a816/COPYING.MinGW-w64-runtime/COPYING.MinGW-w64-runtime.txt|1db8da07b436c68833c0673ffee3d9fcb2526047f3820b81661865dfedc79a1f
"

ENCODERS=h264_qsv,hevc_qsv,av1_qsv,h264_nvenc,hevc_nvenc,av1_nvenc,h264_amf,hevc_amf,av1_amf,h264_mf,hevc_mf,av1_mf
JOBS=${JOBS:-$(nproc)}
MAP="-ffile-prefix-map=$W/="

rm -rf "$W"
mkdir -p "$W/dl" "$W/src" "$W/prefix" "$W/stage/bin" "$W/stage/licenses" "$OUT"

bad=0
while IFS='|' read -r f url sha; do
	[ -n "$f" ] || continue
	curl -fsSL --retry 3 -o "$W/dl/$f" "$url"
	got=$(sha256sum "$W/dl/$f" | cut -d' ' -f1)
	echo "$got  $f"
	if [ "$got" != "$sha" ]; then
		echo "::error::SHA-256 mismatch for $f ($url): pinned $sha, got $got"
		bad=1
	fi
done <<<"$PINS"
[ "$bad" = 0 ] || exit 1

tar -xJf "$W/dl/llvm-mingw.tar.xz" -C "$W"
mv "$W/$LLVM_MINGW" "$W/llvm-mingw"
export PATH="$W/llvm-mingw/bin:$PATH"
for s in ffmpeg:ffmpeg-$FFMPEG_VERSION.tar.xz nv-codec-headers:nv-codec-headers.tar.gz libvpl:libvpl.tar.gz; do
	mkdir -p "$W/src/${s%%:*}"
	tar -xf "$W/dl/${s#*:}" -C "$W/src/${s%%:*}" --strip-components=1
done
mkdir -p "$W/src/amf"
tar -xzf "$W/dl/amf-headers.tar.gz" -C "$W/src/amf"

# Hardware SDK headers: nv-codec-headers (NVENC, loads nvEncodeAPI64.dll at run time) and AMF
# (loads amfrt64.dll at run time). Header-only: their inline code is compiled into FFmpeg's objects.
make -C "$W/src/nv-codec-headers" PREFIX="$W/prefix" install >/dev/null
amf_inc=$(dirname "$(dirname "$(find "$W/src/amf" -path '*/core/Factory.h' | head -n1)")")
mkdir -p "$W/prefix/include"
cp -r "$amf_inc" "$W/prefix/include/AMF"

# oneVPL dispatcher (MIT), static: finds the Intel runtime at run time. It is C++, so libc++ and
# libunwind (LLVM, static) come with it; the closure check below lists them.
# The only source change: its pre-2005 MSVC shim (`_MSC_VER < 1400`) is also true on MinGW, where _MSC_VER is undefined, and
# breaks <windows.h>.
sed -i 's/^#if _MSC_VER < 1400$/#if defined(_MSC_VER) \&\& _MSC_VER < 1400/' "$W/src/libvpl/libvpl/src/windows/mfx_dispatcher_defs.h"
cmake -S "$W/src/libvpl" -B "$W/build-vpl" -G "Unix Makefiles" \
	-DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=x86_64 \
	-DCMAKE_C_COMPILER=x86_64-w64-mingw32-clang -DCMAKE_CXX_COMPILER=x86_64-w64-mingw32-clang++ \
	-DCMAKE_RC_COMPILER=x86_64-w64-mingw32-windres \
	-DCMAKE_C_FLAGS="$MAP" -DCMAKE_CXX_FLAGS="$MAP" \
	-DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$W/prefix" -DCMAKE_INSTALL_LIBDIR=lib \
	-DBUILD_SHARED_LIBS=OFF -DBUILD_TESTS=OFF -DBUILD_EXAMPLES=OFF -DINSTALL_EXAMPLES=OFF >/dev/null
cmake --build "$W/build-vpl" -j "$JOBS" >/dev/null
cmake --install "$W/build-vpl" >/dev/null
# The static dispatcher needs the C++ runtime; link LLVM's static one, never a DLL.
sed -i -E '/^Libs:/ { s/ -l(stdc\+\+|c\+\+)\b//g; s/$/ -l:libc++.a -l:libunwind.a/ }' "$W/prefix/lib/pkgconfig/vpl.pc"
grep '^Libs' "$W/prefix/lib/pkgconfig/vpl.pc"

cd "$W/src/ffmpeg"
PKG_CONFIG_LIBDIR="$W/prefix/lib/pkgconfig:$W/prefix/share/pkgconfig" ./configure \
	--target-os=mingw32 --arch=x86_64 --enable-cross-compile --cross-prefix=x86_64-w64-mingw32- \
	--cc=x86_64-w64-mingw32-clang --cxx=x86_64-w64-mingw32-clang++ \
	--pkg-config=pkg-config --pkg-config-flags=--static \
	--extra-cflags="-I$W/prefix/include $MAP" --extra-ldflags=-Wl,--no-insert-timestamp \
	--disable-gpl --disable-nonfree --enable-shared --disable-static \
	--disable-everything --disable-autodetect --disable-programs --disable-doc --disable-debug \
	--disable-avformat --disable-avfilter --disable-avdevice --disable-swscale --disable-swresample \
	--disable-network --disable-x86asm --enable-w32threads \
	--enable-d3d11va --enable-ffnvcodec --enable-nvenc --enable-amf --enable-libvpl --enable-mediafoundation \
	--enable-encoder=$ENCODERS --enable-decoder=hevc

# Same flags as configure chose, plus a link.exe-style map per DLL (lld-link /map): it names every archive member that went
# into the DLL as "<archive>:<member>", and every object given on the command line by its file name. $$@ survives
# library.mak's $(eval) as $@, the DLL being linked.
ldso=$(sed -n 's/^LDSOFLAGS=//p' ffbuild/config.mak)
make -j "$JOBS" "LDSOFLAGS=$ldso -Wl,-Xlink=-map:\$\$@.map" >/dev/null

for d in libavutil/avutil-60.dll libavcodec/avcodec-62.dll; do
	x86_64-w64-mingw32-strip -s -o "$W/stage/bin/${d#*/}" "$d"
done
# The closure: the last column ("Lib:Object") of the map's symbol lines (third column: the 16-digit address). A bare object name is FFmpeg's own when FFmpeg's
# build tree has an object of that name (then "ffmpeg:<name>"); anything else stays as the map has it. An archive
# member is only linked to resolve a symbol, so it always shows up here. <absolute>,
# <common> and <linker-defined> are symbols the linker makes itself (section bounds, guard tables), not code.
awk 'NF >= 4 && $1 ~ /^[0-9a-f]+:[0-9a-f]+$/ && length($3) == 16 && $3 ~ /^[0-9a-f]+$/ && $NF !~ /^</ { print $NF }' libavutil/avutil-60.dll.map libavcodec/avcodec-62.dll.map |
	LC_ALL=C sort -u | while read -r f; do
		if [[ $f != *:* ]] && [ -n "$(find libavutil libavcodec compat -name "$f" -print -quit)" ]; then echo "ffmpeg:$f"; else echo "$f"; fi
	done | LC_ALL=C sort -u >"$W/stage/closure.txt"
wc -l "$W/stage/closure.txt"

# Licence texts, taken from the pinned sources themselves.
cat COPYING.LGPLv2.1 <(printf '\n\n--- LICENSE.md ---\n\n') LICENSE.md >"$W/stage/licenses/ffmpeg.txt"
cp "$W/src/libvpl/LICENSE" "$W/stage/licenses/libvpl.txt"
cp "$W/dl/llvm-LICENSE.TXT" "$W/stage/licenses/llvm-runtimes.txt"
cp "$W/dl/mingw-w64-COPYING.txt" "$W/stage/licenses/mingw-w64.txt"
# The two header SDKs carry their MIT licence in a comment at the top of each header; nv-codec-headers' is a /* */ block.
for h in "$W/src/nv-codec-headers/include/ffnvcodec/nvEncodeAPI.h" "$W/src/nv-codec-headers/include/ffnvcodec/dynlink_loader.h"; do
	printf -- '--- %s ---\n\n' "${h#"$W/src/"}"
	sed -n '1,/\*\//p' "$h"
	printf '\n'
done >"$W/stage/licenses/ffnvcodec.txt"
# AMF's is the leading // comment block.
awk '!/^\/\//{exit} {print}' "$amf_inc/core/Factory.h" >"$W/stage/licenses/amf.txt"

{
	echo "Vetro FFmpeg build $NAME (tools/ffmpeg/build.sh)"
	echo "version: $(sed -n 's/^#define FFMPEG_VERSION "\(.*\)"$/\1/p' libavutil/ffversion.h)"
	echo "configuration: $(sed -n 's/^#define FFMPEG_CONFIGURATION "\(.*\)"$/\1/p' config.h)"
	echo "compiler: $(x86_64-w64-mingw32-clang --version | head -n1) ($LLVM_MINGW)"
	echo "sources (file, url, sha256):"
	echo "$PINS" | sed '/^$/d; s/^/  /'
	for d in avutil-60.dll avcodec-62.dll; do
		echo "imports of $d: $(llvm-readobj --coff-imports "$W/stage/bin/$d" | sed -n 's/^ *Name: //p' | LC_ALL=C sort -fu | tr '\n' ' ')"
	done
} >"$W/stage/BUILDINFO.txt"
cat "$W/stage/BUILDINFO.txt"

# Stored (no compression: the deflate output depends on the zlib version), sorted, fixed times.
python3 -I - "$W/stage" "$OUT/$NAME.zip" "$NAME" <<'PY'
import os, sys, zipfile
root, out, top = sys.argv[1:4]
files = sorted(os.path.relpath(os.path.join(d, f), root) for d, _, fs in os.walk(root) for f in fs)
with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as z:
    for rel in files:
        info = zipfile.ZipInfo(f"{top}/{rel}", (1980, 1, 1, 0, 0, 0))
        info.create_system = 3
        info.external_attr = 0o644 << 16
        with open(os.path.join(root, rel), "rb") as fh:
            z.writestr(info, fh.read())
PY
# The source of everything compiled into the DLLs that is not the toolchain's, published next to the zip.
SOURCES="ffmpeg-$FFMPEG_VERSION.tar.xz libvpl.tar.gz nv-codec-headers.tar.gz amf-headers.tar.gz"
for f in $SOURCES; do cp "$W/dl/$f" "$OUT/"; done
(cd "$OUT" && sha256sum "$NAME.zip" $SOURCES | tee SHA256SUMS)
ls -l "$W/stage/bin"

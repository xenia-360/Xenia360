#!/usr/bin/env bash
# Cross-build the Windows release of Xenia360 on Linux (x86_64-pc-windows-gnu).
#
# Usage: ./package-windows.sh   → dist/xenia360-<version>-windows-x86_64.zip
#                                 dist/xenia360-<version>-windows-x86_64-portable.zip
#
# Both hold the same program. The portable one adds xenia360-portable.txt,
# which keeps everything in its own folder (src/portable.rs). The updater
# downloads the plain zip for both, so keep both names.
#
# Needs the MinGW cross toolchain in ~/.cache/xenia360-build/mcross (see
# PROGRESS.md "Toolchain bootstrap") and `rustup target add
# x86_64-pc-windows-gnu`. The exe is self-contained: the UI, fonts and images
# are compiled in; settings and the library live in %APPDATA%, or in the
# portable version's own folder.
set -euo pipefail
cd "$(dirname "$0")"
source ./linux-build-env.sh

MCROSS="$XENIA360_BUILD_CACHE/mcross/usr/bin"
if [ ! -x "$MCROSS/x86_64-w64-mingw32-gcc" ]; then
    echo "error: MinGW cross toolchain missing at $MCROSS (see PROGRESS.md)" >&2
    exit 1
fi
export PATH="$MCROSS:$PATH"
export CC_x86_64_pc_windows_gnu="$MCROSS/x86_64-w64-mingw32-gcc"
export AR_x86_64_pc_windows_gnu="$MCROSS/x86_64-w64-mingw32-ar"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$MCROSS/x86_64-w64-mingw32-gcc"
export WINDRES="$MCROSS/x86_64-w64-mingw32-windres"

TARGET=x86_64-pc-windows-gnu
cargo build --locked --release --target "$TARGET"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="xenia360-${VERSION}-windows-x86_64"
STAGE="dist/$NAME"
mkdir -p "$STAGE"
install -m 755 "${CARGO_TARGET_DIR:-target}/$TARGET/release/xenia360.exe" "$STAGE/xenia360.exe"
install -m 644 LICENSE "$STAGE/LICENSE.txt"
(cd dist && python3 -c "import shutil,sys; shutil.make_archive(sys.argv[1], 'zip', '.', sys.argv[1])" "$NAME")
echo "==> Bundle: dist/$NAME.zip"

PORTABLE="$NAME-portable"
rm -rf "dist/$PORTABLE" "dist/$PORTABLE.zip"
mkdir -p "dist/$PORTABLE"
cp "$STAGE/xenia360.exe" "$STAGE/LICENSE.txt" "dist/$PORTABLE/"
# Windows line endings, for Notepad.
sed 's/$/\r/' packaging/windows/xenia360-portable.txt > "dist/$PORTABLE/xenia360-portable.txt"
(cd dist && python3 -c "import shutil,sys; shutil.make_archive(sys.argv[1], 'zip', '.', sys.argv[1])" "$PORTABLE")
echo "==> Bundle: dist/$PORTABLE.zip"

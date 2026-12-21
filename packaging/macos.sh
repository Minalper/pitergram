#!/bin/bash
set -euo pipefail
trap 'echo "::error file=packaging/macos.sh,line=$LINENO::macOS packaging failed with status $?" >&2' ERR
version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' packaging/Info.plist)
[[ "$GITHUB_REF_NAME" == "macos-$version-beta."* || "$GITHUB_REF_NAME" == "candidate-$version" ]]
[[ $(awk -F '"' '/^version = / {print $2;exit}' native/Cargo.toml) == "$version" ]]
work=$(mktemp -d)
app="$work/image/Pitergram.app"
bin="$app/Contents/MacOS/Pitergram"
resources="$app/Contents/Resources"
mkdir -p "$app/Contents/MacOS" "$resources" "$work/profile" target/mac-dist
cp packaging/Info.plist "$app/Contents/"
plutil -lint "$app/Contents/Info.plist"
cp native/icons/icon.icns LICENSE native/GPL-3.txt native/fonts/{OFL.txt,Reactions-OFL.txt,OxigramFlags-LICENSE.md} packaging/opus-pure-LICENSE "$resources/"
lipo -create target/{aarch64,x86_64}-apple-darwin/release/oxigram-native -output "$bin"
chmod +x "$bin"
lipo "$bin" -verify_arch arm64 x86_64
archive="$work/ntgcalls.zip"
curl -fsSL --retry 3 https://github.com/pytgcalls/ntgcalls/releases/download/v3.0.7/ntgcalls.macos-arm64-shared_libs.zip -o "$archive"
echo "3977496e1e497924991fec215d32fdf3c35545959f4bb622fefb6bd6467d9b70  $archive" | shasum -a 256 -c -
mkdir -p "$app/Contents/Frameworks" "$resources/NTgCalls"
lib="$app/Contents/Frameworks/libntgcalls.dylib"
unzip -p "$archive" lib/libntgcalls.dylib > "$lib"
unzip -j "$archive" LICENSE THIRD_PARTY_NOTICES.md -d "$resources/NTgCalls"
lipo "$lib" -verify_arch arm64
codesign --force --sign - --timestamp=none "$lib"
codesign --verify --strict "$lib"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --all-architectures --verbose=2 "$app"
ln -s /Applications "$work/image/Applications"
dmg="target/mac-dist/pitergram-macos-universal-$version.dmg"
hdiutil create -volname Pitergram -srcfolder "$work/image" -format UDZO -ov "$dmg"
hdiutil verify "$dmg"
hdiutil attach -readonly -nobrowse -mountpoint "$work/mounted" "$dmg"
trap 'hdiutil detach "$work/mounted"' EXIT
installed="$work/mounted/Pitergram.app"
codesign --verify --strict --all-architectures "$installed"
cmp "$bin" "$installed/Contents/MacOS/Pitergram"
OXIGRAM_HOME="$work/profile" "$installed/Contents/MacOS/Pitergram" &
pid=$!
sleep 6
kill -0 "$pid"
ps -p "$pid" -o pid,rss,comm
kill "$pid"
wait "$pid" || true
# Spotlight can still have the image open after the smoke test.
hdiutil detach "$work/mounted" || { sleep 3; hdiutil detach "$work/mounted"; }
trap - EXIT
bash packaging/test-swap.sh
xattr -w com.apple.quarantine '0081;60000000;Pitergram;' "$dmg"
stage=$(bash native/src/update/stage.sh "$dmg" "$work/Pitergram.app" "$version")
cmp "$bin" "$stage/Pitergram.app/Contents/MacOS/Pitergram"
xattr -p com.apple.quarantine "$stage/Pitergram.app"
cd target/mac-dist
shasum -a 256 "${dmg##*/}" > SHA256SUMS.txt
shasum -a 256 -c SHA256SUMS.txt

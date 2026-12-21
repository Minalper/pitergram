set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
image=$1
app=$2
version=$3
stage=$(mktemp -d "${app%/*}/.pitergram.XXXXXXXX")
mount="$stage/mount"
new="$stage/Pitergram.app"
mkdir "$mount"
trap 'if [[ ! -d "$mount" ]] || hdiutil detach "$mount" >/dev/null 2>&1 || rmdir "$mount" 2>/dev/null; then rm -rf "$stage"; fi' EXIT
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$image" >/dev/null
ditto "$mount/Pitergram.app" "$new"
hdiutil detach "$mount" >/dev/null || { sleep 3; hdiutil detach "$mount" >/dev/null; }
[[ ! -L "$new" && -x "$new/Contents/MacOS/Pitergram" ]]
plist="$new/Contents/Info.plist"
[[ $(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$plist") == app.pitergram.desktop ]]
[[ $(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$plist") == "$version" ]]
codesign --verify --strict --all-architectures "$new"
mark=$(xattr -p com.apple.quarantine "$image")
[[ -n "$mark" ]]
xattr -w com.apple.quarantine "$mark" "$new"
rmdir "$mount" 2>/dev/null || [[ ! -e "$mount" ]]
trap - EXIT
printf '%s' "$stage"

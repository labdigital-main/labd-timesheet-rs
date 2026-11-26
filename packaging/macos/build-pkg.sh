#!/bin/bash
# Build the macOS installer: Timesheet.app (one universal binary for Apple
# silicon and Intel) in /Applications, and the `timesheet` command in
# /usr/local/bin. Uses only Apple's own tools (lipo, sips, iconutil, codesign,
# pkgbuild, productbuild).
#
#   packaging/macos/build-pkg.sh VERSION OUT_DIR BINARY [BINARY…]
#
# BINARYs are `timesheet` builds for the architectures to include.
# Not signed with a Developer ID (yet): the app is signed ad hoc, so macOS asks
# once to allow it (System Settings → Privacy & Security → Open Anyway).
set -euo pipefail

version=$1
out=$2
shift 2
[ $# -ge 1 ] || { echo "usage: $0 VERSION OUT_DIR BINARY [BINARY…]" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
icon=$here/../icon.png
id=nl.labdigital.timesheet

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# the payload holds only the app: shared folders (/Applications, /usr/local/bin)
# are never part of it, so their owner and permissions are left alone
root=$work/root
app=$root/Timesheet.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$out"

# one binary for every architecture given
lipo -create "$@" -output "$app/Contents/MacOS/timesheet"
chmod 755 "$app/Contents/MacOS/timesheet"
lipo -info "$app/Contents/MacOS/timesheet"

# icon: every size macOS wants, from the 1024px PNG
iconset=$work/Timesheet.iconset
mkdir "$iconset"
for s in 16 32 128 256 512; do
  sips -z "$s" "$s" "$icon" --out "$iconset/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) "$icon" --out "$iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Timesheet.icns"

# oldest macOS the binaries support: 11 when Apple silicon only, else 10.13
min_os=10.13
lipo -archs "$app/Contents/MacOS/timesheet" | grep -q x86_64 || min_os=11.0

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>Timesheet</string>
  <key>CFBundleExecutable</key><string>timesheet</string>
  <key>CFBundleIconFile</key><string>Timesheet</string>
  <key>CFBundleIdentifier</key><string>$id</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Timesheet</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>LSMinimumSystemVersion</key><string>$min_os</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>Lab Digital</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"

# ad-hoc signature over the whole bundle (Apple silicon won't run unsigned code)
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --verbose=2 "$app"

# install exactly in /Applications, even if another copy of the app exists elsewhere
pkgbuild --analyze --root "$root" "$work/components.plist"
/usr/libexec/PlistBuddy -c "Set :0:BundleIsRelocatable false" "$work/components.plist"
plutil -p "$work/components.plist"
/usr/libexec/PlistBuddy -c "Print :0:BundleIsRelocatable" "$work/components.plist" | grep -qx false
# the `timesheet` command: a link made by the postinstall script
pkgbuild --root "$root" --component-plist "$work/components.plist" --scripts "$here/scripts" \
  --identifier "$id" --version "$version" --install-location /Applications "$work/timesheet.pkg"

# the installer: oldest macOS and the architectures (productbuild's own requirements), a title
/usr/libexec/PlistBuddy -c "Add :os array" -c "Add :os:0 string $min_os" -c "Add :arch array" "$work/requirements.plist"
i=0
for a in $(lipo -archs "$app/Contents/MacOS/timesheet"); do
  /usr/libexec/PlistBuddy -c "Add :arch:$i string $a" "$work/requirements.plist"
  i=$((i + 1))
done
plutil -p "$work/requirements.plist"
productbuild --synthesize --product "$work/requirements.plist" --package "$work/timesheet.pkg" "$work/distribution.xml"
sed -i '' -e "s|<installer-gui-script minSpecVersion=\"[0-9]*\">|&<title>Timesheet $version</title>|" "$work/distribution.xml"
grep -q '<title>' "$work/distribution.xml" || { echo "could not add the title to distribution.xml" >&2; exit 1; }
grep -q "$min_os" "$work/distribution.xml" || { echo "the minimum macOS is missing from distribution.xml" >&2; exit 1; }
cat "$work/distribution.xml"
pkg=$out/Timesheet-$version.pkg
productbuild --distribution "$work/distribution.xml" --package-path "$work" "$pkg"
pkgutil --payload-files "$pkg"
echo "built $pkg"

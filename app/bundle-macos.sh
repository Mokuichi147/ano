#!/usr/bin/env bash
# macOS のデスクトップ版を ano.app にまとめる。--install を付けると /Applications に入れる。
# 署名はこの Mac だけで使う ad-hoc 署名。
#
#   app/bundle-macos.sh             # target/release/ano.app を作る
#   app/bundle-macos.sh --install   # 作って /Applications/ano.app に入れる
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
die() { echo "error: $*" >&2; exit 1; }

install=false
case "${1:-}" in
  "") ;;
  --install) install=true ;;
  *) die "使い方: app/bundle-macos.sh [--install]" ;;
esac
[ "$(uname -s)" = Darwin ] || die "macOS でだけ使えます"

cargo build --manifest-path "$root/Cargo.toml" -p ano-app --release
target="$(cargo metadata --manifest-path "$root/Cargo.toml" --format-version 1 --no-deps \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/Cargo.toml" | head -n 1)"

app="$target/release/ano.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$target/release/ano-app" "$app/Contents/MacOS/ano-app"

# アイコン: iOS のアイコンを macOS の形にし、各サイズを icns にまとめる。
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
swift "$here/macos/rounded-icon.swift" \
  "$here/Ano/Assets.xcassets/AppIcon.appiconset/icon.png" "$work/icon.png"
iconset="$work/AppIcon.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$work/icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$work/icon.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"

# Bundle ID は iOS 版（com.mokuichi147.ano）と分ける。Apple シリコンの Mac では
# iOS 版も動くので、同じ ID だと取り違えられる。
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>ano</string>
  <key>CFBundleDisplayName</key>
  <string>ano</string>
  <key>CFBundleIdentifier</key>
  <string>com.mokuichi147.ano.desktop</string>
  <key>CFBundleExecutable</key>
  <string>ano-app</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$version</string>
  <key>CFBundleVersion</key>
  <string>$version</string>
  <key>CFBundleDevelopmentRegion</key>
  <string>ja</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>同じネットワークの AI サーバー（LM Studio など）や、ほかのデバイスの ano に接続します。</string>
</dict>
</plist>
PLIST

codesign --force --sign - "$app"
echo "作成しました: $app"

if $install; then
  rm -rf "/Applications/ano.app"
  ditto "$app" "/Applications/ano.app"
  echo "入れました: /Applications/ano.app"
fi

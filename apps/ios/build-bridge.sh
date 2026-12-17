#!/usr/bin/env bash
# Xcode のビルドから呼ばれ、ano（Rust）をアプリに入れる静的ライブラリにする。
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

case "${PLATFORM_NAME:-}" in
  iphoneos) target=aarch64-apple-ios ;;
  iphonesimulator) target=aarch64-apple-ios-sim ;;
  *) echo "error: PLATFORM_NAME が不明です: ${PLATFORM_NAME:-}（Xcode からビルドしてください）" >&2; exit 1 ;;
esac
command -v cargo >/dev/null 2>&1 || { echo "error: cargo がありません。Rust を入れてください" >&2; exit 1; }
if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx "$target"; then
  rustup target add "$target"
fi

profile=dev directory=debug
if [ "${CONFIGURATION:-Debug}" = Release ]; then
  profile=release directory=release
fi

# Xcode の SDK の設定が、ビルドスクリプト（この Mac 用）に渡らないようにする。
cd "$root"
env -u SDKROOT -u LIBRARY_PATH -u CPATH \
  IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-26.0}" \
  CARGO_TARGET_DIR="$root/target" \
  cargo build --package ano-bridge --lib --target "$target" --profile "$profile"
mkdir -p "$BUILT_PRODUCTS_DIR/ano-bridge"
cp "$root/target/$target/$directory/libano_bridge.a" "$BUILT_PRODUCTS_DIR/ano-bridge/"

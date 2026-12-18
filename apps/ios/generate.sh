#!/usr/bin/env bash
# Ano.xcodeproj を作る。読み上げに使う tts-server のフォルダは、環境変数か
# Local.env（git 管理外）の TTS_SERVER_PATH で指定する。省略時は ano の隣の
# tts-server を使う。
#
#   apps/ios/generate.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
die() { echo "error: $*" >&2; exit 1; }

command -v xcodegen >/dev/null 2>&1 || die "xcodegen がありません。brew install xcodegen で入れてください"

if [ -z "${TTS_SERVER_PATH:-}" ] && [ -f "$here/Local.env" ]; then
  # shellcheck disable=SC1091
  . "$here/Local.env"
fi
if [ -z "${TTS_SERVER_PATH:-}" ]; then
  # git worktree からでも、元のリポジトリの隣を見る。
  git_dir="$(cd "$here" && git rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)"
  repository="${git_dir:+$(dirname "$git_dir")}"
  TTS_SERVER_PATH="$(dirname "${repository:-$(cd "$here/../.." && pwd)}")/tts-server"
fi
[ -f "$TTS_SERVER_PATH/Package.swift" ] ||
  die "tts-server が見つかりません: $TTS_SERVER_PATH（Local.env に TTS_SERVER_PATH=/path/to/tts-server と書いてください）"
TTS_SERVER_PATH="$(cd "$TTS_SERVER_PATH" && pwd)"
export TTS_SERVER_PATH

cd "$here"
xcodegen generate --spec project.yml
echo "tts-server: $TTS_SERVER_PATH"

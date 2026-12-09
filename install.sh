#!/bin/sh
# Installs tf (macOS, Apple silicon) from the public GitHub releases.
#   curl -fsSL https://raw.githubusercontent.com/alexander-katanov/taskflow/main/install.sh | sh
# Env: TF_VERSION=vX.Y.Z   a release to install (default: the latest)
#      TF_INSTALL_DIR=DIR  where to put tf (default: ~/.local/bin)
# It only downloads, checks the sha256 and copies one file. It never edits shell files,
# never installs launchd agents and never touches ~/.taskflow.
# The asset names must match the Pack step of .github/workflows/publish.yml.
set -eu

REPO="${TF_REPO:-alexander-katanov/taskflow}"
API="${TF_API_BASE:-https://api.github.com/repos/$REPO}"
DL="${TF_DOWNLOAD_BASE:-https://github.com/$REPO/releases/download}"
TARGET="aarch64-apple-darwin"
DIR="${TF_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

os=$(uname -s)
arch=$(uname -m)
if [ "$os" != "Darwin" ] || [ "$arch" != "arm64" ]; then
  die "this installer supports macOS on Apple silicon (arm64) only; this machine is $os/$arch.
Build from source instead: cargo install --git https://github.com/$REPO tf --locked"
fi
command -v curl >/dev/null 2>&1 || die "curl is required"
command -v shasum >/dev/null 2>&1 || die "shasum is required"

tmp=$(mktemp -d "${TMPDIR:-/tmp}/tf-install.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM

# version
if [ -n "${TF_VERSION:-}" ]; then
  tag="v${TF_VERSION#v}"
else
  say "Looking up the latest release of $REPO ..."
  if ! curl -fsSL -m 30 -H "Accept: application/vnd.github+json" "$API/releases/latest" -o "$tmp/latest.json" 2>/dev/null; then
    die "could not find the latest release (no release published yet, or no network). Set TF_VERSION=vX.Y.Z to choose one."
  fi
  tag=$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$tmp/latest.json" | head -n 1)
  [ -n "$tag" ] || die "could not read the release version from GitHub's answer"
fi
case "$tag" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  *) die "bad version '$tag' (expected vX.Y.Z)" ;;
esac

archive="tf-$tag-$TARGET.tar.gz"
say "Downloading tf $tag ..."
for f in "$archive" "$archive.sha256"; do
  curl -fsSL -m 300 "$DL/$tag/$f" -o "$tmp/$f" 2>/dev/null \
    || die "could not download $DL/$tag/$f (does release $tag exist, and does it have a macOS arm64 build?)"
done

(cd "$tmp" && shasum -a 256 -c "$archive.sha256" >/dev/null 2>&1) \
  || die "sha256 check FAILED for $archive; nothing was installed."
say "sha256 ok"

tar -xzf "$tmp/$archive" -C "$tmp" tf || die "could not unpack $archive"

had_old=""
if [ -x "$DIR/tf" ]; then had_old=1; fi

mkdir -p "$DIR"
cp "$tmp/tf" "$DIR/tf.new.$$"
chmod 755 "$DIR/tf.new.$$"
xattr -d com.apple.quarantine "$DIR/tf.new.$$" >/dev/null 2>&1 || true
mv -f "$DIR/tf.new.$$" "$DIR/tf"
say "Installed $DIR/tf"

case ":$PATH:" in
  *":$DIR:"*) ;;
  *)
    say ""
    say "$DIR is not on your PATH. Add this line to ~/.zshrc, then open a new terminal:"
    say "  export PATH=\"$DIR:\$PATH\""
    ;;
esac

for dep in claude git; do
  command -v "$dep" >/dev/null 2>&1 || say "warning: '$dep' not found; tf needs it."
done
command -v gh >/dev/null 2>&1 || say "note: 'gh' not found; it is needed only if you want tf to open pull requests."

if [ -n "$had_old" ]; then
  home="${TASKFLOW_HOME:-$HOME/.taskflow}"
  running=""
  if [ -f "$home/tfd.pid" ] && kill -0 "$(cat "$home/tfd.pid" 2>/dev/null)" 2>/dev/null; then running=1; fi
  if [ -S "$home/tfd.sock" ]; then running=1; fi
  if [ -n "$running" ]; then
    say ""
    say "tf was already installed and its dispatcher / session server is running: run \`tf restart\` to switch them to the new version."
  fi
fi

say ""
"$DIR/tf" -V || true
say ""
say "Next: see Quick start in the README (tf init <name> <folder>, then run \`tf\`); press ? in the TUI for the keys."

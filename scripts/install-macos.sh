#!/bin/sh
# Builds deskdive and installs it over the copy in ~/.local/bin.
#
#   scripts/install-macos.sh
#
# macOS ties Screen Recording and Accessibility to the signature, so the new
# binary is signed like the installed one. DESKDIVE_SIGN_IDENTITY names another
# certificate, DESKDIVE_INSTALL_DIR another directory. A running daemon is left
# alone.
set -eu
cd "$(dirname "$0")/.."

dir=${DESKDIVE_INSTALL_DIR:-${XDG_BIN_HOME:-$HOME/.local/bin}}
bin=$dir/deskdive
cargo build --release --locked --bin deskdive

signature=$(codesign -dvv "$bin" 2>&1 || true)
certificate=$(printf '%s\n' "$signature" | sed -n 's/^Authority=//p' | head -1)
identifier=
# An unsigned build carries an identifier that changes with every build.
if [ -n "$certificate" ]; then
  identifier=$(printf '%s\n' "$signature" | sed -n 's/^Identifier=//p')
fi
identifier=${identifier:-io.github.lymvista.deskdive}
identity=${DESKDIVE_SIGN_IDENTITY:-$certificate}
if [ -z "$identity" ]; then
  identity=-
  cat >&2 <<'EOF'
Warning: no certificate, so this build is signed ad hoc. macOS will ask for
Screen Recording and Accessibility again after every build. To keep them, set
DESKDIVE_SIGN_IDENTITY to a name from: security find-identity -v -p codesigning
EOF
elif [ -n "$certificate" ] && [ "$identity" != "$certificate" ]; then
  echo "Warning: the certificate changes, so macOS may ask for permissions again." >&2
fi

mkdir -p "$dir"
new=$(mktemp "$dir/.deskdive.XXXXXX")
trap 'rm -f "$new"' EXIT
cp target/release/deskdive "$new"
chmod 755 "$new"
codesign --force --identifier "$identifier" --sign "$identity" "$new"
codesign --verify --strict "$new"
"$new" --version

running=
if [ -x "$bin" ] && "$bin" daemon status >/dev/null 2>&1; then
  running=1
fi
# Renaming never changes the file that a running process uses.
mv -f "$new" "$bin"
trap - EXIT
echo "Installed $bin"
if [ -n "$running" ]; then
  echo "A daemon still runs the previous build. This script did not restart it."
  echo "Recent builds change over by themselves after a few idle minutes. To do it now, run:"
  echo "  deskdive daemon stop && deskdive daemon start"
fi

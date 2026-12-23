#!/bin/sh
# Builds DeskDive.app: the voice panel, its shortcut, and actions for Shortcuts,
# Spotlight and Siri. Needs Xcode 26 or later and an existing `deskdive` binary.
#
#   scripts/macos-app.sh [--install] [path/to/deskdive]
#
# --install puts it in ~/Applications. Otherwise it stays in target/.
# DESKDIVE_SIGN_IDENTITY names the certificate. The default is the first Apple
# Development one. Without any it is signed ad hoc, and macOS asks for the
# microphone again after every build.
set -eu
cd "$(dirname "$0")/.."

install=
if [ "${1:-}" = "--install" ]; then
  install=1
  shift
fi
tool=${1:-target/release/deskdive}
if [ ! -x "$tool" ]; then
  echo "No binary at $tool. Run: cargo build --release --locked" >&2
  exit 1
fi

source=macos/DeskDive
work=target/macos-app
app=$work/DeskDive.app
id=${DESKDIVE_APP_ID:-io.github.deskdive.app}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
triple=$(uname -m)-apple-macos26.0
sdk=$(xcrun --sdk macosx --show-sdk-path)
swiftc=$(xcrun --find swiftc)

rm -rf "$work"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"

# Shortcuts reads the actions from metadata that Xcode extracts at build time.
echo '["AppIntent","AppShortcutsProvider","AppEnum","AppEntity","EntityQuery","DynamicOptionsProvider"]' \
  >"$work/protocols.json"
"$swiftc" -O -whole-module-optimization -parse-as-library -swift-version 6 \
  -module-name DeskDive -target "$triple" -sdk "$sdk" \
  -emit-const-values-path "$work/DeskDive.swiftconstvalues" \
  -Xfrontend -const-gather-protocols-file -Xfrontend "$work/protocols.json" \
  -o "$app/Contents/MacOS/DeskDive" "$source"/*.swift
strip -x "$app/Contents/MacOS/DeskDive"
# `deskdive listen` shows its panel with this copy. Outside Contents/MacOS it has
# no bundle identity, so macOS never mistakes it for the app.
cp "$app/Contents/MacOS/DeskDive" "$app/Contents/Helpers/DeskDiveFeed"

ls "$PWD/$source"/*.swift >"$work/sources"
echo "$PWD/$work/DeskDive.swiftconstvalues" >"$work/constvalues"
xcrun appintentsmetadataprocessor --output "$app/Contents/Resources" \
  --toolchain-dir "$(dirname "$(dirname "$(dirname "$swiftc")")")" \
  --module-name DeskDive --sdk-root "$sdk" \
  --xcode-version "$(xcodebuild -version | awk '/Build version/ {print $3}')" \
  --platform-family macOS --deployment-target 26.0 --target-triple "$triple" \
  --source-file-list "$work/sources" --swift-const-vals-list "$work/constvalues" \
  --no-app-shortcuts-localization --force --quiet-warnings

xcrun actool "$source/AppIcon.icon" --compile "$app/Contents/Resources" --app-icon AppIcon \
  --platform macosx --minimum-deployment-target 26.0 --target-device mac \
  --output-partial-info-plist "$work/icon.plist" --errors --output-format human-readable-text \
  >"$work/actool.log" || { cat "$work/actool.log" >&2; exit 1; }

plist=$app/Contents/Info.plist
cp "$source/Info.plist" "$plist"
plutil -insert CFBundleIdentifier -string "$id" "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$version" "$plist"
cp "$tool" "$app/Contents/Helpers/deskdive"

identity=${DESKDIVE_SIGN_IDENTITY:-$(security find-identity -v -p codesigning |
  sed -n 's/.*"\(Apple Development: .*\)"$/\1/p' | head -1)}
if [ -z "$identity" ]; then
  identity=-
  echo "No signing certificate: signing ad hoc." >&2
fi
codesign --force --identifier "$id.helper" --sign "$identity" "$app/Contents/Helpers/deskdive"
codesign --force --identifier "$id.feed" --sign "$identity" "$app/Contents/Helpers/DeskDiveFeed"
codesign --force --identifier "$id" --sign "$identity" "$app"
codesign --verify --strict --deep "$app"

if [ -n "$install" ]; then
  mkdir -p "$HOME/Applications"
  # Replaced in one step, so a failed copy never leaves half an app.
  rm -rf "$HOME/Applications/.DeskDive.app.new"
  cp -R "$app" "$HOME/Applications/.DeskDive.app.new"
  rm -rf "$HOME/Applications/DeskDive.app"
  mv "$HOME/Applications/.DeskDive.app.new" "$HOME/Applications/DeskDive.app"
  app=$HOME/Applications/DeskDive.app
fi
echo "Built $app"

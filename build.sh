#!/bin/sh
# Builds Recorder.app for macOS on Apple Silicon (M1 and later). Output: dist/Recorder.app
# Uses the Rust toolchain in ~/.cargo without touching the global PATH.
# CODESIGN_IDENTITY=<name> signs with a real certificate; the default is an ad-hoc signature,
# which macOS treats as a new app after every build (permissions must be granted again).
set -eu
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"
# .cargo/config.toml points target-dir to the Windows build machine: build here instead.
export CARGO_TARGET_DIR="$PWD/target"
export MACOSX_DEPLOYMENT_TARGET=13.0

cargo build --release -p recorder --target aarch64-apple-darwin

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
app=dist/Recorder.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp target/aarch64-apple-darwin/release/recorder "$app/Contents/MacOS/recorder"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
codesign --force --sign "${CODESIGN_IDENTITY:--}" "$app"
codesign --verify --strict "$app"
ls -l "$app/Contents/MacOS/recorder"

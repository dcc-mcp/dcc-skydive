#!/usr/bin/env bash
# Apple Silicon test bundle. The OS still requires native permissions for capture and input.
set -euo pipefail
cd "$(dirname "$0")/.."
test "$(uname -m)" = arm64
export CARGO_TARGET_DIR="$PWD/target"
export SHERPA_ONNX_ARCHIVE_DIR="$PWD/.work/mac"
export CMAKE_POLICY_VERSION_MINIMUM=3.5
mkdir -p "$SHERPA_ONNX_ARCHIVE_DIR" dist
fetch() {
  local file="$SHERPA_ONNX_ARCHIVE_DIR/${1##*/}"
  curl --retry 3 -fLsS "$1" -o "$file"
  echo "$2  $file" | shasum -a 256 -c -
}
github=https://github.com
fetch "$github/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-osx-arm64-shared-lib.tar.bz2" 9a4eed2cc5315d1de1edd5bba8c826605f1c2e319410c50c900f1b5df172751c
model=sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-int8-2026-06-05
fetch "$github/k2-fsa/sherpa-onnx/releases/download/asr-models/$model.tar.bz2" 14919f03b74d9001fc8f2689c2ab1ea42c436db269e8c809144492f41612bfff
fetch "$github/dcc-mcp/dcc-cua/releases/download/v1.35.0/dcc-cua-1.35.0-aarch64-apple-darwin.tar.gz" 80179c3a07a82b5a0d156eb48bf1f4807ee219f6f11f68bd07550f0089960777
fetch "$github/dcc-mcp/dcc-mcp-cli/releases/download/v0.23.4/dccmcp-0.23.4-macos-universal2.zip" c1f65c10732577b36855e4dcc205583e7f623c73a5d4b4b123ff713ea2396ab1
fetch "$github/dcc-mcp/cuemesh/releases/download/v0.14.1/cuemesh-v0.14.1-macos-aarch64.tar.gz" 27988773685e1f6ac7d63726b5491cd94c7d33698eda658bc31e92a60f09ba28
npm ci --prefix hud/web --no-audit --no-fund
npm run build --prefix hud/web
cargo build --release --manifest-path hud/Cargo.toml --locked
cargo test --release --manifest-path hud/Cargo.toml --locked
app="$PWD/dist/DCC Buddy Voice.app"
bin="$app/Contents/MacOS"
resources="$app/Contents/Resources"
mkdir -p "$bin/cua" "$bin/model" "$resources/notices"
cp target/release/dcc-buddy-voice "$bin/"
cp -L target/release/*.dylib "$bin/"
cp notices/*.txt hud/assets/selector.js.LEGAL.txt "$resources/notices/"
cp README.md LICENSE "$resources/"
tar -xzf "$SHERPA_ONNX_ARCHIVE_DIR/dcc-cua-1.35.0-aarch64-apple-darwin.tar.gz" -C "$bin/cua" dcc-cua libdcc_cua_sdk.dylib
tar -xzf "$SHERPA_ONNX_ARCHIVE_DIR/cuemesh-v0.14.1-macos-aarch64.tar.gz" -C "$bin" cuemesh
unzip -qo "$SHERPA_ONNX_ARCHIVE_DIR/dccmcp-0.23.4-macos-universal2.zip" dccmcp -d "$bin"
tar -xjf "$SHERPA_ONNX_ARCHIVE_DIR/$model.tar.bz2" -C "$SHERPA_ONNX_ARCHIVE_DIR"
cp "$SHERPA_ONNX_ARCHIVE_DIR/$model/"{tokens.txt,encoder.int8.onnx,decoder.onnx,joiner.int8.onnx} "$bin/model/"
chmod +x "$bin/cua/dcc-cua" "$bin/cuemesh" "$bin/dccmcp"
cp scripts/Info.plist "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
codesign --force -s - "$app"
codesign --verify "$app"
"$bin/cua/dcc-cua" --version
"$bin/cuemesh" --version
"$bin/dccmcp" --version
"$bin/dcc-buddy-voice" --check-bundle
ditto -c -k --keepParent "$app" dist/dcc-buddy-voice-0.1.0-macos-arm64.zip
(cd dist && shasum -a 256 dcc-buddy-voice-0.1.0-macos-arm64.zip > SHA256SUMS-mac)

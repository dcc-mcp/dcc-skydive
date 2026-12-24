#!/usr/bin/env bash
# Native macOS test bundle. The OS still requires native permissions for capture and input.
set -euo pipefail
cd "$(dirname "$0")/.."
native=$(uname -m)
case "$native" in
  arm64)
    arch=arm64
    rust_arch=aarch64
    speech_sha=9a4eed2cc5315d1de1edd5bba8c826605f1c2e319410c50c900f1b5df172751c
    cua_sha=80179c3a07a82b5a0d156eb48bf1f4807ee219f6f11f68bd07550f0089960777
    ;;
  x86_64)
    arch=x64
    rust_arch=x86_64
    speech_sha=eeec93f462987619adfa83799fecf81c7a919566909948f2bbfc241fba706397
    cua_sha=a635f1782f7c1ea0f676ec9edbb08bbfcca6523a912c75c9269509016b9e1d64
    ;;
  *) echo 'Unsupported Mac architecture' >&2; exit 1 ;;
esac
test "${EXPECTED_ARCH:-$arch}" = "$arch"
speech="sherpa-onnx-v2.0.4-osx-$arch-shared-lib"
cua="dcc-cua-1.35.0-$rust_arch-apple-darwin.tar.gz"
version=$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' hud/Cargo.toml)
test -n "$version"
expected_tag="${DCC_BUDDY_RELEASE_TAG:-}"
if [[ -z "$expected_tag" && ${GITHUB_REF_TYPE:-} == tag ]]; then
  expected_tag="${GITHUB_REF_NAME}"
fi
if [[ -n "$expected_tag" ]]; then
  test "${expected_tag%%-*}" = "v$version"
fi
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
fetch "$github/k2-fsa/sherpa-onnx/releases/download/v2.0.4/$speech.tar.bz2" "$speech_sha"
model=sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-int8-2026-06-05
fetch "$github/k2-fsa/sherpa-onnx/releases/download/asr-models/$model.tar.bz2" 14919f03b74d9001fc8f2689c2ab1ea42c436db269e8c809144492f41612bfff
fetch "$github/dcc-mcp/dcc-cua/releases/download/v1.35.0/$cua" "$cua_sha"
fetch "$github/dcc-mcp/dcc-mcp-cli/releases/download/v0.23.4/dccmcp-0.23.4-macos-universal2.zip" c1f65c10732577b36855e4dcc205583e7f623c73a5d4b4b123ff713ea2396ab1
# The Intel upstream helpers can be unsigned. Verify the archive above,
# sign nested code inside-out, then pin the bytes that will actually ship.
staged="$SHERPA_ONNX_ARCHIVE_DIR/helpers-$arch"
mkdir -p "$staged"
tar -xzf "$SHERPA_ONNX_ARCHIVE_DIR/$cua" -C "$staged" dcc-cua libdcc_cua_sdk.dylib
chmod +x "$staged/dcc-cua"
for file in "$staged/libdcc_cua_sdk.dylib" "$staged/dcc-cua"; do
  lipo "$file" -verify_arch "$native"
  if ! codesign --verify --strict "$file" 2>/dev/null; then
    codesign --force --timestamp=none --sign - "$file"
  fi
  codesign --verify --strict "$file"
done
export DCC_BUDDY_CUA_SHA256 DCC_BUDDY_CUA_SDK_SHA256
DCC_BUDDY_CUA_SHA256=$(shasum -a 256 "$staged/dcc-cua" | cut -d' ' -f1)
DCC_BUDDY_CUA_SDK_SHA256=$(shasum -a 256 "$staged/libdcc_cua_sdk.dylib" | cut -d' ' -f1)
"$staged/dcc-cua" --version
mesh_rev=fd3a3ee3121f7aba6e696f540ba7f0beeccfeeaf
if [[ ! -e .work/cuemesh-source ]]; then
  (
    stage=$(mktemp -d "$PWD/.work/cuemesh-checkout.XXXXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    git init -q "$stage"
    git -C "$stage" fetch -q --depth=1 "$github/dcc-mcp/cuemesh.git" "$mesh_rev"
    git -C "$stage" checkout --detach -q FETCH_HEAD
    test "$(git -C "$stage" rev-parse HEAD)" = "$mesh_rev"
    test ! -e .work/cuemesh-source
    mv "$stage" .work/cuemesh-source
    trap - EXIT
  )
fi
test "$(git -C .work/cuemesh-source rev-parse HEAD)" = "$mesh_rev"
test -z "$(git -C .work/cuemesh-source status --porcelain --untracked-files=no)"
cargo build --manifest-path .work/cuemesh-source/Cargo.toml --target-dir "$PWD/.work/cuemesh-target" --locked --release --bin cuemesh
mesh="$PWD/.work/cuemesh-target/release/cuemesh"
codesign --force -s - "$mesh"
export DCC_BUDDY_CUEMESH_SHA256
DCC_BUDDY_CUEMESH_SHA256=$(shasum -a 256 "$mesh" | cut -d' ' -f1)
npm ci --prefix hud/web --no-audit --no-fund
npm run build --prefix hud/web
npm test --prefix hud/web
node --check hud/assets/buddy.js
# Extract only the slice native to this runner.
unzip -qo "$SHERPA_ONNX_ARCHIVE_DIR/dccmcp-0.23.4-macos-universal2.zip" dccmcp -d "$SHERPA_ONNX_ARCHIVE_DIR"
lipo "$SHERPA_ONNX_ARCHIVE_DIR/dccmcp" -thin "$native" -output "$SHERPA_ONNX_ARCHIVE_DIR/dccmcp-$arch"
codesign --force -s - "$SHERPA_ONNX_ARCHIVE_DIR/dccmcp-$arch"
DCC_BUDDY_MCP_SHA256=$(shasum -a 256 "$SHERPA_ONNX_ARCHIVE_DIR/dccmcp-$arch" | cut -d' ' -f1)
export DCC_BUDDY_MCP_SHA256
# Use the verified libraries even if a restored cache has an empty native directory.
tar -xjf "$SHERPA_ONNX_ARCHIVE_DIR/$speech.tar.bz2" -C "$SHERPA_ONNX_ARCHIVE_DIR"
export SHERPA_ONNX_LIB_DIR="$SHERPA_ONNX_ARCHIVE_DIR/$speech/lib"
test -s "$SHERPA_ONNX_LIB_DIR/libsherpa-onnx-c-api.dylib"
test -s "$SHERPA_ONNX_LIB_DIR/libonnxruntime.dylib"
cargo clean --release -p sherpa-onnx-sys --manifest-path hud/Cargo.toml
cargo build --release --manifest-path hud/Cargo.toml --locked
DYLD_FALLBACK_LIBRARY_PATH="$SHERPA_ONNX_LIB_DIR" cargo test --release --manifest-path hud/Cargo.toml --locked
app="$PWD/dist/DCC Buddy Voice.app"
bin="$app/Contents/MacOS"
resources="$app/Contents/Resources"
helpers="$app/Contents/Helpers"
mkdir -p "$bin" "$helpers" "$resources/model" "$resources/notices"
cp target/release/dcc-buddy-voice "$bin/"
cp -L "$SHERPA_ONNX_LIB_DIR/"*.dylib "$bin/"
cp notices/*.txt hud/assets/selector.js.LEGAL.txt "$resources/notices/"
cp README.md LICENSE "$resources/"
cp "$staged/dcc-cua" "$staged/libdcc_cua_sdk.dylib" "$helpers/"
cp "$mesh" "$bin/cuemesh"
cp "$SHERPA_ONNX_ARCHIVE_DIR/dccmcp-$arch" "$bin/dccmcp"
tar -xjf "$SHERPA_ONNX_ARCHIVE_DIR/$model.tar.bz2" -C "$SHERPA_ONNX_ARCHIVE_DIR"
cp "$SHERPA_ONNX_ARCHIVE_DIR/$model/"{tokens.txt,encoder.int8.onnx,decoder.onnx,joiner.int8.onnx} "$resources/model/"
chmod +x "$helpers/dcc-cua" "$bin/cuemesh" "$bin/dccmcp"
cp scripts/Info.plist "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
for lib in "$bin"/*.dylib; do
  codesign --force -s - "$lib"
done
(cd "$app/Contents" && shasum -a 256 Helpers/dcc-cua Helpers/libdcc_cua_sdk.dylib MacOS/cuemesh MacOS/dccmcp > Resources/notices/native-components.sha256)
codesign --force -s - "$app"
codesign --verify --deep --strict "$app"
(cd "$app/Contents" && shasum -a 256 -c Resources/notices/native-components.sha256)
otool -L "$bin/dcc-buddy-voice"
otool -l "$bin/dcc-buddy-voice" | grep 'path @executable_path (offset'
"$helpers/dcc-cua" --version
"$bin/cuemesh" --version
"$bin/dccmcp" --version
env -u DYLD_LIBRARY_PATH -u DYLD_FALLBACK_LIBRARY_PATH "$bin/dcc-buddy-voice" --check-bundle
archive="dcc-buddy-voice-$version-macos-$arch.zip"
ditto -c -k --keepParent "$app" "dist/$archive"
(cd dist && shasum -a 256 "$archive" > "SHA256SUMS-mac-$arch")

#!/usr/bin/env bash
# Ubuntu 24.04 x86-64. No display, user credentials or microphone are needed.
set -euo pipefail
cd "$(dirname "$0")/.."
test "$(uname -sm)" = "Linux x86_64"
version=$(sed -nE 's/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' hud/Cargo.toml)
test -n "$version"
expected_tag="${DCC_BUDDY_RELEASE_TAG:-}"
if [[ -z "$expected_tag" && ${GITHUB_REF_TYPE:-} == tag ]]; then
  expected_tag="${GITHUB_REF_NAME}"
fi
if [[ -n "$expected_tag" ]]; then
  test "${expected_tag%%-*}" = "v$version"
fi
vendor="$PWD/.work/linux"
speech=sherpa-onnx-v2.0.4-linux-x64-shared-lib
model=sherpa-onnx-x-asr-480ms-streaming-zipformer-transducer-zh-en-int8-2026-06-05
mkdir -p "$vendor" dist
function dependency() {
  local repo=$1 tag=$2 file=$3 sha=$4
  if [[ $mode == fetch ]] && ! echo "$sha  $vendor/$file" | sha256sum -c --status; then
    gh release download "$tag" --repo "$repo" --pattern "$file" --dir "$vendor" --clobber
  fi
  echo "$sha  $vendor/$file" | sha256sum -c -
}
mode=${1:?fetch or build}
[[ $mode == fetch || $mode == build ]]
dependency k2-fsa/sherpa-onnx v2.0.4 "$speech.tar.bz2" aa6c181dc00285bb56ad0c9d7dcce77e536d44e265f96cb87da29cc8761ab242
dependency k2-fsa/sherpa-onnx asr-models "$model.tar.bz2" 14919f03b74d9001fc8f2689c2ab1ea42c436db269e8c809144492f41612bfff
dependency dcc-mcp/dcc-mcp-cli v0.23.4 dccmcp-linux-x86_64 f87896a40bc60987238e18549a56c0422cf2cfabe2c0e5ae07c82829b903dc1e
if [[ $mode == fetch ]]; then exit 0; fi
test "$(git -C .work/cua-source rev-parse HEAD)" = 00e77920c9673b92c2eab593cbc46f0ae82f8e13
test "$(git -C .work/cuemesh-source rev-parse HEAD)" = fd3a3ee3121f7aba6e696f540ba7f0beeccfeeaf
for source in .work/cua-source .work/cuemesh-source; do
  test -z "$(git -C "$source" status --porcelain --untracked-files=no)"
done
export SHERPA_ONNX_ARCHIVE_DIR="$vendor"
export SHERPA_ONNX_LIB_DIR="$vendor/$speech/lib"
export DCC_BUDDY_DISABLE_MICROPHONE=1
tar -xjf "$vendor/$speech.tar.bz2" -C "$vendor"
tar -xjf "$vendor/$model.tar.bz2" -C "$vendor"
npm ci --prefix hud/web --no-fund --no-audit
npm run build --prefix hud/web
npm test --prefix hud/web
node --check hud/assets/buddy.js
cargo +stable fmt --manifest-path hud/Cargo.toml -- --check
cargo +stable check --locked --manifest-path hud/Cargo.toml
cargo +stable build --locked --release --manifest-path .work/cua-source/Cargo.toml -p dcc-cua-cli -p dcc-cua-sdk
cargo +stable build --locked --release --manifest-path .work/cuemesh-source/Cargo.toml --bin cuemesh
name="dcc-buddy-voice-$version-linux-x64"
tmp=$(mktemp -d "$vendor/build.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
bin="$tmp/$name"
mkdir -p "$bin"/{model,cua,notices,lib}
cp .work/cua-source/target/release/{dcc-cua,libdcc_cua_sdk.so} "$bin/cua/"
cp .work/cuemesh-source/target/release/cuemesh "$bin/"
install -m 755 "$vendor/dccmcp-linux-x86_64" "$bin/dccmcp"
cp "$vendor/$model"/{tokens.txt,encoder.int8.onnx,decoder.onnx,joiner.int8.onnx} "$bin/model/"
cp -L "$SHERPA_ONNX_LIB_DIR/"*.so* "$bin/lib/"
for library in "$bin"/lib/*.so; do
  patchelf --set-rpath '$ORIGIN' "$library"
  soname=$(patchelf --print-soname "$library")
  if [[ -n $soname && ! -e $bin/lib/$soname ]]; then
    [[ $soname =~ ^lib[A-Za-z0-9_.-]+$ ]]
    ln -s "$(basename "$library")" "$bin/lib/$soname"
  fi
done
cp notices/*.txt hud/assets/selector.js.LEGAL.txt "$bin/notices/"
cp README.md LICENSE "$bin/"
function file_hash() { sha256sum "$1" | cut -d' ' -f1; }
export DCC_BUDDY_CUA_SHA256 DCC_BUDDY_CUA_SDK_SHA256 DCC_BUDDY_CUEMESH_SHA256 DCC_BUDDY_MCP_SHA256
DCC_BUDDY_CUA_SHA256=$(file_hash "$bin/cua/dcc-cua")
DCC_BUDDY_CUA_SDK_SHA256=$(file_hash "$bin/cua/libdcc_cua_sdk.so")
DCC_BUDDY_CUEMESH_SHA256=$(file_hash "$bin/cuemesh")
DCC_BUDDY_MCP_SHA256=$(file_hash "$bin/dccmcp")
cargo +stable clippy --locked --manifest-path hud/Cargo.toml --all-targets -- -D warnings
LD_LIBRARY_PATH="$bin/lib" cargo +stable test --locked --manifest-path hud/Cargo.toml
cargo +stable build --release --locked --manifest-path hud/Cargo.toml
cargo +stable build --release --locked
cp hud/target/release/dcc-buddy-voice target/release/dcc-buddy-cli "$bin/"
(cd "$bin" && sha256sum cua/* dccmcp cuemesh lib/*.so model/* > notices/native-components.sha256)
tar -czf "dist/$name.tar.gz" -C "$tmp" "$name"
mkdir "$tmp/unpack"
tar -xzf "dist/$name.tar.gz" -C "$tmp/unpack"
(
  cd "$tmp/unpack/$name"
  unset LD_LIBRARY_PATH
  sha256sum -c notices/native-components.sha256
  for item in dcc-buddy-voice dcc-buddy-cli cua/dcc-cua cua/libdcc_cua_sdk.so cuemesh dccmcp; do
    file "$item" | grep -F 'x86-64'
    if ldd "$item" | grep 'not found'; then exit 1; fi
  done
  ./dcc-buddy-voice --check-bundle
  ./dcc-buddy-cli --version | grep -F "$version"
  ./cua/dcc-cua --version
  ./cua/dcc-cua manifest | python3 -c 'import sys,json; m=json.load(sys.stdin)["runtime"]["exact_window_pixels"]; assert m["whole_desktop_fallback"] is False and "key_sequence" in m["input_actions"]'
  ./cuemesh --version
  ./dccmcp --version
)
(cd dist && sha256sum "$name.tar.gz" > SHA256SUMS-linux-x64)

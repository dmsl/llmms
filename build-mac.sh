#!/bin/sh
# Builds the LLM-MS+ node and the ChatUCY app on a Mac with Apple Silicon (M1 or newer).
# From the unpacked folder, in Terminal:
#     sh build-mac.sh
# It needs Apple's command line tools (xcode-select --install) and Rust (https://rustup.rs).
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
N="$ROOT/node"
OUT="$ROOT/dist"

[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || { echo "This is for Apple Silicon Macs only."; exit 1; }
xcode-select -p >/dev/null 2>&1 || { echo "First run: xcode-select --install"; exit 1; }
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
command -v cargo >/dev/null || { echo "First install Rust: https://rustup.rs"; exit 1; }

# 1. The engine, as published for Skippy v0.80.0 (the same version as on Linux and Windows).
ARCHIVE="$ROOT/engine.tar.gz"
URL=https://github.com/Mesh-LLM/mesh-llm/releases/download/v0.80.0/meshllm-native-runtime-darwin-aarch64-metal.tar.gz
SHA=4b4be10c3fb667dafb40cae33989afe368dbeeb74ec4cc54d262a32ce4d94012
[ -f "$ARCHIVE" ] || curl -fL -o "$ARCHIVE" "$URL"
[ "$(shasum -a 256 "$ARCHIVE" | cut -d' ' -f1)" = "$SHA" ] || { echo "The engine download has the wrong checksum: delete $ARCHIVE"; exit 1; }
mkdir -p "$ROOT/engine" "$OUT/lib" "$OUT/select"
tar -xzf "$ARCHIVE" -C "$ROOT/engine"
cp "$ROOT"/engine/*/lib/*.dylib "$OUT/lib/"

# 2. Select's bridge to the engine, and its data.
cc -O2 -dynamiclib -I"$N/embed/llama.cpp/include" -I"$N/embed/llama.cpp/ggml/include" "$N/rust/node/select/embed.c" \
    -o "$OUT/select/libllmms_embed.dylib" -L"$OUT/lib" -lllama -lggml -lggml-base -Wl,-rpath,@loader_path/../lib
cp "$N/select/select.bin" "$N/select/minilm.gguf" "$OUT/select/"

# 3. The node (command line) and the app.
export CARGO_TARGET_DIR="$ROOT/target"
(cd "$N/rust/node" && cargo build --release)
(cd "$ROOT/desktop/src-tauri" && cargo build --release --features tauri/custom-protocol)

# 4. A folder that runs.
cp "$CARGO_TARGET_DIR/release/llmms-node" "$CARGO_TARGET_DIR/release/chatucy-desktop" "$OUT/"
[ -f "$ROOT/bootstrap.txt" ] && cp "$ROOT/bootstrap.txt" "$OUT/"
cat > "$OUT/llmms" <<'SH'
#!/bin/sh
# The command-line node with the engine that came with it:  ./llmms serve ...
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
LLMMS_ENGINE="$HERE/lib" exec "$HERE/llmms-node" "$@"
SH
chmod +x "$OUT/llmms"
printf '\nDone. Start %s (the app) or %s (the command line).\n' "$OUT/chatucy-desktop" "$OUT/llmms"

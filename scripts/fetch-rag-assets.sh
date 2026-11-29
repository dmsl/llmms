#!/bin/bash
# Downloads the files browser search needs. They are served by this site, so the
# page never contacts another host. Too large for git, so run this once per copy.
#
# Transformers.js 4.3.1 and ONNX Runtime (Apache-2.0, MIT)
# multilingual-e5-small by intfloat, ONNX build by Xenova (MIT)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VENDOR="$ROOT/desktop/frontend/vendor"
NPM="https://cdn.jsdelivr.net/npm"
ORT="onnxruntime-web@1.31.0-dev.20260914-8d85527a0/dist"
MODEL="Xenova/multilingual-e5-small"
REVISION="761b726dd34fb83930e26aab4e9ac3899aa1fa78"
HF="https://huggingface.co/$MODEL/resolve/$REVISION"
CHECKSUMS="$ROOT/scripts/rag-assets.sha256"

get() {  # url, path under vendor/
    local target="$VENDOR/$2"
    [ -s "$target" ] && return 0
    mkdir -p "$(dirname "$target")"
    echo "Downloading $2"
    curl -sSfL --retry 3 -o "$target.part" "$1"
    mv "$target.part" "$target"
}

get "$NPM/@huggingface/transformers@4.3.1/dist/transformers.min.js" transformers/transformers.min.js
get "$NPM/$ORT/ort-wasm-simd-threaded.asyncify.mjs" transformers/ort-wasm-simd-threaded.asyncify.mjs
get "$NPM/$ORT/ort-wasm-simd-threaded.asyncify.wasm" transformers/ort-wasm-simd-threaded.asyncify.wasm
# model_quantized runs on the processor, model_fp16 on a graphics card.
for file in config.json tokenizer.json tokenizer_config.json special_tokens_map.json onnx/model_quantized.onnx onnx/model_fp16.onnx; do
    get "$HF/$file" "models/$MODEL/$file"
done

# The first run records checksums; later runs and other machines must match them.
cd "$VENDOR"
if [ -f "$CHECKSUMS" ]; then
    sha256sum --quiet -c "$CHECKSUMS"
else
    find transformers models -type f | sort | xargs sha256sum > "$CHECKSUMS"
fi
echo "Browser search files are ready."

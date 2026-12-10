#!/bin/sh
. /data/ade3-cache/llmms-node/rust/node/env.sh
cd $D/rust/node && $D/tools/bin/micromamba run -p $D/tools/env cargo build --release > $D/build/node.log 2>&1 || { grep -A12 '^error' $D/build/node.log; exit 1; }
# The bridge for per-token vectors, against the same engine libraries the node loads.
$D/tools/bin/micromamba run -p $D/tools/env sh -c "\${CC:-cc} -O2 -shared -fPIC -I$D/embed/llama.cpp/include -I$D/embed/llama.cpp/ggml/include $D/rust/node/select/embed.c -L$L -lllama -lggml -lggml-base -Wl,-rpath,'\$ORIGIN/../lib' -Wl,--allow-shlib-undefined -o $D/select/libllmms_embed.so" || exit 1

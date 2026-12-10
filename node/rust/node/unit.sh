#!/bin/sh
# Rust unit tests (the matching of repositories to ModelDB names).
. /data/ade3-cache/llmms-node/rust/node/env.sh
cd $D/rust/node && exec $D/tools/bin/micromamba run -p $D/tools/env cargo test --release --lib

D=/data/ade3-cache/llmms-node
export MAMBA_ROOT_PREFIX=$D/tools/mamba HOME=$D/home CARGO_HOME=$D/tools/cargo CARGO_TARGET_DIR=$D/build/target-node TMPDIR=$D/build/tmp RUSTC_WRAPPER= CARGO_BUILD_RUSTC_WRAPPER=
L=$D/vendor/runtime/meshllm-native-runtime-linux-x86_64-cpu/lib
export LLMMS_ENGINE=$L LD_LIBRARY_PATH=$L:$D/vendor/syslib/usr/lib/x86_64-linux-gnu

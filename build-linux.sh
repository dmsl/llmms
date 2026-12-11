#!/bin/sh
# Builds the node from the sources in this folder and runs it as a systemd service FROM this
# folder. Run it as a normal user; it asks for sudo only where needed.
#     sh build-linux.sh [options]
# Nothing is opened to the internet: both ports listen on 127.0.0.1 only, and Apache forwards
# to them from its own port 443.
#   --host NAME       the web server's name (default chatucy.cs.ucy.ac.cy)
#   --port N          internal port for other devices (default 4001)
#   --api-port N      internal port of the API for the web page (default 18090)
#   --engine URL      offer the models of Ollama or vLLM (default http://127.0.0.1:11434; "none")
#   --memory-mb N     also serve model files from ./models, N MB of them (default 0)
#   --trust-names     believe other devices' names for their Ollama/vLLM models
#   --no-peer-tools   take tool calls only from devices named with --tool-peer. By default any
#                     device's are taken, and a web visitor's browser runs them.
#   --tool-peer ID    with --no-peer-tools: take them from this device (its peer ID); repeatable
#   --apache          also add the Apache forwarding (shows the change and asks first)
#   --build-only      no service
# Installs what is missing (gcc, curl through apt; Rust through rustup). x86-64, Ubuntu 24.04 or
# newer. ROOT=/some/folder only writes the service file there, to look at it.
set -e
H=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
N=$H/node
OUT=$H/dist/llmms-node
CC=${CC:-cc}
usage() { sed -n '2,/^set -e/p' "$0" | grep '^#' >&2; exit 2; }
HOST=chatucy.cs.ucy.ac.cy PORT=4001 API=18090 ENGINE=http://127.0.0.1:11434 MEMORY=0 TRUST= APACHE= ONLY=
while [ $# -gt 0 ]; do
    case "$1" in
        --trust-names) TRUST="$TRUST --trust-names"; shift; continue ;;
        --apache) APACHE=1; shift; continue ;;
        --no-peer-tools) TRUST="$TRUST --no-peer-tools"; shift; continue ;;
        --build-only) ONLY=1; shift; continue ;;
    esac
    [ $# -ge 2 ] || usage
    case "$2" in ""|*[!A-Za-z0-9:/._-]*) usage ;; esac
    case "$1" in
        --host) HOST=$2 ;;
        --port) PORT=$2 ;;
        --api-port) API=$2 ;;
        --engine) ENGINE=$2 ;;
        --memory-mb) MEMORY=$2 ;;
        --tool-peer) TRUST="$TRUST --tool-peer $2" ;;
        *) usage ;;
    esac
    shift 2
done
case "$HOST" in *[!A-Za-z0-9.-]*) usage ;; esac
for n in "$PORT" "$API" "$MEMORY"; do case "$n" in *[!0-9]*) usage ;; esac; done
case "$H" in *[!A-Za-z0-9/._-]*) echo "put this folder at a path without spaces or special characters" >&2; exit 1 ;; esac
[ "$(id -u)" != 0 ] || { echo "run as a normal user, not with sudo" >&2; exit 1; }

# 0. What is missing.
missing=
command -v "$CC" > /dev/null || missing="build-essential"
for tool in curl tar; do command -v $tool > /dev/null || missing="$missing $tool"; done
if [ -n "$missing" ]; then
    echo "installing: $missing"
    sudo apt-get update && sudo apt-get install -y $missing
fi
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
# The sources need Rust 1.88 or newer.
recent() { command -v cargo > /dev/null && [ "$(cargo --version | sed 's/^cargo 1\.\([0-9]*\).*/\1/')" -ge 88 ] 2> /dev/null; }
if ! recent; then
    echo "installing Rust for this user (rustup)"
    if command -v rustup > /dev/null; then rustup update stable && rustup default stable
    else curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal; . "$HOME/.cargo/env"; fi
    recent || { echo "Rust is still older than 1.88: remove the system's cargo package or update it" >&2; exit 1; }
fi

# 1. The engine (llama.cpp with Skippy's changes). The ready-made one needs a processor with
# AVX2, FMA, BMI2 and F16C; many virtual machines hide them. Then it is built here without them
# (much slower; PLAIN_ENGINE=1 forces it).
for feature in avx2 fma bmi2 f16c; do
    grep -qw "$feature" /proc/cpuinfo || PLAIN_ENGINE=1
done
if [ -z "$PLAIN_ENGINE" ]; then
    URL=https://github.com/Mesh-LLM/mesh-llm/releases/download/v0.80.0/meshllm-native-runtime-linux-x86_64-cpu.tar.gz
    SHA=bc7987f3f11c441c00d8e37a5b0372a45042e6a291bb2ecc4a0879b814fc7dd8
    if [ ! -f "$H/engine/done" ]; then
        [ -f "$H/engine.tar.gz" ] || curl -fL -o "$H/engine.tar.gz" "$URL"
        echo "$SHA  $H/engine.tar.gz" | sha256sum -c - > /dev/null || { echo "wrong engine checksum" >&2; exit 1; }
        mkdir -p "$H/engine"
        tar -xzf "$H/engine.tar.gz" -C "$H/engine"
        touch "$H/engine/done"
    fi
    LIB=$(dirname "$(find "$H/engine" -name libllama.so | head -1)")
    [ -f "$LIB/libllama.so" ] || { echo "libllama.so is not in the engine download" >&2; exit 1; }
else
    echo "this processor lacks features of the ready-made engine: building a plain one"
    missing=
    { command -v g++ > /dev/null && command -v make > /dev/null; } || missing="build-essential"
    for tool in cmake git; do command -v $tool > /dev/null || missing="$missing $tool"; done
    if [ -n "$missing" ]; then
        echo "installing: $missing"
        sudo apt-get update && sudo apt-get install -y $missing
    fi
    PATCHES=$N/src/mesh-llm/skippy/llama_cpp/patches
    PIN=$(grep -oE '^[0-9a-f]{40}' "$N/src/mesh-llm/skippy/llama_cpp/upstream.txt" | head -1)
    SOURCE=$H/engine-source
    LIB=$SOURCE/build/bin
    if [ ! -f "$H/engine-source/done" ]; then
        rm -rf "$SOURCE"
        mkdir -p "$SOURCE"
        curl -fL -o "$H/llama.cpp.tar.gz" "https://github.com/ggml-org/llama.cpp/archive/$PIN.tar.gz"
        tar -xzf "$H/llama.cpp.tar.gz" -C "$SOURCE" --strip-components=1
        # A repository of its own, so that the patches apply here whatever folder this is in.
        # Skippy's order: the numbered patches, then those listed by the two "series" files.
        (cd "$SOURCE" && git init -q &&
            { ls "$PATCHES"/*.patch
              for set in model_support generated; do tr -d '\r' < "$PATCHES/$set/series" | sed "s#^#$PATCHES/$set/#"; done; } |
            while read -r p; do git apply --whitespace=nowarn "$p" || { echo "patch failed: $p" >&2; exit 1; }; done)
        cmake -S "$SOURCE" -B "$SOURCE/build" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=ON \
            -DGGML_NATIVE=OFF -DGGML_SSE42=OFF -DGGML_AVX=OFF -DGGML_AVX2=OFF -DGGML_BMI2=OFF -DGGML_FMA=OFF -DGGML_F16C=OFF \
            -DLLAMA_OPENSSL=OFF -DLLAMA_CURL=OFF -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_BUILD_SERVER=OFF -DLLAMA_BUILD_TESTS=OFF \
            -DLLAMA_STAGE_BUILD_TESTS=OFF -DLLAMA_BUILD_COMMON=ON -DLLAMA_BUILD_TOOLS=ON -DMTMD_VIDEO=OFF -DGGML_CCACHE=OFF
        cmake --build "$SOURCE/build" --parallel "${JOBS:-$(nproc)}" --target llama llama-common mtmd
        touch "$SOURCE/done"
    fi
    [ -f "$LIB/libllama.so" ] || { echo "the engine did not build" >&2; exit 1; }
fi

# 2. The node.
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$H/target}
(cd "$N/rust/node" && cargo build --release)

# 3. A folder that runs.
rm -rf "$OUT"
mkdir -p "$OUT/bin" "$OUT/lib" "$OUT/select" "$OUT/licenses"
cp "$CARGO_TARGET_DIR/release/llmms-node" "$OUT/bin/"
cp -a "$LIB"/*.so* "$OUT/lib/"
cp "$N/select/select.bin" "$N/select/minilm.gguf" "$OUT/select/"
$CC -O2 -shared -fPIC -I"$N/embed/llama.cpp/include" -I"$N/embed/llama.cpp/ggml/include" "$N/rust/node/select/embed.c" \
    -o "$OUT/select/libllmms_embed.so" -L"$OUT/lib" -lllama -lggml -lggml-base \
    -Wl,-rpath,'$ORIGIN/../lib' -Wl,--allow-shlib-undefined
cp "$N/src/mesh-llm/LICENSE" "$OUT/licenses/mesh-llm-skippy.txt"
cp "$N/embed/llama.cpp/LICENSE" "$OUT/licenses/llama.cpp.txt"
cp "$N/rust/node/meeting-point.sh" "$N/rust/node/engine-names.json" "$OUT/"
cat > "$OUT/llmms" <<'SH'
#!/bin/sh
# Runs the node with the engine that came with it.
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
LLMMS_ENGINE="$HERE/lib" LD_LIBRARY_PATH="$HERE/lib" exec "$HERE/bin/llmms-node" "$@"
SH
chmod +x "$OUT/llmms" "$OUT/meeting-point.sh"
echo "Built: $OUT"
[ -z "$ONLY" ] || exit 0

# 4. The service, running from this folder.
mkdir -p "$H/state" "$H/models"
# How others reach us: a secure WebSocket on the web server's port, under /llmms-p2p.
ADVERTISE="/dns4/$HOST/tcp/443/x-parity-wss/%2Fllmms-p2p"
OPTIONS="--public --relay-server --identity $H/state/node.id --listen /ip4/127.0.0.1/tcp/$PORT/ws --advertise $ADVERTISE --memory-mb $MEMORY --select $OUT/select --api 127.0.0.1:$API $TRUST"
[ "$MEMORY" -eq 0 ] || OPTIONS="$OPTIONS --models $H/models --upload-kbps 4096"
if [ "$ENGINE" != none ]; then
    # Kept outside dist, so that your changes survive a rebuild.
    [ -f "$H/engine-names.json" ] || cp "$OUT/engine-names.json" "$H/engine-names.json"
    OPTIONS="$OPTIONS --engine $ENGINE --engine-names $H/engine-names.json"
fi
cat > "$H/state/llmms-meet.service" <<UNIT
[Unit]
Description=LLM-MS node (runs from $H)
After=network-online.target
Wants=network-online.target

[Service]
User=$(id -un)
Environment=LLMMS_ENGINE=$OUT/lib LD_LIBRARY_PATH=$OUT/lib
ExecStart=$OUT/bin/llmms-node serve $(printf %s "$OPTIONS" | sed 's/%/%%/g')
Restart=always
RestartSec=5
NoNewPrivileges=yes
ProtectSystem=full
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
UNIT
if [ -n "$ROOT" ]; then
    mkdir -p "$ROOT/etc/systemd/system"
    cp "$H/state/llmms-meet.service" "$ROOT/etc/systemd/system/"
    echo "service file written under $ROOT"
    exit 0
fi
sudo install -m 0644 "$H/state/llmms-meet.service" /etc/systemd/system/llmms-meet.service
sudo systemctl daemon-reload
sudo systemctl enable llmms-meet
sudo systemctl restart llmms-meet
sleep 4
if ! systemctl is-active --quiet llmms-meet; then
    echo "the service did not stay up:" >&2
    sudo journalctl -u llmms-meet -n 20 --no-pager >&2
    exit 1
fi
echo "Service llmms-meet is running."
curl -s --max-time 20 "http://127.0.0.1:$API/v1/models"; echo
[ -z "$APACHE" ] || sudo sh "$H/apache.sh" "$API" "$PORT"
echo
echo "Other devices join with this one line (also saved in bootstrap.txt):"
sudo journalctl -u llmms-meet --no-pager | sed -n 's/.*LISTENING //p' | tail -1 | tee "$H/bootstrap.txt"

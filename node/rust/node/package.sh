#!/bin/sh
# One folder that runs on another Linux x86-64 machine: node, engine, Select data.
set -e
. /data/ade3-cache/llmms-node/rust/node/env.sh
SRC=$D/src/mesh-llm
sh $D/rust/node/build.sh
OUT=$D/dist/llmms-node
rm -rf "$OUT" "$OUT.tar.gz"
mkdir -p "$OUT/bin" "$OUT/lib" "$OUT/select" "$OUT/licenses" "$OUT/models"
cp "$CARGO_TARGET_DIR/release/llmms-node" "$OUT/bin/"
# The build compiler writes its own library folder into the program; take it out.
$D/tools/env/bin/patchelf --remove-rpath "$OUT/bin/llmms-node"
cp -a $L/*.so* "$OUT/lib/"
cp -L $D/vendor/syslib/usr/lib/x86_64-linux-gnu/libgomp.so.1 "$OUT/lib/"
cp $D/select/select.bin $D/select/minilm.gguf $D/select/libllmms_embed.so "$OUT/select/"
$D/tools/env/bin/patchelf --set-rpath '$ORIGIN/../lib' "$OUT/select/libllmms_embed.so"
cp $SRC/LICENSE "$OUT/licenses/mesh-llm-skippy.txt"
cp $D/embed/llama.cpp/LICENSE "$OUT/licenses/llama.cpp.txt"
cp $D/rust/node/meeting-point.sh $D/rust/node/engine-names.json "$OUT/"
chmod +x "$OUT/meeting-point.sh"
# Our public nodes, one address per line: the app joins through them.
if [ -f $D/bootstrap.txt ]; then cp $D/bootstrap.txt "$OUT/"; fi
cat > "$OUT/llmms" <<'SH'
#!/bin/sh
# Runs the node with the libraries that came with it.
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
LLMMS_ENGINE="$HERE/lib" LD_LIBRARY_PATH="$HERE/lib" exec "$HERE/bin/llmms-node" "$@"
SH
chmod +x "$OUT/llmms"
# The app (a window with the node inside), if its libraries are there to build it.
sh $D/rust/app/build.sh
cp "$D/build/target-app/release/llmms-app" "$OUT/bin/"
cat > "$OUT/llmms-app" <<'SH'
#!/bin/sh
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
LLMMS_ENGINE="$HERE/lib" LD_LIBRARY_PATH="$HERE/lib" exec "$HERE/bin/llmms-app" "$@"
SH
chmod +x "$OUT/llmms-app"
cat > "$OUT/README.txt" <<'TXT'
LLM-MS+ node, Linux x86-64, CPU only. Needs Ubuntu 24.04 or newer, Debian 13, or similar (only tried on Ubuntu 26.04).

THE APP (a window; the app is itself a node)
Needs a desktop and the web view library:  sudo apt install libwebkit2gtk-4.1-0
    ./llmms-app
The first time it explains what joining means; one button then joins the global network.
No meeting point is set up yet, so devices find each other only on the same local network, or
through a meeting point you run yourself (below) and enter under Settings on every device.
A private network with an invite code is also under Settings.
Models: search Hugging Face, download, and switch sharing on or off per model. Searching and
downloading contacts huggingface.co. Downloads are checked against the published checksum.
Devices help each other with a model only if they have exactly the same file.
In the global network, Automatic believes another device's model only if Hugging Face lists
that exact file in the repository it names (this does not prove what the device computes).
Under "On the network" a model can be copied from the devices that have it, in pieces from
several at once. A file that Hugging Face does not list asks for your confirmation first.

A PUBLIC NODE (a server with a public address that is always on)
The same program as everywhere; the others join the network through it and hidden devices are
reached through it. As a service that starts with the machine (Linux with systemd):
    sudo ./meeting-point.sh PUBLIC_IP                       # only helps devices find each other
    sudo ./meeting-point.sh PUBLIC_IP --memory-mb 4000      # also serves models
    ... --api-port 8080   adds the local API (this machine only; no password, no limits)
Open the port for TCP and UDP. The two lines it prints at the end go into a file bootstrap.txt next to this README on every device.
By hand instead:
    ./llmms serve --public --relay-server --memory-mb 0 --identity meet.id \\
        --listen /ip4/0.0.0.0/tcp/4001 --advertise /ip4/PUBLIC_IP/tcp/4001
It prints:  LISTENING /ip4/PUBLIC_IP/tcp/4001/p2p/<peer id>    <- this line's address is what
devices enter. Open TCP port 4001. Traffic of devices behind routers may pass through it.

THE COMMAND LINE
Put GGUF model files in models/. For Select to consider one, add next to it a file
<name>.model.json with {"catalog_id": "<its name in ModelDB>"}.

On the first machine:
    ./llmms keygen net.key                  # copy net.key to every machine, keep it secret
    ./llmms calibrate --models models       # reference speeds; copy the *.rust-costs.json too
    ./llmms serve --models models --memory-mb 4000 --network-key net.key --select select \
        --identity node.id --listen /ip4/0.0.0.0/tcp/4001 --advertise /ip4/FIRST_IP/tcp/4001
It prints:  LISTENING /ip4/FIRST_IP/tcp/4001/p2p/<peer id>

On the others, the same with their own IP and --join <that line's address>.

Ask, from any machine that has net.key:
    ./llmms ctl --network-key net.key <ADDRESS> ask auto "What is 17 times 23?" 60
    ./llmms ctl --network-key net.key <ADDRESS> status
status lists each file's SHA-256; "serve ... --models DIR --fetch <SHA256>" copies it from others.

From programs on the same machine (add --api 127.0.0.1:8080 to serve; no password, local only):
    curl http://127.0.0.1:8080/v1/chat/completions -H 'Content-Type: application/json' \
         -d '{"messages": [{"role": "user", "content": "What is 17 times 23?"}], "max_tokens": 60}'
    curl http://127.0.0.1:8080/v1/models      # what the network offers
    curl http://127.0.0.1:8080/status         # what this node holds
"model" may be "auto" (default, Select chooses), one name, or names separated by commas.
A node without --models only asks. Other fields:
    "stream": true        words arrive as they are written
    "temperature": 0.8    sampling (default 0: most likely word); also "seed", "top_p", "top_k",
                          "repeat_penalty"
    "guess": 8            check up to 8 guessed words per network trip (default 0, only without
                          sampling). Helps text that repeats itself; may change a word on some models.
If a peer dies mid-answer, another route continues from the words already received. Those words
stay; later ones can differ from what an undisturbed run would have written.

--memory-mb counts model weights and their cache; the process uses about 5-15% more.

Not here: phone, Windows and Mac builds, graphics chips.
Everyone holding net.key is trusted: they can load and unload models and read what they serve.
In the global network (--public) anyone can join: they may ask a node to hold and run layers,
within its memory limit. Connections are encrypted. The first device of a route reads your
question and the answer, the last one the answer; those between get only numbers (which a
determined attacker might still partly reconstruct). Do not send private text.
The licences of Skippy and llama.cpp are in licenses/. Models have their own licences.
TXT
tar -C $D/dist -czf "$OUT.tar.gz" llmms-node
ls -lh "$OUT.tar.gz"

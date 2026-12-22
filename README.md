# ChatUCY and the LLM-MS+ node

Two things can be installed from this repository:

1. **The web site**: the ChatUCY chat pages with a small Python API behind them, on a Linux server.
2. **The node**: a program that joins the Peer2Peer network and shares the models of the device it runs
   on. It comes with the ChatUCY app (a desktop window) on Windows and Mac, and runs on Linux too.

You do not need the web site to run a node, and the other way round.

---

## 1. The web site (Linux server)

You need Ubuntu 22.04 or 24.04, a user with `sudo`, and [Ollama](https://ollama.com) for the models.

**The short way.** One script installs Ollama, a first set of models, the Python packages, the API as a
service and Apache. Read it first, then run it:
```bash
git clone https://github.com/dmsl/llmms.git
cd llmms
less install.sh
bash install.sh
```

**By hand**, if you want to see every step:
```bash
# 1. Ollama, and at least one model
curl -fsSL https://ollama.com/install.sh | sh
ollama pull llama3.2:3b

# 2. The API
cd backend/app
python3 -m venv venv
./venv/bin/pip install -r ../requirements.txt
cd ../..

# 3. The files browser search needs (downloaded once; the pages then load nothing from other sites)
bash scripts/fetch-rag-assets.sh

# 4. Start the API. It listens on 127.0.0.1 only.
cd backend && ./app/venv/bin/uvicorn app.main:app --host 127.0.0.1 --port 62828
```
Then serve the pages with Apache. Nothing needs to be copied: point it at the downloaded folder.
`deploy/apache/chatucy.conf.example` is a complete virtual host. In your copy, change the server name
and the certificate, and replace `/var/www/chatucy` with the full path of `desktop/frontend` in this
download. Then enable it and reload Apache:
```bash
sudo a2enmod ssl rewrite headers proxy proxy_http proxy_wstunnel
sudo cp deploy/apache/chatucy.conf.example /etc/apache2/sites-available/chatucy.conf
sudo nano /etc/apache2/sites-available/chatucy.conf      # server name, certificate, path to desktop/frontend
sudo a2ensite chatucy && sudo apache2ctl configtest && sudo systemctl reload apache2
```

**Windows and Mac:** the web site has only been set up on Linux. To use ChatUCY on Windows or Mac,
install the app (part 2).

---

## 2. The node

A node needs the address of a **meeting point**, the node that new nodes contact first. The person who
runs it gives you one line that starts with `/dns4/` or `/ip4/`. Keep it handy; below it is called
`<the line>`. Put it in a file `bootstrap.txt` in the unpacked folder before you build, and the build
scripts use it.

The first build takes a while (it compiles the node, and downloads the engine and checks it against a
fixed checksum). Leave about 5 GB free.

### Linux (x86-64, Ubuntu 24.04 or newer)

```bash
cd llmms
sh build-linux.sh --build-only
cd dist/llmms-node
./llmms serve --public --memory-mb 0 --select select --identity node.id \
    --join '<the line>' --api 127.0.0.1:8080
curl -s http://127.0.0.1:8080/v1/models
```
`--identity node.id` keeps the node's identity between runs: keep that file. Add
`--engine http://127.0.0.1:11434` to share the models of a local Ollama.

Options of `build-linux.sh` (`sh build-linux.sh` without `--build-only` also installs a service):
```
--engine URL|none   share the models of Ollama or vLLM (default: local Ollama)
--memory-mb N       also serve model files from ./models, N MB of them
--trust-names       believe the names other nodes give their Ollama models
--no-peer-tools     take tool calls only from nodes named with --tool-peer ID
--build-only        build, do not install a service
```

### Windows 10 and 11

Unpack the folder to a short path such as `C:\llmms`, then in a normal PowerShell:
```powershell
cd C:\llmms
powershell -ExecutionPolicy Bypass -File build-windows.ps1
```
Typing `build-windows.ps1` alone does not work: PowerShell does not run files from the current folder.

The script installs what is missing with `winget`: Rust and the Visual Studio C++ build tools (several
GB; Windows asks for permission). The app needs WebView2, which Windows 11 already has. When it ends,
start the app with `dist\ChatUCY.cmd` or the command line node with `dist\llmms.cmd serve ...`.
Without a `bootstrap.txt`, paste the line in the app under Peer2Peer settings, Public nodes.
If it stops, keep the last 30 lines of its output.

### Mac (Apple Silicon: M1 or newer)

Intel Macs are not supported. In Terminal:
```bash
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh     # then close and reopen Terminal
cd ~/Downloads && unzip llmms.zip && cd llmms
sh build-mac.sh
```
The output is in `dist`. If the script stops, it prints one line saying what is missing.

### Running a meeting point (Linux)

Only if you want to be the one others join. Build with the web server's name, which writes the line for
others into `bootstrap.txt`:
```bash
sh build-linux.sh --host your.server.name --apache
```
`--apache` shows the one new Apache file it adds and asks before it does. Nothing is opened to the
internet: the node listens on 127.0.0.1 only, and Apache forwards to it from port 443. A device behind
a home router therefore talks through the meeting point, not directly to other devices.

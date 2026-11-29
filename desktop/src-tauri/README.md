# ChatUCY desktop app (Tauri)

The website's frontend plus an agent that can work in a folder on your computer.
The tools are in `../agent-tools` (`cargo test` there needs no system libraries).

- Reading, listing and searching stay inside the folder you open.
- Writing, editing and running commands ask first, in a native window.
- A command you allow runs as you and is **not** confined to the folder.

## How the agent works

Our own code; the design was compared with the open-source agents
[pi](https://github.com/earendil-works/pi) (MIT) and
[Codex](https://github.com/openai/codex) (Apache-2.0). It reports bad calls back
to the model, refuses calls from a cut-off reply, keeps the start and end of long
output, drops old output to stay in the context, sends earlier calls and results back as
real tool messages (a text summary of them made small models fake calls),
and reads `AGENTS.md` or `CLAUDE.md` from the project.

Unlike Codex it has **no sandbox**: approval is the only guard for commands.

## Build

First fetch the document search models: `scripts/fetch-rag-assets.sh`.
Then install Rust (https://rustup.rs) and `cargo install tauri-cli --locked`.

Linux (Debian/Ubuntu):

    sudo apt install libwebkit2gtk-4.1-dev build-essential libxdo-dev libssl-dev \
        libayatana-appindicator3-dev librsvg2-dev
    cd desktop/src-tauri && cargo tauri build

Windows: install the Microsoft C++ Build Tools, then in `desktop\src-tauri`:
`cargo tauri build`

## Not done yet

- The shell has not been compiled yet.
- Windows: Ollama refuses the app's origin (`http://tauri.localhost`, 403), so
  requests need to go through Rust there.
- No automatic updates or code signing.
- No streaming or visible intermediate messages while the agent works.
- No sandbox, no "always allow" for safe commands, no background commands.

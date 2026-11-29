# ChatUCY desktop app (Tauri)

The website's frontend plus an agent that can work in a folder on your computer.
The tools are in `../agent-tools` (`cargo test` there needs no system libraries).

- Reading, listing and searching stay inside the folder you open.
- Writing, editing and running commands ask first, in a native window.
- A command you allow runs as you and is **not** confined to the folder.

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

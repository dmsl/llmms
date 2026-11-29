# ChatUCY desktop app (Tauri)

The website's frontend plus an agent that can work in a folder on your computer.
The tools are in `../agent-tools` (`cargo test` there needs no system libraries).

| Action | Asked first? |
|---|---|
| Read, list, search in the folder | No |
| `pwd`, `ls`, `git status`, `git log` (exact options, no shell) | No |
| Write or edit a file | Yes, or "Allow all edits" until the folder is closed |
| Write inside `.git` | Always |
| Any other command | Yes, or "Always this command" (that exact text) |

The question is a native window, which the page cannot click. A command you allow
runs as you and is **not** confined to the folder. After "Allow all edits", a
changed script runs the next time you allow a command that uses it.

## How the agent works

Our own code; the design was compared with the open-source agents
[pi](https://github.com/earendil-works/pi) (MIT) and
[Codex](https://github.com/openai/codex) (Apache-2.0). It reports bad calls back
to the model, refuses calls from a cut-off reply, keeps the start and end of long
output, drops old output to stay in the context, sends earlier calls and results back as
real tool messages (a text summary of them made small models fake calls),
and reads `AGENTS.md` or `CLAUDE.md` from the project.

Unlike Codex it has **no sandbox**: these rules are the only guard.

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
- No sandbox, no background commands. On Windows `ls` runs unasked only if an `ls.exe` is installed.

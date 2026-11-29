//! The tools an agent may use on the user's computer.
//!
//! The file tools are kept inside the folder the user picked. Commands cannot be
//! confined that way. `approval` says what the user must be asked first; the app
//! does the asking. Nothing is sandboxed.

use serde_json::{json, Value};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const MAX_OUTPUT_CHARS: usize = 12_000; // local models have small contexts
const MAX_READ_BYTES: u64 = 5 * 1024 * 1024;
const MAX_LINES: usize = 400;
const MAX_ENTRIES: usize = 200;
const MAX_COMMAND_CHARS: usize = 2_000; // all of it must fit in the approval box
const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_TIMEOUT_SECS: u64 = 600;

/// What the model is told. Kept short on purpose: it is sent with every request.
pub fn definitions() -> Value {
    let shell = if cfg!(windows) { "cmd.exe" } else { "sh" };
    let text = |description: &str| json!({ "type": "string", "description": description });
    let tool = |name: &str, description: String, properties: Value, required: &[&str]| {
        json!({ "name": name, "description": description,
                "parameters": { "type": "object", "properties": properties, "required": required } })
    };
    json!([
        tool("read_file", "Read a text file in the project.".into(),
             json!({ "path": text("Relative path"), "offset": { "type": "integer", "description": "First line, from 1" },
                     "limit": { "type": "integer", "description": "Number of lines" } }), &["path"]),
        tool("list_files", "List a project folder.".into(), json!({ "path": text("Relative path, default .") }), &[]),
        tool("search_files", "Search project files with a regular expression.".into(),
             json!({ "pattern": text("Regular expression"), "path": text("Folder, default .") }), &["pattern"]),
        tool("write_file", "Create or replace a file.".into(),
             json!({ "path": text("Relative path"), "content": text("Whole file content") }), &["path", "content"]),
        tool("edit_file", "Replace one exact, unique piece of text in a file.".into(),
             json!({ "path": text("Relative path"), "old_string": text("Text to replace"), "new_string": text("Replacement") }),
             &["path", "old_string", "new_string"]),
        tool("run_command", format!("Run a {shell} command in the project folder."),
             json!({ "command": text("Command"), "timeout": { "type": "integer", "description": "Seconds" } }), &["command"]),
    ])
}

/// What has to happen before a tool runs.
#[derive(Debug)]
pub enum Approval {
    Free,
    Ask {
        text: String,
        /// The label for "do not ask again", where that is offered at all.
        remember: Option<&'static str>,
    },
}

/// What the user chose not to be asked about, until the folder is closed.
#[derive(Default)]
struct Allowed {
    edits: AtomicBool,
    commands: Mutex<HashSet<String>>,
}

pub struct Workspace {
    root: PathBuf,
    allowed: Allowed,
}

// The only commands that run unasked: they report and change nothing. Options
// are matched exactly. There is no `cat`: it could read files outside the folder.
const LS_OPTIONS: &[&str] = &["-l", "-a", "-la", "-al", "-1"];
const GIT_STATUS_OPTIONS: &[&str] = &["-s", "-b", "-sb", "--short", "--branch", "--porcelain"];
const GIT_LOG_OPTIONS: &[&str] = &["--oneline", "--stat", "--graph", "-1", "-3", "-5", "-10", "-20", "-50"];
// Repository settings that can make git run another program.
const GIT_RISKY: &[&str] = &["filter", "fsmonitor", "pager", "include", "hookspath", "gpg", "textconv", "external", "worktree", "alias"];

/// A command run without a shell and without asking.
enum Simple {
    Folder,
    Program(PathBuf, Vec<String>),
}

fn string<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| format!("Missing argument: {key}"))
}

fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let head: String = text.chars().take(limit).collect();
    format!("{head}\n[... {} more characters]", text.chars().count() - limit)
}

impl Workspace {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, String> {
        let root = dunce::canonicalize(root).map_err(|e| format!("Cannot open the folder: {e}"))?;
        if !root.is_dir() {
            return Err("Not a folder".into());
        }
        Ok(Self { root, allowed: Allowed::default() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The real location of `path`, refused if it is outside the folder,
    /// whether by "..", an absolute path or a symbolic link.
    fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let outside = || format!("'{path}' is outside the project folder");
        let joined = self.root.join(path);
        let mut existing = joined.as_path();
        let mut missing = Vec::new();
        // symlink_metadata, so that a link pointing nowhere counts as existing
        while existing.symlink_metadata().is_err() {
            match (existing.parent(), existing.components().next_back()) {
                (Some(parent), Some(Component::Normal(name))) => {
                    missing.push(name.to_os_string());
                    existing = parent;
                }
                _ => return Err(outside()),
            }
        }
        let mut real = dunce::canonicalize(existing).map_err(|_| outside())?;
        if !real.starts_with(&self.root) {
            return Err(outside());
        }
        real.extend(missing.into_iter().rev());
        Ok(real)
    }

    fn read_text(&self, path: &str) -> Result<String, String> {
        let file = self.resolve(path)?;
        let size = fs::metadata(&file).map_err(|e| format!("{path}: {e}"))?.len();
        if size > MAX_READ_BYTES {
            return Err(format!("{path} is too large ({size} bytes)"));
        }
        let bytes = fs::read(&file).map_err(|e| format!("{path}: {e}"))?;
        String::from_utf8(bytes).map_err(|_| format!("{path} is not a text file"))
    }

    /// Writing inside .git can plant a hook that runs later.
    fn protected(&self, file: &Path) -> bool {
        file.strip_prefix(&self.root).unwrap_or(file).components().any(|part| {
            // Windows ignores case and trailing dots and spaces.
            let name = part.as_os_str().to_string_lossy().to_lowercase();
            matches!(name.trim_end_matches(['.', ' ']), ".git" | "git~1")
        })
    }

    fn git_is_plain(&self) -> bool {
        let Some(git) = self.root.ancestors().map(|dir| dir.join(".git")).find(|git| git.exists()) else {
            return false; // a folder can be a repository without a .git inside
        };
        let Ok(config) = fs::read_to_string(git.join("config")) else { return false };
        let config = config.to_lowercase();
        !GIT_RISKY.iter().any(|word| config.contains(word))
    }

    /// An installed program, never one that came with the project.
    fn installed(&self, name: &str) -> Option<PathBuf> {
        let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .filter_map(|dir| dunce::canonicalize(dir.join(&file)).ok())
            .find(|program| program.is_file() && !program.starts_with(&self.root))
    }

    /// The command as one program call, if it is harmless enough to run unasked.
    fn simple(&self, command: &str) -> Option<Simple> {
        // Anything a shell would treat specially is not simple.
        if !command.chars().all(|c| c.is_ascii_alphanumeric() || " _./-".contains(c)) {
            return None;
        }
        let words: Vec<&str> = command.split_whitespace().collect();
        let known = |options: &[&str], rest: &[&str]| rest.iter().all(|word| options.contains(word));
        let owned = |words: &[&str]| words.iter().map(|word| word.to_string()).collect::<Vec<_>>();
        match words.as_slice() {
            ["pwd"] => Some(Simple::Folder),
            ["ls", rest @ ..] => {
                let fine = rest.iter().all(|word| {
                    LS_OPTIONS.contains(word) || (!word.starts_with('-') && self.resolve(word).is_ok())
                });
                fine.then(|| self.installed("ls")).flatten().map(|ls| Simple::Program(ls, owned(rest)))
            }
            ["git", verb @ ("status" | "log"), rest @ ..] => {
                let options = if *verb == "status" { GIT_STATUS_OPTIONS } else { GIT_LOG_OPTIONS };
                if !known(options, rest) || !self.git_is_plain() {
                    return None;
                }
                // Switch off what could start another program.
                let mut args = owned(&["--no-pager", "-c", "core.fsmonitor=false", "-c", "log.showSignature=false", verb]);
                if *verb == "status" {
                    args.push("--ignore-submodules=all".into());
                }
                args.extend(owned(rest));
                Some(Simple::Program(self.installed("git")?, args))
            }
            _ => None,
        }
    }

    pub fn approval(&self, name: &str, args: &Value) -> Result<Approval, String> {
        match name {
            "read_file" | "list_files" | "search_files" => Ok(Approval::Free),
            "run_command" => {
                let command = string(args, "command")?;
                if self.simple(command).is_some() || self.allowed.commands.lock().unwrap().contains(command) {
                    return Ok(Approval::Free);
                }
                if command.chars().count() > MAX_COMMAND_CHARS {
                    return Err("The command is too long to show for approval".into());
                }
                Ok(Approval::Ask {
                    text: format!("Run this command in {}?\n\n{command}", self.root.display()),
                    remember: Some("Always this command"),
                })
            }
            "write_file" | "edit_file" => {
                let path = string(args, "path")?;
                let file = self.resolve(path)?;
                let protected = self.protected(&file);
                if !protected && self.allowed.edits.load(Ordering::SeqCst) {
                    return Ok(Approval::Free);
                }
                let text = if name == "write_file" {
                    let content = string(args, "content")?;
                    let verb = if file.exists() { "Replace" } else { "Create" };
                    format!("{verb} {path} ({} lines)?\n\n{}", content.lines().count(), shorten(content, 800))
                } else {
                    format!("Edit {path}?\n\nRemove:\n{}\n\nAdd:\n{}",
                            shorten(string(args, "old_string")?, 400), shorten(string(args, "new_string")?, 400))
                };
                Ok(Approval::Ask { text, remember: (!protected).then_some("Allow all edits") })
            }
            _ => Err(format!("Unknown tool: {name}")),
        }
    }

    /// The user chose "do not ask again" for this call.
    pub fn remember(&self, name: &str, args: &Value) {
        match (name, args["command"].as_str()) {
            ("run_command", Some(command)) => {
                self.allowed.commands.lock().unwrap().insert(command.to_string());
            }
            ("write_file" | "edit_file", _) => self.allowed.edits.store(true, Ordering::SeqCst),
            _ => {}
        }
    }

    pub fn run(&self, name: &str, args: &Value) -> Result<String, String> {
        match name {
            "read_file" => self.read_file(args),
            "list_files" => self.list_files(args),
            "search_files" => self.search_files(args),
            "write_file" => self.write_file(args),
            "edit_file" => self.edit_file(args),
            "run_command" => self.run_command(args),
            _ => Err(format!("Unknown tool: {name}")),
        }
    }

    fn read_file(&self, args: &Value) -> Result<String, String> {
        let text = self.read_text(string(args, "path")?)?;
        let lines: Vec<&str> = text.lines().collect();
        let start = (args["offset"].as_u64().unwrap_or(1).max(1) - 1) as usize;
        let limit = (args["limit"].as_u64().unwrap_or(MAX_LINES as u64) as usize).min(MAX_LINES);
        let mut out = String::new();
        let mut shown = 0;
        for line in lines.iter().skip(start).take(limit) {
            if !out.is_empty() && out.len() + line.len() > MAX_OUTPUT_CHARS {
                break;
            }
            out.push_str(&shorten(line, MAX_OUTPUT_CHARS));
            out.push('\n');
            shown += 1;
        }
        if start + shown < lines.len() {
            out.push_str(&format!("[{} of {} lines shown; continue with offset {}]", shown, lines.len(), start + shown + 1));
        }
        Ok(out)
    }

    fn list_files(&self, args: &Value) -> Result<String, String> {
        let path = args["path"].as_str().unwrap_or(".");
        let mut names: Vec<String> = fs::read_dir(self.resolve(path)?)
            .map_err(|e| format!("{path}: {e}"))?
            .filter_map(Result::ok)
            .map(|entry| {
                let slash = if entry.file_type().is_ok_and(|kind| kind.is_dir()) { "/" } else { "" };
                format!("{}{slash}", entry.file_name().to_string_lossy())
            })
            .collect();
        names.sort();
        let total = names.len();
        names.truncate(MAX_ENTRIES);
        if total > MAX_ENTRIES {
            names.push(format!("[{} more]", total - MAX_ENTRIES));
        }
        Ok(if names.is_empty() { "(empty)".into() } else { names.join("\n") })
    }

    /// Skips what .gitignore skips. Symbolic links are not followed.
    fn search_files(&self, args: &Value) -> Result<String, String> {
        let pattern = regex::Regex::new(string(args, "pattern")?).map_err(|e| e.to_string())?;
        let start = self.resolve(args["path"].as_str().unwrap_or("."))?;
        let mut out = String::new();
        for entry in ignore::WalkBuilder::new(start).require_git(false).build().filter_map(Result::ok) {
            let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
            if !is_file || entry.metadata().map_or(true, |data| data.len() > MAX_READ_BYTES) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else { continue };
            let name = entry.path().strip_prefix(&self.root).unwrap_or(entry.path()).display().to_string();
            for (number, line) in text.lines().enumerate().filter(|(_, line)| pattern.is_match(line)) {
                out.push_str(&format!("{name}:{}: {}\n", number + 1, shorten(line.trim(), 200)));
                if out.len() > MAX_OUTPUT_CHARS {
                    out.push_str("[more matches; narrow the search]");
                    return Ok(out);
                }
            }
        }
        Ok(if out.is_empty() { "No matches".into() } else { out })
    }

    fn write_file(&self, args: &Value) -> Result<String, String> {
        let (path, content) = (string(args, "path")?, string(args, "content")?);
        let file = self.resolve(path)?;
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("{path}: {e}"))?;
        }
        fs::write(&file, content).map_err(|e| format!("{path}: {e}"))?;
        Ok(format!("Wrote {path} ({} bytes)", content.len()))
    }

    fn edit_file(&self, args: &Value) -> Result<String, String> {
        let path = string(args, "path")?;
        let (mut old, mut new) = (string(args, "old_string")?.to_string(), string(args, "new_string")?.to_string());
        let text = self.read_text(path)?;
        // Models write \n; keep a Windows file's \r\n endings.
        if text.contains("\r\n") && !old.contains("\r\n") {
            old = old.replace('\n', "\r\n");
            new = new.replace('\n', "\r\n");
        }
        if old.is_empty() {
            return Err("old_string is empty".into());
        }
        if !text.contains(&old) {
            // Models often miss trailing spaces or retype curly quotes.
            if let Some(found) = loose_match(&text, &old)? {
                old = found;
            }
        }
        match text.matches(&old).count() {
            0 => Err(format!("old_string was not found in {path}")),
            1 => {
                fs::write(self.resolve(path)?, text.replacen(&old, &new, 1)).map_err(|e| format!("{path}: {e}"))?;
                Ok(format!("Edited {path}"))
            }
            count => Err(format!("old_string appears {count} times in {path}; include more surrounding text")),
        }
    }

    fn run_command(&self, args: &Value) -> Result<String, String> {
        let command = string(args, "command")?;
        let seconds = args["timeout"].as_u64().unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(1, MAX_TIMEOUT_SECS);
        let mut shell = match self.simple(command) {
            Some(Simple::Folder) => return Ok(format!("{}\n", self.root.display())),
            Some(Simple::Program(program, args)) => direct(&program, &args),
            None => shell(command),
        };
        shell.current_dir(&self.root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = shell.spawn().map_err(|e| format!("Could not start: {e}"))?;

        let (sender, receiver) = mpsc::channel();
        let streams: [Option<Box<dyn Read + Send>>; 2] = [
            child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
            child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        ];
        for mut stream in streams.into_iter().flatten() {
            let sender = sender.clone();
            thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(count @ 1..) = stream.read(&mut chunk) {
                    if sender.send(chunk[..count].to_vec()).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);

        // Collect output while waiting. Keep its start and its end.
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let mut head = Vec::new();
        let mut tail = Vec::new();
        let mut dropped = false;
        let mut keep = |chunk: Vec<u8>| {
            let room = (MAX_OUTPUT_CHARS / 2).saturating_sub(head.len()).min(chunk.len());
            head.extend_from_slice(&chunk[..room]);
            tail.extend_from_slice(&chunk[room..]);
            if tail.len() > MAX_OUTPUT_CHARS {
                tail.drain(..tail.len() - MAX_OUTPUT_CHARS / 2);
                dropped = true;
            }
        };
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                break None;
            }
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(chunk) => keep(chunk),
                Err(mpsc::RecvTimeoutError::Disconnected) => thread::sleep(Duration::from_millis(20)),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        kill_tree(&mut child); // also anything the command left running
        let _ = child.wait();
        while let Ok(chunk) = receiver.recv_timeout(Duration::from_millis(300)) {
            keep(chunk);
        }

        if dropped || tail.len() > MAX_OUTPUT_CHARS / 2 {
            tail.drain(..tail.len().saturating_sub(MAX_OUTPUT_CHARS / 2));
            head.extend_from_slice(b"\n[... middle of the output left out ...]\n");
        }
        head.extend_from_slice(&tail);
        let result = String::from_utf8_lossy(&head).into_owned();
        match status {
            None => Err(format!("{result}\nStopped after {seconds} seconds")),
            Some(status) if !status.success() => Err(format!("{result}\nExit code {}", status.code().unwrap_or(-1))),
            Some(_) if result.is_empty() => Ok("(no output)".into()),
            Some(_) => Ok(result),
        }
    }
}

/// A line as compared when an exact match fails.
fn loose(line: &str) -> String {
    line.trim_end()
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            '\u{00A0}' => ' ',
            other => other,
        })
        .collect()
}

/// The file's own text for whole lines that differ from `old` only that way.
fn loose_match(text: &str, old: &str) -> Result<Option<String>, String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let wanted: Vec<String> = old.lines().map(loose).collect();
    if wanted.is_empty() || wanted.len() > lines.len() {
        return Ok(None);
    }
    let mut found = lines.windows(wanted.len()).filter(|window| window.iter().map(|line| loose(line)).eq(wanted.iter().cloned()));
    let Some(window) = found.next() else { return Ok(None) };
    if found.next().is_some() {
        return Err("old_string matches several places; include more surrounding text".into());
    }
    let mut original = window.concat();
    if !old.ends_with('\n') {
        original.truncate(original.trim_end_matches(['\r', '\n']).len());
    }
    Ok(Some(original))
}

/// One program, no shell in between.
fn direct(program: impl AsRef<OsStr>, args: &[String]) -> Command {
    let mut command = Command::new(program);
    command.args(args).env("GIT_OPTIONAL_LOCKS", "0");
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000); // no window
    command
}

#[cfg(unix)]
fn shell(command: &str) -> Command {
    use std::os::unix::process::CommandExt;
    let mut shell = Command::new("sh");
    shell.arg("-c").arg(command).process_group(0);
    shell
}

#[cfg(unix)]
fn kill_tree(child: &mut std::process::Child) {
    // SAFETY: plain system call; the group was created for this child above.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
}

#[cfg(windows)]
fn shell(command: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut shell = Command::new("cmd");
    // raw_arg: cmd.exe has its own quoting rules
    shell.raw_arg("/S /C ").raw_arg(format!("\"{command}\"")).creation_flags(CREATE_NO_WINDOW);
    shell
}

#[cfg(windows)]
fn kill_tree(child: &mut std::process::Child) {
    use std::os::windows::process::CommandExt;
    if matches!(child.try_wait(), Ok(None)) {
        let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()]).creation_flags(0x0800_0000).status();
    }
    let _ = child.kill();
}

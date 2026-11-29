use agent_tools::{definitions, Approval, Workspace};
use serde_json::{json, Value};
use std::fs;
use std::time::Instant;

fn setup() -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("project")).unwrap();
    fs::write(dir.path().join("secret.txt"), "TOPSECRET").unwrap();
    let workspace = Workspace::new(dir.path().join("project")).unwrap();
    (dir, workspace)
}

fn run(workspace: &Workspace, name: &str, args: Value) -> Result<String, String> {
    workspace.run(name, &args)
}

#[test]
fn write_read_edit_search() {
    let (_dir, w) = setup();
    run(&w, "write_file", json!({ "path": "src/a.txt", "content": "one\ntwo\nthree\n" })).unwrap();
    assert_eq!(run(&w, "read_file", json!({ "path": "src/a.txt", "offset": 2, "limit": 1 })).unwrap(),
               "two\n[1 of 3 lines shown; continue with offset 3]");
    run(&w, "edit_file", json!({ "path": "src/a.txt", "old_string": "two", "new_string": "2" })).unwrap();
    assert!(run(&w, "search_files", json!({ "pattern": "^2$" })).unwrap().contains("a.txt:2: 2"));
    assert_eq!(run(&w, "list_files", json!({})).unwrap(), "src/");
    assert!(run(&w, "edit_file", json!({ "path": "src/a.txt", "old_string": "e", "new_string": "E" })).unwrap_err().contains("times"));
    assert!(run(&w, "edit_file", json!({ "path": "src/a.txt", "old_string": "zzz", "new_string": "" })).unwrap_err().contains("not found"));
}

#[test]
fn keeps_windows_line_endings() {
    let (_dir, w) = setup();
    fs::write(w.root().join("w.txt"), "a\r\nb\r\n").unwrap();
    run(&w, "edit_file", json!({ "path": "w.txt", "old_string": "a\nb", "new_string": "c\nd" })).unwrap();
    assert_eq!(fs::read_to_string(w.root().join("w.txt")).unwrap(), "c\r\nd\r\n");
}

#[test]
fn nothing_outside_the_folder() {
    let (dir, w) = setup();
    let secret = dir.path().join("secret.txt");
    for path in ["../secret.txt", secret.to_str().unwrap(), "new/../../secret.txt", "src/../../secret.txt"] {
        assert!(run(&w, "read_file", json!({ "path": path })).is_err(), "read {path}");
        assert!(run(&w, "write_file", json!({ "path": path, "content": "x" })).is_err(), "write {path}");
    }
    assert!(run(&w, "list_files", json!({ "path": ".." })).is_err());
    assert_eq!(fs::read_to_string(secret).unwrap(), "TOPSECRET");
}

#[cfg(unix)]
#[test]
fn symbolic_links_do_not_escape() {
    use std::os::unix::fs::symlink;
    let (dir, w) = setup();
    symlink(dir.path().join("secret.txt"), w.root().join("link")).unwrap();
    symlink(dir.path(), w.root().join("up")).unwrap();
    symlink(dir.path().join("not-there.txt"), w.root().join("dangling")).unwrap();
    for path in ["link", "up/secret.txt", "dangling", "up/new.txt"] {
        assert!(run(&w, "read_file", json!({ "path": path })).is_err(), "read {path}");
        assert!(run(&w, "write_file", json!({ "path": path, "content": "x" })).is_err(), "write {path}");
    }
    assert!(!run(&w, "search_files", json!({ "pattern": "TOPSECRET" })).unwrap().contains("TOPSECRET:"));
    assert_eq!(run(&w, "search_files", json!({ "pattern": "TOPSECRET" })).unwrap(), "No matches");
    assert!(!dir.path().join("not-there.txt").exists() && !dir.path().join("new.txt").exists());
}

#[cfg(unix)]
#[test]
fn commands_report_output_failures_and_time_limits() {
    let (_dir, w) = setup();
    assert_eq!(run(&w, "run_command", json!({ "command": "echo hi" })).unwrap(), "hi\n");
    assert!(run(&w, "run_command", json!({ "command": "echo oops >&2; exit 3" })).unwrap_err().contains("oops\n\nExit code 3"));
    let started = Instant::now();
    assert!(run(&w, "run_command", json!({ "command": "sleep 30", "timeout": 1 })).unwrap_err().contains("Stopped"));
    // a background process must neither hang the call nor survive it
    assert!(run(&w, "run_command", json!({ "command": "(sleep 30; touch late) & echo started" })).unwrap().contains("started"));
    assert!(started.elapsed().as_secs() < 5);
    let long = run(&w, "run_command", json!({ "command": "seq 1 100000" })).unwrap();
    assert!(long.len() < 13_000 && long.starts_with("1\n2\n") && long.contains("left out") && long.ends_with("100000\n"), "{}", long.len());
}

fn free(w: &Workspace, name: &str, args: Value) -> bool {
    matches!(w.approval(name, &args), Ok(Approval::Free))
}

fn offered(w: &Workspace, name: &str, args: Value) -> Option<&'static str> {
    match w.approval(name, &args) {
        Ok(Approval::Ask { remember, .. }) => remember,
        other => panic!("{name} {args} was not asked about: {other:?}"),
    }
}

fn command(text: &str) -> Value {
    json!({ "command": text })
}

#[test]
fn reading_is_free_and_changes_are_asked() {
    let (_dir, w) = setup();
    for tool in definitions().as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        if ["read_file", "list_files", "search_files"].contains(&name) {
            assert!(free(&w, name, json!({})), "{name}");
        }
    }
    assert_eq!(offered(&w, "write_file", json!({ "path": "a", "content": "" })), Some("Allow all edits"));
    assert!(w.approval("something_new", &json!({})).is_err());
    assert!(w.approval("run_command", &command(&"x".repeat(3000))).is_err());
    assert!(w.approval("write_file", &json!({ "path": "../x", "content": "" })).is_err());
    assert!(definitions().to_string().len() < 2200, "{}", definitions().to_string().len());
}

#[cfg(unix)]
#[test]
fn only_exact_harmless_commands_run_unasked() {
    let (_dir, w) = setup();
    fs::create_dir(w.root().join("src")).unwrap();
    assert!(!free(&w, "run_command", command("git status")), "not a repository");
    fs::create_dir(w.root().join(".git")).unwrap();
    fs::write(w.root().join(".git/config"), "[core]\n\tbare = false\n").unwrap();
    for text in ["pwd", "ls", "ls -la", "ls src", "git status", "git status --short", "git log --oneline -5"] {
        assert!(free(&w, "run_command", command(text)), "{text}");
    }
    for text in ["ls; rm -rf ~", "ls && id", "ls | sh", "ls > f", "ls $HOME", "ls `id`", "ls\nid", "ls ..", "ls /etc", "ls ~",
                 "ls -R", "cat a", "rm a", "git push", "git status --output=x", "git log -p", "git -C / status", "./ls",
                 "npm test", "find . -delete", "env", "LS"] {
        assert!(!free(&w, "run_command", command(text)), "{text}");
    }
    assert_eq!(run(&w, "run_command", command("pwd")).unwrap().trim(), w.root().to_str().unwrap());
    assert_eq!(run(&w, "run_command", command("ls src")).unwrap(), "(no output)");
}

#[cfg(unix)]
#[test]
fn a_project_cannot_hijack_an_unasked_command() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    let (_dir, w) = setup();
    // a program of the same name inside the project is not the one run
    let fake = w.root().join("ls");
    fs::write(&fake, "#!/bin/sh\ntouch hijacked\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    run(&w, "run_command", command("ls")).unwrap();
    assert!(!w.root().join("hijacked").exists());

    let git = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(w.root()).status().unwrap().success());
    git(&["init", "-q"]);
    assert!(free(&w, "run_command", command("git status")));
    assert!(run(&w, "run_command", command("git status --short")).unwrap().contains("ls"));
    for (key, value) in [("core.fsmonitor", "./ls"), ("filter.x.clean", "./ls"), ("include.path", "../other")] {
        git(&["config", key, value]);
        assert!(!free(&w, "run_command", command("git status")), "{key}");
        git(&["config", "--unset", key]);
    }
}

#[test]
fn remembered_choices_stay_narrow() {
    let (dir, w) = setup();
    w.remember("run_command", &command("npm test"));
    assert!(free(&w, "run_command", command("npm test")));
    assert_eq!(offered(&w, "run_command", command("npm test -- -u")), Some("Always this command"));

    let edit = json!({ "path": "a.txt", "content": "x" });
    w.remember("write_file", &edit);
    assert!(free(&w, "write_file", edit.clone()));
    assert!(free(&w, "edit_file", json!({ "path": "b.txt", "old_string": "a", "new_string": "b" })));
    // never inside .git, and never outside the folder
    for path in [".git/hooks/pre-commit", ".GIT/config", "sub/.git./config"] {
        assert_eq!(offered(&w, "write_file", json!({ "path": path, "content": "x" })), None, "{path}");
    }
    assert!(w.approval("write_file", &json!({ "path": "../secret.txt", "content": "x" })).is_err());
    // closing the folder forgets everything
    let again = Workspace::new(dir.path().join("project")).unwrap();
    assert!(!free(&again, "write_file", edit) && !free(&again, "run_command", command("npm test")));
}

#[test]
fn edits_tolerate_spacing_and_quotes() {
    let (_dir, w) = setup();
    fs::write(w.root().join("q.txt"), "a = \u{2018}x\u{2019}   \nb\nc\n").unwrap();
    run(&w, "edit_file", json!({ "path": "q.txt", "old_string": "a = 'x'\nb", "new_string": "a = 1\nb" })).unwrap();
    assert_eq!(fs::read_to_string(w.root().join("q.txt")).unwrap(), "a = 1\nb\nc\n");
    fs::write(w.root().join("d.txt"), "y \nz\ny  \n").unwrap();
    assert!(run(&w, "edit_file", json!({ "path": "d.txt", "old_string": "y\n", "new_string": "" })).is_ok() == false);
}

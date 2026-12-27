use serde_json::Value;
use std::{fs, path::Path, process::Command};

fn cli(dir: &Path, args: &[&str], success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_esprit"))
        .current_dir(dir)
        .env("ESPRIT_HOME", dir.join("state"))
        // CI has no OS secret service; encryption itself is covered by
        // esprit-memory unit tests and the keyring roundtrip test.
        .env("ESPRIT_ALLOW_PLAINTEXT_MEMORY", "1")
        .args(["--json", "--offline"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(output.status.success(), success, "{args:?} {output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn workspace_lifecycle() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let run = |args: &[&str]| cli(dir, args, true);
    let root = dir.join("first space");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir(dir.join("second")).unwrap();
    let source = root.join("src/λ.rs");
    fs::write(
        &source,
        "pub fn authenticate() {}\nfn caller(){authenticate();}\n",
    )
    .unwrap();
    for file in [
        ".env",
        "credentials.json",
        "generated.rs",
        "ignored.txt",
        "id_rsa",
    ] {
        fs::write(root.join(file), "should_not_appear").unwrap();
    }
    fs::write(root.join(".espritignore"), "generated.rs").unwrap();
    fs::write(root.join(".gitignore"), "ignored.txt").unwrap();
    fs::write(root.join("binary"), [0, 255]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&root, root.join("cycle")).unwrap();
    run(&["workspace", "add", "first space", "--name", "a"]);
    run(&["workspace", "add", "second"]);
    run(&["workspace", "use", "a"]);
    assert_eq!(run(&["index"])["files"], 1);
    run(&["index", "--verify"]);
    let hits = run(&[
        "search",
        "authenticate",
        "--lang",
        "rust",
        "--path",
        "src",
        "--limit",
        "1",
    ]);
    assert_eq!(hits[0]["line"], 1);
    assert_eq!(run(&["search", "should_not_appear"]), serde_json::json!([]));
    assert_eq!(
        run(&["definition", "authenticate"])["results"][0]["line"],
        1
    );
    assert_eq!(
        run(&["callers", "authenticate"])["results"][0]["source"],
        "caller"
    );
    assert_eq!(
        run(&["context", "Where is authenticate implemented?"])[0]["start"],
        1
    );
    assert_eq!(run(&["semantic", "authenticate"])["mode"], "lexical");
    run(&["memory", "add", "workspace note"]);
    cli(dir, &["memory", "add", "password=fixture"], false);
    run(&["workspace", "use", "second"]);
    assert_eq!(run(&["index"])["files"], 0);
    assert_eq!(run(&["memory", "stats"])["entries"], 0);
    assert_eq!(run(&["search", "authenticate"]), serde_json::json!([]));
    assert_eq!(run(&["--workspace", "a", "memory", "stats"])["entries"], 1);
    run(&["workspace", "use", "a"]);
    fs::write(&source, "fn changed() {}\n").unwrap();
    assert_eq!(run(&["context", "authenticate"]), serde_json::json!([]));
    cli(dir, &["index", "--verify"], false);
    run(&["index", "--incremental"]);
    assert_eq!(run(&["search", "authenticate"]), serde_json::json!([]));
    let renamed = root.join("moved.rs");
    fs::rename(&source, &renamed).unwrap();
    run(&["index"]);
    assert_eq!(run(&["search", "changed"])[0]["path"], "moved.rs");
    #[cfg(unix)]
    {
        let denied = run(&["os", r#"{"op":"create_directory","path":"denied"}"#]);
        assert_eq!(denied["status"], "denied");
        assert!(!root.join("denied").exists());
        cli(dir, &["agent", "touch unexpected"], false);
        assert!(!root.join("unexpected").exists());
    }
    run(&["memory", "forget", "1"]);
    assert_eq!(run(&["memory", "stats"])["entries"], 0);
    run(&["workspace", "remove", "a"]);
    assert!(renamed.exists());
}

#[test]
fn nested_targeted_updates_and_cache_invalidation() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("project")).unwrap();
    let run = |args: &[&str]| cli(dir, args, true);
    run(&["workspace", "add", "project"]);
    run(&["workspace", "use", "project"]);
    run(&["index"]);
    let path = "new/subdir/module.rs";
    let file = dir.join("project").join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "pub fn original() {}").unwrap();
    run(&["index", "--file", path]);
    assert_eq!(run(&["definition", "original"])["results"][0]["line"], 1);
    fs::write(&file, "pub fn replacement() {}").unwrap();
    run(&["index", "--file", path]);
    assert_eq!(
        run(&["definition", "original"])["results"],
        serde_json::json!([])
    );
    assert_eq!(run(&["definition", "replacement"])["results"][0]["line"], 1);
    fs::remove_file(file).unwrap();
    run(&["index", "--file", path]);
    assert_eq!(run(&["stats"])["files"], 0);
}

#[cfg(unix)]
#[test]
fn refuse_redirected_state() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("state");
    let outside = root.join("outside");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&outside).unwrap();
    let link = home.join("registry.sqlite");
    symlink(outside.join("registry.sqlite"), &link).unwrap();
    cli(root, &["workspace", "list"], false);
    fs::remove_file(link).unwrap();
    symlink(&outside, home.join("workspaces")).unwrap();
    cli(root, &["memory", "stats"], false);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn offline_and_malformed_requests_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    for args in [
        &["update", "--check"][..],
        &["search", "[", "--regex"],
        &["workspace", "use", "absent"],
        &["unknown"],
    ] {
        assert!(cli(temp.path(), args, false)["error"].is_string());
    }
}

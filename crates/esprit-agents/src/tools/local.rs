use anyhow::{ensure, Context, Result};
use rustix::fs::{flock, mkdirat, openat, statat, AtFlags, Dir, FlockOperation, Mode, OFlags, CWD};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: u64 = 64 * 1024;
const SAFE: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    ListDirectory { path: String },
    ReadFile { path: String },
    CreateDirectory { path: String },
    Runs {},
    Audit { run_id: String },
    Cancel { run_id: String },
}

// Walk one component per syscall. NOFOLLOW on a multi-component path would
// protect only its last component.
fn directory(root: &Path, parts: &[&str]) -> Result<File> {
    let flags = SAFE | OFlags::DIRECTORY | OFlags::RDONLY;
    let mut fd = openat(CWD, root, flags, Mode::empty())?;
    for part in parts {
        fd = openat(&fd, *part, flags, Mode::empty())?;
    }
    Ok(fd.into())
}

fn components(path: &str) -> Result<Vec<&str>> {
    ensure!(
        path.len() <= 1024 && !path.chars().any(char::is_control),
        "invalid path"
    );
    let parts: Vec<_> = path.split('/').collect();
    ensure!(
        parts
            .iter()
            .all(|p| !p.is_empty() && !p.starts_with('.') && !p.contains(['\\', ':'])),
        "use a relative path without hidden or traversal components"
    );
    Ok(parts)
}

fn read_text(file: &File) -> Result<String> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= MAX_BYTES,
        "expected a single-link regular file up to 64 KiB"
    );
    let mut text = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() <= MAX_BYTES as usize && !text.contains('\0'),
        "expected UTF-8 text up to 64 KiB"
    );
    Ok(text)
}

fn read_workspace(root: &Path, path: &str, list: bool) -> Result<Value> {
    if list {
        let parts = if path == "." {
            vec![]
        } else {
            components(path)?
        };
        let dir = directory(root, &parts)?;
        let mut entries = Vec::new();
        for (index, entry) in Dir::read_from(&dir)?.enumerate() {
            ensure!(index < 1024, "directory exceeds 1024 entries");
            let entry = entry?;
            let name = entry.file_name().to_str()?;
            if !name.starts_with('.') {
                entries.push(name.to_owned());
            }
        }
        entries.sort();
        return Ok(json!({"entries":entries}));
    }
    let parts = components(path)?;
    let (leaf, parents) = parts.split_last().context("missing file name")?;
    let dir = directory(root, parents)?;
    let file = File::from(openat(&dir, *leaf, SAFE | OFlags::RDONLY, Mode::empty())?);
    Ok(json!({"content":read_text(&file)?}))
}

fn now() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())
}

// One append-only journal per run. Lock only during state transitions, never
// while waiting for a human. No file contents or arbitrary input are recorded.
fn journal(store: &File, id: &str, new: bool) -> Result<File> {
    ensure!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid run_id"
    );
    let mut flags = SAFE | OFlags::RDWR | OFlags::APPEND;
    if new {
        flags |= OFlags::CREATE | OFlags::EXCL;
    }
    let file = File::from(openat(store, id, flags, Mode::RUSR | Mode::WUSR)?);
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.nlink() == 1, "invalid run journal");
    flock(&file, FlockOperation::LockExclusive)?;
    Ok(file)
}

fn record(mut file: &File, status: &str, detail: Value) -> Result<()> {
    let event = json!({"time_ns":now()?.to_string(),"status":status,"detail":detail});
    writeln!(file, "{event}")?;
    file.sync_data()?;
    Ok(())
}

fn events(file: &File) -> Result<Vec<Value>> {
    let text = read_text(file)?;
    let rows: Vec<Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    ensure!(!rows.is_empty(), "empty journal");
    Ok(rows)
}

fn history(store: &File, root: &str) -> Result<Value> {
    let mut ids = Vec::new();
    for entry in Dir::read_from(store)? {
        let entry = entry?;
        let name = entry.file_name().to_str()?;
        if name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
            ids.push(name.to_owned());
        }
    }
    ids.sort_unstable();
    let mut runs = Vec::new();
    for id in ids.into_iter().rev() {
        let rows = events(&journal(store, &id, false)?)?;
        if rows[0]["detail"]["root"] == root {
            runs.push(json!({"run_id":id,"operation":rows[0]["detail"]["op"],"status":rows[rows.len()-1]["status"]}));
            if runs.len() == 50 {
                break;
            }
        }
    }
    Ok(json!({"runs":runs}))
}

pub(super) fn run(
    root: &Path,
    state: &Path,
    input: &str,
    approve: impl FnOnce(&str) -> bool,
) -> Result<Value> {
    ensure!(input.len() <= 8192, "operation too large");
    let operation: Operation = serde_json::from_str(input)?;
    let workspace = root.to_str().context("workspace must be UTF-8")?;
    let storage = state.join(".tool-runs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&storage)?;
    let store = directory(&storage, &[])?;
    let (op, path) = match &operation {
        Operation::Runs {} => return history(&store, workspace),
        Operation::Audit { run_id } | Operation::Cancel { run_id } => {
            let file = journal(&store, run_id, false)?;
            let rows = events(&file)?;
            ensure!(
                rows[0]["detail"]["root"] == workspace,
                "different workspace"
            );
            if matches!(&operation, Operation::Audit { .. }) {
                return Ok(json!({"run_id":run_id,"events":rows}));
            }
            ensure!(
                rows[rows.len() - 1]["status"] == "awaiting_approval",
                "run is not awaiting approval"
            );
            record(&file, "cancelled", Value::Null)?;
            return Ok(json!({"run_id":run_id,"status":"cancelled"}));
        }
        Operation::ListDirectory { path } => ("list_directory", path),
        Operation::ReadFile { path } => ("read_file", path),
        Operation::CreateDirectory { path } => ("create_directory", path),
    };
    let id = format!("{:024x}{:08x}", now()?, std::process::id());
    let mut file = journal(&store, &id, true)?;
    record(
        &file,
        "started",
        json!({"root":workspace,"op":op,"path":path}),
    )?;
    let outcome = (|| -> Result<(&str, Value)> {
        if !matches!(&operation, Operation::CreateDirectory { .. }) {
            return Ok((
                "completed",
                read_workspace(root, path, op == "list_directory")?,
            ));
        }
        let parts = components(path)?;
        let (name, parents) = parts.split_last().context("missing directory name")?;
        let parent = directory(root, parents)?;
        let target = root.join(path);
        match statat(&parent, *name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => (),
            Err(error) => return Err(error.into()),
            Ok(_) => anyhow::bail!("target already exists"),
        }
        let preview = json!({"op":op,"target":target,"run_id":id,"recursive":false}).to_string();
        record(&file, "awaiting_approval", json!({"preview":preview}))?;
        flock(&file, FlockOperation::Unlock)?;
        let approved = approve(&preview);
        flock(&file, FlockOperation::LockExclusive)?;
        file.rewind()?;
        let rows = events(&file)?;
        if rows[rows.len() - 1]["status"] == "cancelled" {
            return Ok(("cancelled", Value::Null));
        }
        ensure!(
            rows.len() == 2 && rows[1]["detail"]["preview"] == preview,
            "approval changed"
        );
        if !approved {
            return Ok(("denied", Value::Null));
        }
        record(&file, "approved", Value::Null)?;
        let fresh = directory(root, parents)?;
        let before = parent.metadata()?;
        let after = fresh.metadata()?;
        ensure!(
            (before.dev(), before.ino()) == (after.dev(), after.ino()),
            "parent changed"
        );
        ensure!(
            matches!(
                statat(&fresh, *name, AtFlags::SYMLINK_NOFOLLOW),
                Err(rustix::io::Errno::NOENT)
            ),
            "target changed during approval"
        );
        mkdirat(&fresh, *name, Mode::RWXU)?;
        Ok(("completed", json!({"created":target})))
    })();
    match outcome {
        Ok((status, result)) => {
            if status != "cancelled" {
                record(&file, status, Value::Null)
                    .context("operation finished; final audit write failed")?;
            }
            Ok(json!({"run_id":id,"status":status,"result":result}))
        }
        Err(error) => {
            record(&file, "failed", Value::Null)?;
            Err(error.context(format!("tool run {id} failed")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const CREATE: &str = r#"{"op":"create_directory","path":"notes"}"#;

    fn unexpected(_: &str) -> bool {
        panic!("unexpected approval request")
    }

    #[test]
    fn strict_and_confined() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let run = |input: &str| run(root.path(), state.path(), input, unexpected);
        for invalid in [
            r#"{"op":"shell","command":"true"}"#,
            r#"{"op":"runs","extra":true}"#,
            r#"{"op":"create_directory","path":"notes","approved":true}"#,
            r#"{"op":"read_file","path":"a","path":"b"}"#,
            r#"{"op":"runs"} trailing"#,
        ] {
            assert!(run(invalid).is_err(), "{invalid}");
        }
        symlink(state.path(), root.path().join("link"))?;
        for path in [
            "",
            ".",
            "..",
            "../notes",
            "/notes",
            ".git/hooks",
            "a//b",
            "link/notes",
            "C:\\notes",
        ] {
            assert!(run(&json!({"op":"create_directory","path":path}).to_string()).is_err());
        }
        assert!(!state.path().join("notes").exists());
        Ok(())
    }

    #[test]
    fn bounded_reads_and_history() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let run = |input: &str| run(root.path(), state.path(), input, unexpected);
        let path = root.path().join("doc");
        fs::write(&path, "private contents")?;
        let list = run(r#"{"op":"list_directory","path":"."}"#)?;
        assert_eq!(list["result"]["entries"], json!(["doc"]));
        let read = r#"{"op":"read_file","path":"doc"}"#;
        let output = run(read)?;
        assert_eq!(output["result"]["content"], "private contents");
        let audit = run(&json!({"op":"audit","run_id":output["run_id"]}).to_string())?;
        assert!(!audit.to_string().contains("private contents"));
        assert_eq!(
            run(r#"{"op":"runs"}"#)?["runs"].as_array().unwrap().len(),
            2
        );
        fs::write(&path, vec![b'x'; MAX_BYTES as usize + 1])?;
        assert!(run(read).is_err());
        fs::remove_file(&path)?;
        symlink(state.path().join("outside"), &path)?;
        fs::write(state.path().join("outside"), "outside")?;
        assert!(run(read).is_err());
        Ok(())
    }

    #[test]
    fn approval_is_exact_and_single_use() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let target = root.path().join("notes");
        let denied = run(root.path(), state.path(), CREATE, |_| false)?;
        assert_eq!(denied["status"], "denied");
        assert!(!target.exists());
        let created = run(root.path(), state.path(), CREATE, |preview| {
            let value: Value = serde_json::from_str(preview).unwrap();
            assert_eq!(value["target"], json!(target));
            assert_eq!(value["op"], "create_directory");
            assert!(!target.exists());
            true
        })?;
        assert_eq!(created["status"], "completed");
        assert!(target.is_dir());
        assert!(run(root.path(), state.path(), CREATE, unexpected).is_err());
        Ok(())
    }

    #[test]
    fn target_created_during_approval_is_preserved() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let target = root.path().join("notes");
        assert!(run(root.path(), state.path(), CREATE, |_| {
            fs::write(&target, "other writer").unwrap();
            true
        })
        .is_err());
        assert_eq!(fs::read_to_string(target)?, "other writer");
        Ok(())
    }

    #[test]
    fn cancellation_wins_over_approval() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let output = run(root.path(), state.path(), CREATE, |preview| {
            let value: Value = serde_json::from_str(preview).unwrap();
            let cancel = json!({"op":"cancel","run_id":value["run_id"]});
            run(root.path(), state.path(), &cancel.to_string(), unexpected).unwrap();
            true
        })?;
        assert_eq!(output["status"], "cancelled");
        assert!(!root.path().join("notes").exists());
        Ok(())
    }

    #[test]
    fn swapped_parent_aborts_creation() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let parent = root.path().join("parent");
        fs::create_dir(&parent)?;
        let input = r#"{"op":"create_directory","path":"parent/notes"}"#;
        let output = run(root.path(), state.path(), input, |_| {
            fs::rename(&parent, root.path().join("original")).unwrap();
            symlink(state.path(), &parent).unwrap();
            true
        });
        assert!(output.is_err());
        assert!(!state.path().join("notes").exists());
        Ok(())
    }
}

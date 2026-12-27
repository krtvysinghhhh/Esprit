use crate::{content, database};
use anyhow::{ensure, Context, Result};
use ignore::WalkBuilder;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::path::{Path, PathBuf};

fn root() -> Result<PathBuf> {
    Ok(std::env::current_dir()?.canonicalize()?)
}

/// Return the number of eligible files, including unchanged files.
pub fn index(path: impl AsRef<Path>) -> Result<usize> {
    let root = root()?;
    ensure!(
        path.as_ref().canonicalize()? == root,
        "index root must be the current workspace"
    );
    refresh(&mut database::open_database()?, &root, None)
}

pub(crate) fn file_identity(path: &Path) -> Result<(i64, i64, i64)> {
    let meta = std::fs::metadata(path)?;
    let mtime_ns = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((mtime_ns, meta.dev() as i64, meta.ino() as i64))
    }
    #[cfg(not(unix))]
    Ok((mtime_ns, 0, 0))
}

fn metadata_unchanged(db: &Connection, path: &Path, relative: &str) -> Result<bool> {
    let (mtime_ns, dev, ino) = file_identity(path)?;
    let mut stmt = db.prepare_cached("SELECT size,mtime_ns,dev,ino FROM files WHERE path=?1")?;
    let mut rows = stmt.query([relative])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    Ok(
        row.get::<_, i64>(0)? == std::fs::metadata(path)?.len() as i64
            && row.get::<_, Option<i64>>(1)? == Some(mtime_ns)
            && row.get::<_, Option<i64>>(2)? == Some(dev)
            && row.get::<_, Option<i64>>(3)? == Some(ino),
    )
}

#[allow(clippy::too_many_arguments)]
fn visit(
    db: &Connection,
    root: &Path,
    targets: Option<&[PathBuf]>,
    fast: bool,
    mut apply: impl FnMut(&str, &str, &str, &str) -> Result<()>,
) -> Result<usize> {
    let mut count = 0;
    let canonical = root.canonicalize()?;
    let root = canonical.as_path();
    let state = db
        .path()
        .and_then(|s| Path::new(s).parent())
        .map(Path::to_owned);
    let mut walker = WalkBuilder::new(root);
    let paths = targets.map(<[PathBuf]>::to_vec);
    walker
        .add_custom_ignore_filename(".espritignore")
        .require_git(false)
        .follow_links(false)
        .hidden(true)
        .max_depth(Some(64))
        .filter_entry(move |e| {
            e.depth() == 0
                || (state.as_deref() != Some(e.path())
                    && content::allowed(e.path())
                    && paths
                        .as_ref()
                        .is_none_or(|paths| paths.iter().any(|p| p.starts_with(e.path()))))
        });
    for entry in walker.build() {
        let entry = entry?;
        if let Some(error) = entry.error() {
            anyhow::bail!("invalid ignore rules: {error}")
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(relative) = path.strip_prefix(root)?.to_str() else {
            continue;
        };
        ensure!(
            path.canonicalize()? == path,
            "workspace path changed during scan"
        );
        if fast && metadata_unchanged(db, path, relative)? {
            db.execute("DELETE FROM stale WHERE path=?1", [relative])?;
            count += 1;
            continue;
        }
        let Some(text) = content::read(path)? else {
            continue;
        };
        apply(
            relative,
            &text,
            &esprit_utils::sha256(&text),
            content::language(path),
        )?;
        count += 1;
    }
    Ok(count)
}

fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| line.len() <= 16 * 1024)
        .map(|(i, line)| (i + 1, line))
}

pub(crate) fn refresh(
    db: &mut Connection,
    root: &Path,
    targets: Option<&[PathBuf]>,
) -> Result<usize> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TEMP TABLE stale(path TEXT PRIMARY KEY)")?;
    if let Some(paths) = targets {
        for path in paths {
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("invalid file name")?;
            tx.execute("INSERT OR IGNORE INTO stale VALUES(?1)", [name])?;
        }
    } else {
        tx.execute("INSERT INTO stale SELECT path FROM files", [])?;
    }
    let count = visit(&tx, root, targets, true, |path, text, hash, language| {
        tx.prepare_cached("DELETE FROM stale WHERE path=?1")?
            .execute([path])?;
        let unchanged: bool = tx
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM files
             WHERE path=?1 AND content_hash=?2 AND language=?3)",
            )?
            .query_row(params![path, hash, language], |r| r.get(0))?;
        if unchanged {
            return Ok(());
        }
        crate::graph::sync_manifest(&tx, Path::new(path), Some(text))?;
        tx.prepare_cached("DELETE FROM files WHERE path=?1")?
            .execute([path])?;
        let (mtime_ns, dev, ino) = file_identity(&root.join(path))?;
        tx.prepare_cached(
            "INSERT INTO files(path,size,content_hash,language,mtime_ns,dev,ino) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        )?
        .execute(params![path, text.len(), hash, language, mtime_ns, dev, ino])?;
        let mut insert = tx.prepare_cached("INSERT INTO lines(path,line,text) VALUES(?1,?2,?3)")?;
        for (number, line) in lines(text) {
            insert.execute(params![path, number, line])?;
        }
        Ok(())
    })?;
    {
        let mut stmt = tx.prepare(
            "SELECT path FROM stale WHERE path IN ('Cargo.toml','package.json')
             OR path LIKE '%/Cargo.toml' OR path LIKE '%/package.json'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            crate::graph::sync_manifest(&tx, Path::new(row.get_ref(0)?.as_str()?), None)?;
        }
    }
    tx.execute(
        "DELETE FROM files WHERE path IN (SELECT path FROM stale)",
        [],
    )?;
    tx.execute_batch("DROP TABLE stale")?;
    tx.commit()?;
    Ok(count)
}

/// Check the existing database and compare its snapshot with the workspace.
pub fn verify() -> Result<()> {
    let mut db = database::connect(false)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check(&tx, &root()?)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn check(db: &Connection, root: &Path) -> Result<()> {
    let status: String = db.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(status == "ok", "SQLite integrity failure: {status}");
    ensure!(
        db.query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
            .optional()?
            .is_none(),
        "orphaned lines"
    );
    db.execute(
        "INSERT INTO line_fts(line_fts,rank) VALUES('integrity-check',1)",
        [],
    )?;
    let count = visit(db, root, None, false, |path, text, hash, language| {
        let valid: bool = db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM files
             WHERE path=?1 AND content_hash=?2 AND size=?3 AND language=?4)",
            )?
            .query_row(params![path, hash, text.len(), language], |r| r.get(0))?;
        ensure!(valid, "missing or stale file: {path}");
        let mut stmt =
            db.prepare_cached("SELECT line,text FROM lines WHERE path=?1 ORDER BY line")?;
        let mut rows = stmt.query([path])?;
        for (number, line) in lines(text) {
            let row = rows.next()?.context("missing indexed line")?;
            ensure!(
                row.get::<_, usize>(0)? == number && row.get_ref(1)?.as_str()? == line,
                "incorrect indexed line: {path}:{number}"
            );
        }
        ensure!(rows.next()?.is_none(), "extra lines: {path}");
        Ok(())
    })?;
    ensure!(
        count == db.query_row("SELECT count(*) FROM files", [], |r| r.get::<_, usize>(0))?,
        "stale files in index"
    );
    Ok(())
}

fn update(paths: &[&Path]) -> Result<()> {
    let root = root()?;
    let mut targets = Vec::new();
    for path in paths {
        let path = root.join(path);
        ensure!(
            path.starts_with(&root)
                && !path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir),
            "invalid workspace path"
        );
        targets.push(path.components().collect());
    }
    refresh(&mut database::open_database()?, &root, Some(&targets))?;
    Ok(())
}

pub fn insert_file(path: impl AsRef<Path>) -> Result<()> {
    update(&[path.as_ref()])
}
pub use insert_file as update_file;
pub use insert_file as delete_file;
pub fn rename_file(old: impl AsRef<Path>, new: impl AsRef<Path>) -> Result<()> {
    update(&[old.as_ref(), new.as_ref()])
}

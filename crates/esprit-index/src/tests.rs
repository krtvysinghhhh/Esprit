use super::*;
use anyhow::Result;
use rusqlite::Connection;
use std::fs;

#[test]
fn targeted_refresh_tracks_manifest_removal_without_pruning_neighbors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let manifest = root.join("Cargo.toml");
    fs::write(&manifest, "[dependencies]\nfoo = '1'\n")?;
    fs::write(root.join("lib.rs"), "untouched")?;
    let mut db = Connection::open_in_memory()?;
    database::init(&db)?;
    indexer::refresh(&mut db, &root, None)?;
    let count = |db: &Connection| {
        db.query_row(
            "SELECT count(*) FROM graph_edges WHERE target='foo'",
            [],
            |r| r.get::<_, usize>(0),
        )
    };
    assert_eq!(count(&db)?, 1);
    fs::remove_file(&manifest)?;
    indexer::refresh(&mut db, &root, Some(&[manifest]))?;
    assert_eq!(count(&db)?, 0);
    indexer::check(&db, &root)?;
    Ok(())
}

#[test]
fn incremental_refresh_preserves_unchanged_rows_and_prunes_stale_lines() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let file = root.join("lib.rs");
    fs::write(&file, "old\n")?;
    let mut db = Connection::open_in_memory()?;
    database::init(&db)?;
    assert_eq!(indexer::refresh(&mut db, root, None)?, 1);
    db.execute_batch("CREATE TEMP TRIGGER unchanged BEFORE DELETE ON lines BEGIN SELECT RAISE(ABORT,'rewritten'); END;")?;
    assert_eq!(indexer::refresh(&mut db, root, None)?, 1);
    db.execute_batch("DROP TRIGGER unchanged")?;
    fs::write(&file, "new\n")?;
    assert!(indexer::check(&db, root).is_err());
    indexer::refresh(&mut db, root, None)?;
    indexer::check(&db, root)?;
    assert!(search::run(&db, "old", &Default::default())?.is_empty());
    assert_eq!(search::run(&db, "new", &Default::default())?.len(), 1);
    fs::remove_file(file)?;
    assert_eq!(indexer::refresh(&mut db, root, None)?, 0);
    assert!(search::run(&db, "new", &Default::default())?.is_empty());
    Ok(())
}

#[test]
fn ignores_sensitive_binary_oversized_and_excluded_entries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("target"))?;
    for name in [
        "target/test.rs",
        ".env",
        "credentials.json",
        "ignored.txt",
        "id_rsa",
        "key.pem",
    ] {
        fs::write(root.join(name), "needle")?;
    }
    fs::write(root.join(".gitignore"), "ignored.txt\n")?;
    fs::write(root.join("binary.rs"), b"text\0")?;
    fs::File::create(root.join("big.txt"))?.set_len(2_097_153)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("ignored.txt"), root.join("link.txt"))?;
    let mut db = Connection::open_in_memory()?;
    database::init(&db)?;
    assert_eq!(indexer::refresh(&mut db, root, None)?, 0);
    Ok(())
}

#[test]
fn ranked_literal_regex_filters_and_pagination() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("a.rs"),
        "long text containing Needle and several other words\nneedle\nneedle\nx+\n",
    )?;
    fs::write(root.join("b.py"), "needle\n")?;
    let mut db = Connection::open_in_memory()?;
    database::init(&db)?;
    indexer::refresh(&mut db, root, None)?;
    let mut opts = SearchOptions {
        lang: Some("rust".into()),
        path: Some("*.rs".into()),
        limit: 1,
        ..Default::default()
    };
    assert_eq!(search::run(&db, "needle", &opts)?[0].line, 2);
    opts.offset = 1;
    assert_eq!(search::run(&db, "needle", &opts)?[0].line, 3);
    opts.offset = 0;
    opts.case_sensitive = true;
    assert_eq!(search::run(&db, "Needle", &opts)?[0].line, 1);
    assert_eq!(search::run(&db, "x+", &opts)?[0].line, 4);
    opts.regex = true;
    assert_eq!(search::run(&db, "^need.*", &opts)?[0].line, 2);
    assert!(search::run(&db, "[", &opts).is_err());
    db.execute("DELETE FROM lines WHERE line=2", [])?;
    assert!(indexer::check(&db, root).is_err());
    Ok(())
}

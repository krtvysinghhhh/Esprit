use anyhow::{ensure, Result};
use rusqlite::{Connection, OpenFlags};

pub(crate) fn connect(create: bool) -> Result<Connection> {
    let dir = esprit_config::state_dir()?;
    let file = dir.join("index.db");
    let db = if create {
        esprit_config::open_store(&file)?
    } else {
        Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?
    };
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA temp_store=FILE; PRAGMA cache_size=-4096;")?;
    let version = validate(&db)?;
    ensure!(
        create || version > 0,
        "uninitialized index; run esprit index"
    );
    Ok(db)
}

fn validate(db: &Connection) -> Result<i64> {
    let version = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?;
    ensure!(
        (0..=3).contains(&version),
        "unsupported index schema {version}; upgrade Esprit"
    );
    if version == 0 {
        ensure!(
            db.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get::<_, usize>(0)
            )? == 0,
            "unversioned nonempty index; refusing to overwrite"
        );
    } else {
        for sql in [
            "SELECT path,size,mtime,content_hash,language FROM files",
            "SELECT source,target,kind FROM graph_edges",
            "SELECT id,path,line,text FROM lines",
            "SELECT rowid,text FROM line_fts",
        ] {
            db.prepare(sql)?;
        }
        ensure!(db.query_row("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND tbl_name='lines' AND name IN ('line_insert','line_delete')",[],|r|r.get::<_,usize>(0))?==2,"missing FTS synchronization triggers");
        if version >= 2 {
            db.prepare("SELECT path,data FROM rust_syntax")?;
        }
        if version == 3 {
            db.prepare("SELECT path,size,mtime_ns,dev,ino FROM files")?;
        }
    }
    Ok(version)
}

pub(crate) fn open_database() -> Result<Connection> {
    let db = connect(true)?;
    match db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? {
        0..=2 => {
            db.pragma_update(None, "journal_mode", "WAL")?;
            init(&db)?;
        }
        3 => (),
        _ => anyhow::bail!("newer index schema; upgrade Esprit before opening this workspace"),
    }
    Ok(db)
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    // v3 fast-path columns on pre-existing files tables.
    let mut alters = String::new();
    let mut stmt = db.prepare("PRAGMA table_info(files)")?;
    let mut columns = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        columns.push(row.get::<_, String>(1)?);
    }
    drop(rows);
    drop(stmt);
    if !columns.is_empty() {
        for col in ["mtime_ns", "dev", "ino"] {
            if !columns.iter().any(|c| c == col) {
                alters.push_str(&format!("ALTER TABLE files ADD COLUMN {col} INTEGER;\n"));
            }
        }
    }
    db.execute_batch(&format!(
        "
    PRAGMA foreign_keys=ON;
    BEGIN IMMEDIATE;
    {alters}
    CREATE TABLE IF NOT EXISTS files(
        path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL DEFAULT 0,
        content_hash TEXT, language TEXT, mtime_ns INTEGER, dev INTEGER, ino INTEGER
    );"
    ))?;
    db.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS graph_edges(
        source TEXT NOT NULL,target TEXT NOT NULL,kind TEXT NOT NULL, UNIQUE(source,target,kind)
    );
    CREATE TABLE IF NOT EXISTS lines(
        id INTEGER PRIMARY KEY, path TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
        line INTEGER NOT NULL, text TEXT NOT NULL, UNIQUE(path,line)
    );
    CREATE VIRTUAL TABLE IF NOT EXISTS line_fts USING fts5(
        text,content='lines',content_rowid='id',tokenize='trigram'
    );
    CREATE TRIGGER IF NOT EXISTS line_insert AFTER INSERT ON lines BEGIN
        INSERT INTO line_fts(rowid,text) VALUES(new.id,new.text);
    END;
    CREATE TRIGGER IF NOT EXISTS line_delete AFTER DELETE ON lines BEGIN
        INSERT INTO line_fts(line_fts,rowid,text) VALUES('delete',old.id,old.text);
    END;
    CREATE TABLE IF NOT EXISTS rust_syntax(
        path TEXT PRIMARY KEY REFERENCES files(path) ON DELETE CASCADE,
        data TEXT NOT NULL
    );
    PRAGMA user_version=3;
    COMMIT;",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_partial_and_future_indexes_and_migrate_v1() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE files(path TEXT)")?;
        assert!(validate(&db).is_err());
        db.pragma_update(None, "user_version", 2)?;
        assert!(validate(&db).is_err());
        let db = Connection::open_in_memory()?;
        init(&db)?;
        db.execute_batch("DROP TABLE rust_syntax; PRAGMA user_version=1")?;
        assert_eq!(validate(&db)?, 1);
        init(&db)?;
        assert_eq!(validate(&db)?, 3);
        db.pragma_update(None, "user_version", 99)?;
        assert!(validate(&db).is_err());
        Ok(())
    }
}

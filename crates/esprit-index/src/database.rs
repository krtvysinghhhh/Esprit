use anyhow::Result;
use rusqlite::{Connection, OpenFlags};

pub(crate) fn connect(create: bool) -> Result<Connection> {
    let dir = esprit_config::state_dir()?;
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create {
        std::fs::create_dir_all(&dir)?;
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Connection::open_with_flags(dir.join("index.db"), flags)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA temp_store=FILE; PRAGMA cache_size=-4096;")?;
    Ok(db)
}

pub(crate) fn open_database() -> Result<Connection> {
    let db = connect(true)?;
    if db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? == 0 {
        db.pragma_update(None, "journal_mode", "WAL")?;
        init(&db)?;
    }
    Ok(db)
}

pub(crate) fn init(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
    PRAGMA foreign_keys=ON;
    BEGIN IMMEDIATE;
    CREATE TABLE IF NOT EXISTS files(
        path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL DEFAULT 0,
        content_hash TEXT, language TEXT
    );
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
    PRAGMA user_version=1;
    COMMIT;",
    )?;
    Ok(())
}

#![forbid(unsafe_code)]
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};

fn db() -> Result<Connection> {
    let conn = esprit_config::open_store(&esprit_config::state_dir()?.join("memory.db"))?;
    conn.busy_timeout(std::time::Duration::from_secs(3))?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS memory(
             id        INTEGER PRIMARY KEY,
             session   TEXT    NOT NULL DEFAULT 'default',
             question  TEXT    NOT NULL,
             answer    TEXT    NOT NULL,
             parent_id INTEGER,
             created_at INTEGER NOT NULL DEFAULT(unixepoch())
         );",
    )?;
    if !conn
        .prepare("SELECT * FROM memory LIMIT 0")?
        .column_names()
        .contains(&"parent_id")
    {
        conn.execute("ALTER TABLE memory ADD COLUMN parent_id INTEGER", [])?;
    }
    Ok(conn)
}

/// Persist a question/answer pair for the given session.
pub fn remember(question: &str, answer: &str) -> Result<()> {
    remember_session("default", question, answer)
}

/// Persist a question/answer pair tagged with a session name.
pub fn remember_session(session: &str, question: &str, answer: &str) -> Result<()> {
    remember_branch(session, question, answer, None)?;
    Ok(())
}

/// Recall the most recent `limit` exchanges (newest first) for the default session.
pub fn recall(limit: usize) -> Result<Vec<(String, String)>> {
    recall_session("default", limit)
}

/// Recall the most recent `limit` exchanges for a named session.
pub fn recall_session(session: &str, limit: usize) -> Result<Vec<(String, String)>> {
    let conn = db()?;
    let mut stmt = conn.prepare(
        "SELECT question, answer
         FROM memory
         WHERE session = ?1
         ORDER BY id DESC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![session, limit.min(100)], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Erase all memory for the default session.
pub fn clear() -> Result<usize> {
    clear_session("default")
}

/// Erase all memory for a named session.
pub fn clear_session(session: &str) -> Result<usize> {
    Ok(db()?.execute("DELETE FROM memory WHERE session=?1", [session])?)
}

/// Total number of stored exchanges.
pub fn count() -> Result<i64> {
    let conn = db()?;
    Ok(conn.query_row("SELECT COUNT(*) FROM memory", [], |r| r.get(0))?)
}

/// Branch a session from a specific parent ID
pub fn remember_branch(
    session: &str,
    question: &str,
    answer: &str,
    parent_id: Option<i64>,
) -> Result<i64> {
    for field in [session, question, answer] {
        ensure!(field.len() <= 16384, "memory field too long");
        let lower = field.to_lowercase();
        ensure!(
            ![
                "private key",
                "password=",
                "password:",
                "secret=",
                "token=",
                "api_key",
                "api-key",
                "bearer ",
                "ghp_",
                "github_pat_",
                "sk-",
                "akia"
            ]
            .iter()
            .any(|s| lower.contains(s)),
            "refusing possible secret"
        );
    }
    let conn = db()?;
    conn.execute(
        "INSERT INTO memory(session,question,answer,parent_id) VALUES(?1,?2,?3,?4)",
        params![session, question, answer, parent_id],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Retrieve the specific lineage of a conversation branch
pub fn recall_lineage(tail_id: i64, limit: usize) -> Result<Vec<(String, String)>> {
    let conn = db()?;
    let mut lineage = Vec::new();
    let mut current = Some(tail_id);

    for _ in 0..limit.min(100) {
        if let Some(id) = current {
            let mut stmt =
                conn.prepare("SELECT question, answer, parent_id FROM memory WHERE id = ?1")?;
            let mut iter = stmt.query_map([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })?;

            if let Some((q, a, parent)) = iter.next().transpose()? {
                lineage.push((q, a));
                current = parent;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    lineage.reverse(); // Newest last for chronological lineage
    Ok(lineage)
}

#[derive(serde::Serialize)]
pub struct Entry {
    id: i64,
    session: String,
    question: String,
    answer: String,
    created_at: i64,
}

pub fn search(text: &str, offset: usize, limit: usize) -> Result<Vec<Entry>> {
    let conn = db()?;
    let mut stmt=conn.prepare("SELECT id,session,question,answer,created_at FROM memory
        WHERE instr(lower(question || char(10) || answer),lower(?))>0 ORDER BY id DESC LIMIT ? OFFSET ?")?;
    let rows = stmt.query_map(params![text, limit.min(100), offset], |r| {
        Ok(Entry {
            id: r.get(0)?,
            session: r.get(1)?,
            question: r.get(2)?,
            answer: r.get(3)?,
            created_at: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn forget(id: i64) -> Result<usize> {
    Ok(db()?.execute("DELETE FROM memory WHERE id=?", [id])?)
}
pub fn clear_all() -> Result<usize> {
    Ok(db()?.execute("DELETE FROM memory", [])?)
}

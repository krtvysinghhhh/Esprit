#![forbid(unsafe_code)]
//! Workspace-scoped memory, encrypted at rest with XChaCha20-Poly1305.
//! The 256-bit key lives in the OS credential store (Keychain / Secret
//! Service / Credential Manager), never beside the database. Plaintext mode
//! exists only under the explicit ESPRIT_ALLOW_PLAINTEXT_MEMORY=1 opt-in.

use anyhow::{bail, ensure, Context, Result};
use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use rusqlite::{params, Connection};

enum KeyMode {
    Plaintext,
    Encrypted([u8; 32]),
}

fn key_mode() -> Result<KeyMode> {
    if std::env::var("ESPRIT_ALLOW_PLAINTEXT_MEMORY").as_deref() == Ok("1") {
        return Ok(KeyMode::Plaintext);
    }
    let entry = keyring::Entry::new("esprit", "memory-v1").context(
        "OS credential store unavailable; set ESPRIT_ALLOW_PLAINTEXT_MEMORY=1 to opt into plaintext memory explicitly",
    )?;
    match entry.get_password() {
        Ok(hex) => {
            let bytes = decode_hex(&hex).context("stored memory key is corrupt")?;
            ensure!(bytes.len() == 32, "stored memory key has wrong length");
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            Ok(KeyMode::Encrypted(key))
        }
        Err(keyring::Error::NoEntry) => {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key)?;
            entry
                .set_password(&encode_hex(&key))
                .context("could not store memory key in OS credential store")?;
            Ok(KeyMode::Encrypted(key))
        }
        Err(e) => Err(e).context(
            "OS credential store unavailable; set ESPRIT_ALLOW_PLAINTEXT_MEMORY=1 to opt into plaintext memory explicitly",
        ),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_hex(hex: &str) -> Result<Vec<u8>> {
    ensure!(hex.len().is_multiple_of(2), "odd hex length");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(anyhow::Error::from))
        .collect()
}

fn encrypt(key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut nonce = [0u8; 24];
    getrandom::fill(&mut nonce)?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce_ref = XNonce::try_from(nonce.as_slice()).unwrap();
    let ciphertext = cipher
        .encrypt(&nonce_ref, plaintext)
        .map_err(|_| anyhow::anyhow!("memory encryption failed"))?;
    let mut out = nonce.to_vec();
    out.extend(ciphertext);
    Ok(out)
}

fn decrypt(key: &[u8; 32], blob: &[u8]) -> Result<String> {
    ensure!(
        blob.len() > 24,
        "memory integrity check failed (truncated record)"
    );
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce_ref = XNonce::try_from(&blob[..24]).context("bad nonce length")?;
    let plain = cipher
        .decrypt(&nonce_ref, &blob[24..])
        .map_err(|_| anyhow::anyhow!("memory integrity check failed (wrong key or corruption)"))?;
    Ok(String::from_utf8(plain).context("decrypted memory is not UTF-8")?)
}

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
    let columns: Vec<String> = conn
        .prepare("SELECT * FROM memory LIMIT 0")?
        .column_names()
        .iter()
        .map(|s| s.to_string())
        .collect();
    for (name, ddl) in [
        (
            "parent_id",
            "ALTER TABLE memory ADD COLUMN parent_id INTEGER",
        ),
        (
            "encrypted",
            "ALTER TABLE memory ADD COLUMN encrypted INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "enc_question",
            "ALTER TABLE memory ADD COLUMN enc_question BLOB",
        ),
        (
            "enc_answer",
            "ALTER TABLE memory ADD COLUMN enc_answer BLOB",
        ),
    ] {
        if !columns.iter().any(|c| c == name) {
            conn.execute(ddl, [])?;
        }
    }
    migrate_plaintext(&conn)?;
    Ok(conn)
}

/// Encrypt legacy plaintext rows in one transaction when a real key is in use.
fn migrate_plaintext(conn: &Connection) -> Result<()> {
    let KeyMode::Encrypted(key) = key_mode()? else {
        return Ok(());
    };
    let legacy: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memory WHERE encrypted=0 AND (question<>'' OR answer<>'')",
        [],
        |r| r.get(0),
    )?;
    if legacy == 0 {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    let mut rows = tx.prepare(
        "SELECT id,question,answer FROM memory WHERE encrypted=0 AND (question<>'' OR answer<>'')",
    )?;
    let pending: Vec<(i64, String, String)> = rows
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    drop(rows);
    for (id, q, a) in pending {
        tx.execute(
            "UPDATE memory SET enc_question=?1,enc_answer=?2,question='',answer='',encrypted=1 WHERE id=?3",
            params![encrypt(&key, q.as_bytes())?, encrypt(&key, a.as_bytes())?, id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

struct Row {
    id: i64,
    session: String,
    question: String,
    answer: String,
    parent_id: Option<i64>,
    created_at: i64,
}

fn resolve(
    encrypted: i64,
    question: String,
    answer: String,
    enc_q: Option<Vec<u8>>,
    enc_a: Option<Vec<u8>>,
) -> Result<(String, String)> {
    if encrypted == 0 {
        return Ok((question, answer));
    }
    let KeyMode::Encrypted(key) = key_mode()? else {
        bail!("encrypted memory cannot be read in plaintext mode; unset ESPRIT_ALLOW_PLAINTEXT_MEMORY or use the credential store");
    };
    Ok((
        decrypt(
            &key,
            enc_q.as_deref().context("missing encrypted question")?,
        )?,
        decrypt(&key, enc_a.as_deref().context("missing encrypted answer")?)?,
    ))
}

const SELECT_ALL: &str = "SELECT id,session,question,answer,parent_id,created_at,encrypted,enc_question,enc_answer FROM memory";

fn collect_rows(stmt: &mut rusqlite::Statement, params: impl rusqlite::Params) -> Result<Vec<Row>> {
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_from(row)?);
    }
    Ok(out)
}

fn row_from(r: &rusqlite::Row) -> Result<Row> {
    let encrypted: i64 = r.get(6)?;
    let (question, answer) = resolve(encrypted, r.get(2)?, r.get(3)?, r.get(7)?, r.get(8)?)?;
    Ok(Row {
        id: r.get(0)?,
        session: r.get(1)?,
        question,
        answer,
        parent_id: r.get(4)?,
        created_at: r.get(5)?,
    })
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
    let mut stmt = conn.prepare(&format!(
        "{SELECT_ALL} WHERE session = ?1 ORDER BY id DESC LIMIT ?2"
    ))?;
    let rows = collect_rows(&mut stmt, params![session, limit.min(100)])?;
    Ok(rows.into_iter().map(|r| (r.question, r.answer)).collect())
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
    match key_mode()? {
        KeyMode::Plaintext => {
            conn.execute(
                "INSERT INTO memory(session,question,answer,parent_id,encrypted) VALUES(?1,?2,?3,?4,0)",
                params![session, question, answer, parent_id],
            )?;
        }
        KeyMode::Encrypted(key) => {
            conn.execute(
                "INSERT INTO memory(session,question,answer,parent_id,encrypted,enc_question,enc_answer) VALUES(?1,'','',?2,1,?3,?4)",
                params![
                    session,
                    parent_id,
                    encrypt(&key, question.as_bytes())?,
                    encrypt(&key, answer.as_bytes())?
                ],
            )?;
        }
    }
    Ok(conn.last_insert_rowid())
}

/// Retrieve the specific lineage of a conversation branch
pub fn recall_lineage(tail_id: i64, limit: usize) -> Result<Vec<(String, String)>> {
    let conn = db()?;
    let mut lineage = Vec::new();
    let mut current = Some(tail_id);

    for _ in 0..limit.min(100) {
        if let Some(id) = current {
            let mut stmt = conn.prepare(&format!("{SELECT_ALL} WHERE id = ?1"))?;
            let found = collect_rows(&mut stmt, [id])?;
            if let Some(row) = found.into_iter().next() {
                current = row.parent_id;
                lineage.push((row.question, row.answer));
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

/// Decrypt-then-filter search (bounded scan). Plaintext never reaches SQL.
pub fn search(text: &str, offset: usize, limit: usize) -> Result<Vec<Entry>> {
    let conn = db()?;
    let mut stmt = conn.prepare(&format!("{SELECT_ALL} ORDER BY id DESC LIMIT 5000"))?;
    let rows = collect_rows(&mut stmt, [])?;
    let needle = text.to_lowercase();
    let mut out = Vec::new();
    for row in rows {
        if row.question.to_lowercase().contains(&needle)
            || row.answer.to_lowercase().contains(&needle)
        {
            out.push(Entry {
                id: row.id,
                session: row.session,
                question: row.question,
                answer: row.answer,
                created_at: row.created_at,
            });
        }
    }
    Ok(out.into_iter().skip(offset).take(limit.min(100)).collect())
}

pub fn forget(id: i64) -> Result<usize> {
    Ok(db()?.execute("DELETE FROM memory WHERE id=?", [id])?)
}
pub fn clear_all() -> Result<usize> {
    Ok(db()?.execute("DELETE FROM memory", [])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_roundtrip_and_tamper_detection() -> Result<()> {
        let key = [7u8; 32];
        let blob = encrypt(&key, b"hello memory")?;
        assert_eq!(decrypt(&key, &blob)?, "hello memory");
        let wrong = [9u8; 32];
        assert!(decrypt(&wrong, &blob).is_err());
        let mut tampered = blob.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(decrypt(&key, &tampered).is_err());
        assert!(decrypt(&key, &blob[..10]).is_err());
        // Distinct nonces per record.
        assert_ne!(encrypt(&key, b"x")?, encrypt(&key, b"x")?);
        Ok(())
    }

    #[test]
    fn encrypted_storage_roundtrip_or_actionable_keyring_error() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::env::set_var("ESPRIT_HOME", dir.path());
        std::env::remove_var("ESPRIT_ALLOW_PLAINTEXT_MEMORY");
        match remember("fixture question", "fixture answer") {
            Ok(()) => {
                assert_eq!(
                    recall(1)?,
                    vec![("fixture question".to_string(), "fixture answer".to_string())]
                );
                // At rest: no plaintext question/answer columns.
                let conn = db()?;
                let (q, enc): (String, i64) = conn.query_row(
                    "SELECT question,encrypted FROM memory ORDER BY id DESC LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                assert_eq!((q.as_str(), enc), ("", 1));
            }
            Err(e) => {
                // Headless environments without a secret service must fail
                // with an actionable message, never silently store plaintext.
                assert!(
                    format!("{e:#}").contains("credential store"),
                    "unexpected error: {e:#}"
                );
            }
        }
        std::env::remove_var("ESPRIT_HOME");
        Ok(())
    }

    #[test]
    fn hex_roundtrip() -> Result<()> {
        assert_eq!(decode_hex(&encode_hex(&[0, 15, 255]))?, vec![0, 15, 255]);
        assert!(decode_hex("zz").is_err());
        Ok(())
    }
}

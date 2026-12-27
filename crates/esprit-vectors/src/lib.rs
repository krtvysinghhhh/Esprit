#![forbid(unsafe_code)]
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use std::{fs, path::Path};

const MAX_DIM: usize = 16_384;
const MAX_KEY: usize = 4096;
const MAX_JSON: usize = MAX_DIM * 32;
const MAX_RESULTS: usize = 256;

fn db() -> Result<Connection> {
    open(&esprit_config::state_dir()?)
}

fn open(dir: &Path) -> Result<Connection> {
    fs::create_dir_all(dir)?;
    let path = dir.canonicalize()?.join("vectors.db");
    match fs::symlink_metadata(&path) {
        Ok(meta) => ensure!(meta.is_file(), "Expected a regular vector database"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let c = esprit_config::open_store(&path)?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         CREATE TABLE IF NOT EXISTS vectors(
             id        INTEGER PRIMARY KEY,
             key       TEXT    UNIQUE NOT NULL,
             embedding TEXT    NOT NULL
         );
         CREATE TABLE IF NOT EXISTS semantic_chunks(
             id INTEGER PRIMARY KEY,
             model TEXT NOT NULL,
             key TEXT UNIQUE NOT NULL,
             embedding TEXT NOT NULL
         );",
    )?;
    Ok(c)
}

fn valid_key(key: &str) -> bool {
    key.len() <= MAX_KEY && !key.trim().is_empty() && !key.contains('\0')
}

fn valid(v: &[f32]) -> bool {
    v.len() <= MAX_DIM && v.iter().all(|x| x.is_finite()) && v.iter().any(|&x| x != 0.0)
}

fn parse(raw: &str) -> Result<Vec<f32>> {
    ensure!(raw.len() <= MAX_JSON, "Oversized vector");
    let v: Vec<f32> = serde_json::from_str(raw)?;
    ensure!(valid(&v), "Invalid stored vector");
    Ok(v)
}

pub fn store(key: &str, v: &[f32]) -> Result<()> {
    ensure!(valid_key(key), "Invalid vector key");
    ensure!(
        valid(v),
        "Expected a finite, nonzero vector of at most {MAX_DIM} dimensions"
    );
    db()?.execute(
        "INSERT OR REPLACE INTO vectors(key,embedding) VALUES(?1,?2)",
        params![key, serde_json::to_string(v)?],
    )?;
    Ok(())
}

pub fn load(key: &str) -> Result<Option<Vec<f32>>> {
    ensure!(valid_key(key), "Invalid vector key");
    let c = db()?;
    let mut s = c.prepare("SELECT embedding FROM vectors WHERE key=?1")?;
    let mut rows = s.query([key])?;
    if let Some(row) = rows.next()? {
        return Ok(Some(parse(row.get_ref(0)?.as_str()?)?));
    }
    Ok(None)
}

/// Incompatible or invalid inputs score zero. Accumulate in f64 to avoid f32 overflow.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || !valid(a) || !valid(b) {
        return 0.0;
    }
    similarity(a, b)
}

fn similarity(a: &[f32], b: &[f32]) -> f32 {
    let (mut dot, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (f64::from(x), f64::from(y));
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    (dot / (aa * bb).sqrt()).clamp(-1.0, 1.0) as f32
}

/// Exact streaming scan, retaining at most 256 results. Equal scores sort by key.
pub fn nearest(query: &[f32], k: usize) -> Result<Vec<(String, f32)>> {
    if k == 0 {
        return Ok(Vec::new());
    }
    ensure!(valid(query), "Invalid query vector");
    search(&db()?, query, k)
}

fn search(c: &Connection, query: &[f32], k: usize) -> Result<Vec<(String, f32)>> {
    let k = k.min(MAX_RESULTS);
    let mut best: Vec<(String, f32)> = Vec::with_capacity(k);
    let mut stmt = c.prepare("SELECT key, embedding FROM vectors")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (Ok(key), Ok(raw)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_str()) else {
            continue;
        };
        if !valid_key(key) {
            continue;
        }
        let Ok(v) = parse(raw) else { continue };
        if v.len() != query.len() {
            continue;
        }
        let score = similarity(query, &v);
        let index =
            best.partition_point(|(name, s)| *s > score || (*s == score && name.as_str() < key));
        if index < k {
            if best.len() == k {
                best.pop();
            }
            best.insert(index, (key.to_owned(), score));
        }
    }
    Ok(best)
}

/// Replace only the semantic index. Failed producers roll back the entire rebuild.
pub fn replace_chunks(
    model: &str,
    produce: impl FnOnce(&mut dyn FnMut(&str, &[f32]) -> Result<()>) -> Result<()>,
) -> Result<usize> {
    replace_in(&mut db()?, model, produce)
}

fn replace_in(
    conn: &mut Connection,
    model: &str,
    produce: impl FnOnce(&mut dyn FnMut(&str, &[f32]) -> Result<()>) -> Result<()>,
) -> Result<usize> {
    ensure!(valid_key(model), "Invalid model fingerprint");
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM semantic_chunks", [])?;
    let mut count = 0;
    let mut dimension = None;
    {
        let mut insert =
            tx.prepare("INSERT INTO semantic_chunks(model,key,embedding) VALUES(?,?,?)")?;
        produce(&mut |key, vector| {
            ensure!(valid_key(key) && valid(vector), "Invalid semantic chunk");
            ensure!(
                *dimension.get_or_insert(vector.len()) == vector.len(),
                "Embedding dimensions changed"
            );
            insert.execute(params![model, key, serde_json::to_string(vector)?])?;
            count += 1;
            Ok(())
        })?;
    }
    tx.commit()?;
    Ok(count)
}

/// Stream one consistent snapshot in producer order, rejecting incompatible rows.
pub fn visit_chunks(
    model: &str,
    dimension: usize,
    visit: impl FnMut(&str, &[f32]) -> Result<()>,
) -> Result<()> {
    visit_in(&db()?, model, dimension, visit)
}

fn visit_in(
    conn: &Connection,
    model: &str,
    dimension: usize,
    mut visit: impl FnMut(&str, &[f32]) -> Result<()>,
) -> Result<()> {
    let mut stmt = conn.prepare("SELECT model,key,embedding FROM semantic_chunks ORDER BY id")?;
    let mut rows = stmt.query([])?;
    let mut found = false;
    while let Some(row) = rows.next()? {
        ensure!(
            row.get_ref(0)?.as_str()? == model,
            "Embedding model changed; rebuild semantic index"
        );
        let key = row.get_ref(1)?.as_str()?;
        let vector = parse(row.get_ref(2)?.as_str()?)?;
        ensure!(
            valid_key(key) && vector.len() == dimension,
            "Invalid semantic chunk or dimension"
        );
        visit(key, &vector)?;
        found = true;
    }
    ensure!(found, "No semantic chunks; rebuild semantic index");
    Ok(())
}

/// Number of current semantic chunks, excluding legacy unscoped keys.
pub fn count() -> Result<i64> {
    let conn = db()?;
    Ok(conn.query_row("SELECT COUNT(*) FROM semantic_chunks", [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chunk_replacement_is_atomic_and_checks_model() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut c = open(dir.path())?;
        replace_in(&mut c, "m", |put| put("old", &[1.]))?;
        assert!(replace_in(&mut c, "m", |put| {
            put("new", &[1.])?;
            put("invalid", &[1., 2.])
        })
        .is_err());
        visit_in(&c, "m", 1, |key, _| {
            assert_eq!(key, "old");
            Ok(())
        })?;
        assert!(visit_in(&c, "changed", 1, |_, _| Ok(())).is_err());
        replace_in(&mut c, "m", |put| put("new", &[2.]))?;
        visit_in(&c, "m", 1, |key, _| {
            assert_eq!(key, "new");
            Ok(())
        })
    }
    #[test]
    fn rejects_invalid_inputs_before_opening_state() {
        for v in [
            vec![],
            vec![0.],
            vec![f32::NAN],
            vec![f32::INFINITY],
            vec![1.; MAX_DIM + 1],
        ] {
            assert!(store("a", &v).is_err());
            assert!(nearest(&v, 1).is_err());
            assert_eq!(cosine(&v, &v), 0.0);
        }
        assert!(store(" ", &[1.]).is_err());
        assert!(load("a\0b").is_err());
        assert!(nearest(&[1.], 0).unwrap().is_empty());
        assert_eq!(cosine(&[f32::MAX], &[-f32::MAX]), -1.0);
    }

    #[test]
    fn isolated_ranked_results_skip_bad_rows_and_bound_k() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let a = open(&dir.path().join("a"))?;
        let b = open(&dir.path().join("b"))?;
        a.execute_batch("INSERT INTO vectors(key,embedding) VALUES ('z','[1]'),('b','[-1]'),('a','[-1]'),('bad','oops'),('zero','[0]'),('wrong','[1,2]')")?;
        assert!(search(&b, &[1.], 1)?.is_empty());
        assert_eq!(
            search(&a, &[1.], 10)?,
            vec![("z".into(), 1.), ("a".into(), -1.), ("b".into(), -1.)]
        );
        for i in 0..MAX_RESULTS {
            a.execute(
                "INSERT INTO vectors(key,embedding) VALUES(?1,'[1]')",
                [i.to_string()],
            )?;
        }
        assert_eq!(search(&a, &[1.], usize::MAX)?.len(), MAX_RESULTS);
        assert_eq!(search(&a, &[1.], 1)?[0].0, "0");
        Ok(())
    }
}

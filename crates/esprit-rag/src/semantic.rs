//! Explicit, offline semantic indexing. Only fingerprints and vectors are persisted
//! alongside workspace-relative paths and byte offsets.
use super::Evidence;
use anyhow::{ensure, Context, Result};
use esprit_utils::sha256;
use std::{fs::File, io::Read};

const CHUNK_BYTES: usize = 1024;
const CANDIDATES: usize = 32;

// Version the encoding, chunk policy and task prefixes together. Hash fixed-size
// blocks so a multi-GB model never needs to be read into memory in one piece.
fn fingerprint(mut reader: impl Read) -> Result<String> {
    let mut digest = String::from("semantic-v1");
    let mut block = vec![0; 1024 * 1024];
    loop {
        let mut used = 0;
        while used < block.len() {
            let n = reader.read(&mut block[used..])?;
            if n == 0 {
                break;
            }
            used += n;
        }
        if used == 0 {
            break;
        }
        digest = sha256(format!("{digest}{}", sha256(&block[..used])));
    }
    Ok(digest)
}

fn model_id() -> Result<String> {
    let path = esprit_models::active_embed_path()?;
    ensure!(
        esprit_embeddings::is_available(),
        "Native embeddings unavailable; enable the native feature"
    );
    fingerprint(File::open(path)?)
}

fn vector(model: &str, text: &str) -> Result<Vec<f32>> {
    esprit_embeddings::embed_for_model(text, model)?.context("Local embedding model unavailable")
}

// Prefer whole lines, splitting oversized lines only at UTF-8 boundaries.
fn chunks(source: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    std::iter::from_fn(move || {
        while offset < source.len() {
            let start = offset;
            let mut end = (start + CHUNK_BYTES).min(source.len());
            while !source.is_char_boundary(end) {
                end -= 1;
            }
            if let Some((i, _)) = source[start..end].match_indices('\n').take(24).last() {
                end = start + i + 1;
            }
            offset = end;
            let text = &source[start..end];
            if !text.trim().is_empty() {
                return Some((start, text));
            }
        }
        None
    })
}

fn walk(strict: bool, mut visit: impl FnMut(&str, &str) -> Result<()>) -> Result<()> {
    for file in esprit_index::all_files()? {
        let path = file.path.to_str().context("Non-UTF-8 indexed path")?;
        let Some(source) = esprit_index::fresh_source(path)? else {
            ensure!(!strict, "Stale indexed file: {path}");
            continue;
        };
        let hash = sha256(&source);
        for (offset, text) in chunks(&source) {
            let key = serde_json::to_string(&(path, &hash, offset))?;
            visit(&key, text)?;
        }
    }
    Ok(())
}

/// Atomically replace the workspace's semantic index, pruning stale chunks.
pub fn rebuild() -> Result<usize> {
    let model = model_id()?;
    esprit_vectors::replace_chunks(&model, |put| {
        walk(false, |key, text| {
            let embedding = vector(&model, &format!("search_document: {text}"))?;
            put(key, &embedding)
        })?;
        ensure!(
            model_id()? == model,
            "Embedding model changed during rebuild"
        );
        Ok(())
    })
}

/// Compare the complete ordered chunk inventory without retaining source text.
pub fn verify() -> Result<()> {
    let model = model_id()?;
    let dimension = vector(&model, "search_query: dimension check")?.len();
    let mut actual = String::new();
    esprit_vectors::visit_chunks(&model, dimension, |key, _| {
        actual = sha256(format!("{actual}{key}"));
        Ok(())
    })?;
    let mut expected = String::new();
    walk(true, |key, _| {
        expected = sha256(format!("{expected}{key}"));
        Ok(())
    })?;
    ensure!(
        actual == expected,
        "Semantic index is stale or incomplete; rebuild it"
    );
    Ok(())
}

fn evidence(
    path: String,
    fingerprint: String,
    offset: usize,
    source: &str,
    score: f32,
) -> Option<Evidence> {
    if sha256(source) != fingerprint {
        return None;
    }
    let (_, text) = chunks(source).find(|(start, _)| *start == offset)?;
    let start = 1 + source[..offset].bytes().filter(|&b| b == b'\n').count();
    Some(Evidence {
        path,
        fingerprint,
        start,
        end: start + text.lines().count() - 1,
        excerpt: text.trim_end_matches(['\r', '\n']).to_owned(),
        score: score as f64,
        reason: "semantic".into(),
        fresh: true,
    })
}

/// Return only fresh semantic evidence. Callers choose how to handle missing hits.
pub fn search(question: &str) -> Result<Vec<Evidence>> {
    ensure!(
        !question.trim().is_empty() && question.len() <= 1024,
        "Expected a question of 1–1024 bytes"
    );
    let model = model_id()?;
    let query = vector(&model, &format!("search_query: {}", question.trim()))?;
    let mut best: Vec<(String, f32)> = Vec::with_capacity(CANDIDATES);
    esprit_vectors::visit_chunks(&model, query.len(), |key, v| {
        let score = esprit_vectors::cosine(&query, v);
        let i = best.partition_point(|(k, s)| *s > score || (*s == score && k.as_str() < key));
        if i < CANDIDATES {
            if best.len() == CANDIDATES {
                best.pop();
            }
            best.insert(i, (key.to_owned(), score));
        }
        Ok(())
    })?;
    let mut result = Vec::<Evidence>::new();
    let mut remaining = 4799;
    for (key, cosine) in best {
        let (path, hash, offset): (String, String, usize) = serde_json::from_str(&key)?;
        if result.iter().filter(|e| e.path == path).count() >= 2 {
            continue;
        }
        let Some(source) = esprit_index::fresh_source(&path)? else {
            continue;
        };
        let Some(hit) = evidence(path, hash, offset, &source, cosine) else {
            continue;
        };
        let cost = serde_json::to_vec(&hit)?.len() + 1;
        if cost <= remaining {
            remaining -= cost;
            result.push(hit);
        }
        if remaining < 128 || result.len() == 8 {
            break;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chunks_preserve_utf8_and_line_numbers() {
        let text = format!("first\n{}\nlast", "界".repeat(500));
        let pieces: Vec<_> = chunks(&text).collect();
        assert!(pieces.iter().all(|(_, s)| s.len() <= CHUNK_BYTES));
        assert_eq!(pieces.iter().map(|(_, s)| *s).collect::<String>(), text);
        let offset = pieces.last().unwrap().0;
        let hit = evidence("a".into(), sha256(&text), offset, &text, 0.5).unwrap();
        assert_eq!((hit.start, hit.end, hit.excerpt.as_str()), (3, 3, "last"));
        assert!(evidence("a".into(), sha256("old"), offset, &text, 0.5).is_none());
        assert!(evidence("a".into(), sha256(&text), usize::MAX, &text, 0.5).is_none());
        assert_eq!(chunks(" \n\t").count(), 0);
    }
    #[test]
    fn model_fingerprint_covers_late_changes() -> Result<()> {
        let mut bytes = vec![0; 1024 * 1024 + 1];
        let old = fingerprint(bytes.as_slice())?;
        *bytes.last_mut().unwrap() = 1;
        assert_ne!(old, fingerprint(bytes.as_slice())?);
        Ok(())
    }
}

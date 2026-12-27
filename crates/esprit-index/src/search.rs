use crate::{all_files, content::extract, schema::build};
use anyhow::Result;
use regex::Regex;
use std::{fs, path::PathBuf};
use tantivy::{collector::TopDocs, doc, query::QueryParser, schema::Value, Index, TantivyDocument};

pub fn index_dir(hash: &str) -> Result<PathBuf> {
    let dir = crate::workspace::workspace_dir(hash)?.join("tantivy");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn rebuild_search_index() -> Result<()> {
    let hash = crate::workspace::get_workspace_hash();
    let root = crate::workspace::workspace_dir(&hash)?;
    let dir = root.join("tantivy");
    let tmp = root.join("tantivy.tmp");
    let backup = root.join("tantivy.old");

    if tmp.exists() {
        fs::remove_dir_all(&tmp)?;
    }
    fs::create_dir_all(&tmp)?;

    let (schema, fields) = build();
    let index = Index::create_in_dir(&tmp, schema)?;
    let mut writer = index.writer(50_000_000)?;

    let files = all_files()?;
    for file in &files {
        let filename = file.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        writer.add_document(doc!(
            fields.path => file.path.to_string_lossy().to_string(),
            fields.name => filename.to_string(),
            fields.content => extract(&file.path),
        ))?;
    }
    writer.commit()?;
    drop(writer);
    drop(index);

    // Swap the freshly built index into place, keeping the old one as a
    // rollback point until the rename succeeds.
    if backup.exists() {
        fs::remove_dir_all(&backup)?;
    }
    if dir.exists() {
        fs::rename(&dir, &backup)?;
    }
    if let Err(e) = fs::rename(&tmp, &dir) {
        if backup.exists() {
            let _ = fs::rename(&backup, &dir);
        }
        return Err(e.into());
    }
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }

    println!("Indexed {} files in workspace.", files.len());
    Ok(())
}

pub fn search(query: &str) -> Result<Vec<String>> {
    let hash = crate::workspace::get_workspace_hash();
    search_in_dir(&index_dir(&hash)?, query)
}

pub fn search_all_workspaces(query: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    if let Ok(workspaces) = crate::workspace::all_workspaces() {
        for w in workspaces {
            let dir = w.join("tantivy");
            if dir.exists() {
                if let Ok(mut results) = search_in_dir(&dir, query) {
                    out.append(&mut results);
                }
            }
        }
    }
    // Deduplicate
    out.sort();
    out.dedup();
    Ok(out)
}

/// Search indexed files with a regular expression against paths and content.
pub fn search_regex(pattern: &str) -> Result<Vec<String>> {
    let re = Regex::new(pattern)?;
    let paths = all_files()?
        .into_iter()
        .map(|f| f.path.to_string_lossy().into_owned());
    Ok(match_paths(paths, &re))
}

/// Regex search across every known workspace database.
pub fn search_regex_all(pattern: &str) -> Result<Vec<String>> {
    let re = Regex::new(pattern)?;
    let mut out = Vec::new();
    if let Ok(workspaces) = crate::workspace::all_workspaces() {
        for workspace in workspaces {
            let db = workspace.join("index.db");
            if !db.exists() {
                continue;
            }
            let Ok(conn) = rusqlite::Connection::open(&db) else {
                continue;
            };
            let Ok(mut stmt) = conn.prepare("SELECT path FROM files") else {
                continue;
            };
            let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
                continue;
            };
            out.extend(match_paths(rows.filter_map(std::result::Result::ok), &re));
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn match_paths(paths: impl Iterator<Item = String>, re: &Regex) -> Vec<String> {
    paths
        .filter(|p| {
            if re.is_match(p) {
                return true;
            }
            let text = extract(std::path::Path::new(p));
            re.is_match(&text)
        })
        .collect()
}

fn search_in_dir(dir: &PathBuf, query: &str) -> Result<Vec<String>> {
    let index = Index::open_in_dir(dir)?;
    let schema = index.schema();
    let path = schema.get_field("path")?;
    let name = schema.get_field("name")?;
    let content = schema.get_field("content")?;

    let reader = index.reader()?;
    let searcher = reader.searcher();
    let parser = QueryParser::for_index(&index, vec![name, content]);
    let q = parser.parse_query(query)?;
    let docs = searcher.search(&q, &TopDocs::with_limit(100))?;

    let mut out = Vec::new();
    for (_, addr) in docs {
        let doc: TantivyDocument = searcher.doc(addr)?;
        if let Some(v) = doc.get_first(path) {
            if let Some(s) = v.as_str() {
                out.push(s.to_string());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::match_paths;
    use regex::Regex;
    use std::fs;

    #[test]
    fn regex_matches_paths_and_file_contents() {
        let root = std::env::temp_dir().join(format!("esprit-regex-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let by_name = root.join("needle.rs");
        let by_content = root.join("other.rs");
        let miss = root.join("miss.rs");
        fs::write(&by_name, "fn unrelated() {}").unwrap();
        fs::write(&by_content, "fn needle_in_body() {}").unwrap();
        fs::write(&miss, "fn nothing() {}").unwrap();

        let re = Regex::new("needle").unwrap();
        let paths = [&by_name, &by_content, &miss]
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned());
        let matches = match_paths(paths, &re);
        assert_eq!(matches.len(), 2);
        assert!(matches.iter().any(|p| p.ends_with("needle.rs")));
        assert!(matches.iter().any(|p| p.ends_with("other.rs")));

        fs::remove_dir_all(root).unwrap();
    }
}

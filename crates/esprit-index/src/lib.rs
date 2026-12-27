#![forbid(unsafe_code)]

pub mod graph;
pub mod structure;

/// Reject stale or redirected paths before providing evidence to an inference backend.
pub fn fresh_source(relative: &str) -> anyhow::Result<Option<String>> {
    use std::path::{Component, Path};
    let path = Path::new(relative);
    if !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Ok(None);
    }
    let db = database::connect(false)?;
    let mut query = db.prepare("SELECT content_hash FROM files WHERE path=?")?;
    let Some(hash) = query
        .query_map([relative], |r| r.get::<_, String>(0))?
        .next()
        .transpose()?
    else {
        return Ok(None);
    };
    let path = std::env::current_dir()?.canonicalize()?.join(path);
    if path.canonicalize().ok().as_ref() != Some(&path) {
        return Ok(None);
    }
    Ok(content::read(&path)?.filter(|text| esprit_utils::sha256(text) == hash))
}

mod content;
mod database;
mod indexer;
mod model;
mod query;
mod search;
#[cfg(test)]
mod tests;

pub use indexer::{delete_file, index, insert_file, rename_file, update_file, verify};
pub use model::IndexedFile;
pub use query::{all_files, index_stats, IndexStats};
pub use search::{
    rebuild_search_index, search, search_all_workspaces, search_lines, search_regex,
    search_regex_all, Hit, SearchOptions,
};

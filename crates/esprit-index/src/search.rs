use crate::database;
use anyhow::{ensure, Result};
use regex::RegexBuilder;
use rusqlite::{params, Connection, OpenFlags};
use std::{collections::HashSet, path::Path};

#[derive(Debug, Clone, serde::Serialize)]
pub struct Hit {
    pub id: String,
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub limit: usize,
    pub offset: usize,
    pub lang: Option<String>,
    pub path: Option<String>,
    pub regex: bool,
    pub case_sensitive: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 100,
            offset: 0,
            lang: None,
            path: None,
            regex: false,
            case_sensitive: false,
        }
    }
}

/// Literal substrings use FTS5 trigram BM25. Regex and short literals scan
/// indexed lines in path order. Pagination always follows exact filtering.
pub fn search_lines(query: &str, options: &SearchOptions) -> Result<Vec<Hit>> {
    run(&database::connect(false)?, query, options)
}

pub(crate) fn run(db: &Connection, query: &str, options: &SearchOptions) -> Result<Vec<Hit>> {
    ensure!(
        !query.is_empty() && query.len() <= 4096 && !query.contains('\0'),
        "invalid query length or NUL"
    );
    ensure!(options.limit <= 1000, "limit must be at most 1000");
    let pattern = if options.regex {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    let re = RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .size_limit(2 * 1024 * 1024)
        .dfa_size_limit(2 * 1024 * 1024)
        .build()?;
    let mut hits = Vec::new();
    if options.limit == 0 {
        return Ok(hits);
    }
    let fts = !options.regex && query.chars().count() >= 3;
    let sql = if fts {
        "SELECT l.path,l.line,l.text,f.language FROM line_fts
         JOIN lines l ON l.id=line_fts.rowid JOIN files f ON f.path=l.path
         WHERE line_fts MATCH ?1 AND (?2 IS NULL OR l.path GLOB ?2)
         ORDER BY bm25(line_fts),l.path,l.line"
    } else {
        "SELECT l.path,l.line,l.text,f.language FROM lines l JOIN files f ON f.path=l.path
         WHERE (?2 IS NULL OR l.path GLOB ?2) ORDER BY l.path,l.line"
    };
    let phrase = format!("\"{}\"", query.replace('"', "\"\""));
    let path = options.path.as_ref().map(|s| {
        if s.contains(['*', '?', '[']) {
            s.clone()
        } else {
            format!("*{s}*")
        }
    });
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query(params![phrase, path])?;
    let mut skip = options.offset;
    while let Some(row) = rows.next()? {
        let path = row.get_ref(0)?.as_str()?;
        if let Some(lang) = &options.lang {
            let ext = Path::new(path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if !row.get_ref(3)?.as_str()?.eq_ignore_ascii_case(lang)
                && !ext.eq_ignore_ascii_case(lang)
            {
                continue;
            }
        }
        let text = row.get_ref(2)?.as_str()?;
        if !re.is_match(text) {
            continue;
        }
        if skip > 0 {
            skip -= 1;
            continue;
        }
        let line: usize = row.get(1)?;
        hits.push(Hit {
            id: esprit_utils::sha256(format!("{path}\0{line}\0{text}")),
            path: path.to_owned(),
            line,
            text: text.to_owned(),
        });
        if hits.len() == options.limit {
            break;
        }
    }
    Ok(hits)
}

pub fn rebuild_search_index() -> Result<()> {
    crate::index(".")?;
    database::connect(false)?.execute("INSERT INTO line_fts(line_fts) VALUES('rebuild')", [])?;
    Ok(())
}

fn paths(db: &Connection, query: &str, regex: bool) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    Ok(run(
        db,
        query,
        &SearchOptions {
            regex,
            ..Default::default()
        },
    )?
    .into_iter()
    .map(|hit| hit.path)
    .filter(|p| seen.insert(p.clone()))
    .collect())
}
pub fn search(query: &str) -> Result<Vec<String>> {
    paths(&database::connect(false)?, query, false)
}
pub fn search_regex(query: &str) -> Result<Vec<String>> {
    paths(&database::connect(false)?, query, true)
}

fn across_registered(query: &str, regex: bool) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (_, root, _) in esprit_config::Registry::open()?.list()? {
        let path = Path::new(&root);
        if !path.is_dir() || path.canonicalize()? != path {
            continue;
        }
        let file = esprit_config::workspace_dir(path)?.join("index.db");
        if !file.is_file() {
            continue;
        }
        let db = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        out.extend(
            paths(&db, query, regex)?
                .into_iter()
                .map(|p| Path::new(&root).join(p).to_string_lossy().into_owned()),
        );
    }
    Ok(out)
}
pub fn search_all_workspaces(query: &str) -> Result<Vec<String>> {
    across_registered(query, false)
}
pub fn search_regex_all(query: &str) -> Result<Vec<String>> {
    across_registered(query, true)
}

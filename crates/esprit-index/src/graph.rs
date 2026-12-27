use anyhow::Result;
use petgraph::graph::DiGraph;
use rusqlite::params;
use std::collections::HashMap;
use std::path::Path;

/// Add an edge to the graph in SQLite
pub fn add_edge(source: &str, target: &str, kind: &str) -> Result<()> {
    let conn = crate::database::open_database()?;
    conn.execute(
        "INSERT OR IGNORE INTO graph_edges (source, target, kind) VALUES (?1, ?2, ?3)",
        params![source, target, kind],
    )?;
    Ok(())
}

/// Parse dependencies from known file types
pub fn extract_dependencies(path: &Path) -> Result<()> {
    let text = crate::content::read(path)?;
    let mut db = crate::database::open_database()?;
    let tx = db.transaction()?;
    sync_manifest(&tx, path, text.as_deref())?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn sync_manifest(
    db: &rusqlite::Connection,
    path: &Path,
    text: Option<&str>,
) -> Result<()> {
    let (normal, dev, dev_key) = match path.file_name().and_then(|s| s.to_str()) {
        Some("Cargo.toml") => ("rust_dependency", "rust_dev_dependency", "dev-dependencies"),
        Some("package.json") => ("js_dependency", "js_dev_dependency", "devDependencies"),
        _ => return Ok(()),
    };
    let parent = path
        .parent()
        .and_then(|p| p.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(".");
    db.execute(
        "DELETE FROM graph_edges WHERE source=?1 AND kind IN (?2,?3)",
        params![parent, normal, dev],
    )?;
    let Some(text) = text else { return Ok(()) };
    let manifest = if normal == "rust_dependency" {
        toml::from_str::<toml::Value>(text)
            .ok()
            .and_then(|v| serde_json::to_value(v).ok())
    } else {
        serde_json::from_str(text).ok()
    };
    let Some(manifest) = manifest else {
        return Ok(());
    };
    let mut stmt = db
        .prepare_cached("INSERT OR IGNORE INTO graph_edges(source,target,kind) VALUES(?1,?2,?3)")?;
    for (key, kind) in [("dependencies", normal), (dev_key, dev)] {
        if let Some(deps) = manifest.get(key).and_then(|v| v.as_object()) {
            for dep in deps.keys() {
                stmt.execute(params![parent, dep, kind])?;
            }
        }
    }
    Ok(())
}

pub struct GraphData {
    pub graph: DiGraph<String, String>,
}

/// Reconstruct the full directed graph from the database
pub fn build_graph() -> Result<GraphData> {
    let conn = crate::database::open_database()?;
    let mut stmt =
        conn.prepare("SELECT source, target, kind FROM graph_edges ORDER BY source,target,kind")?;
    let edges = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;

    let mut graph = DiGraph::new();
    let mut nodes = HashMap::new();

    for edge in edges {
        let (src, tgt, kind) = edge?;

        let src_idx = *nodes
            .entry(src.clone())
            .or_insert_with(|| graph.add_node(src));
        let tgt_idx = *nodes
            .entry(tgt.clone())
            .or_insert_with(|| graph.add_node(tgt));

        graph.add_edge(src_idx, tgt_idx, kind);
    }
    Ok(GraphData { graph })
}

/// Convert the graph to Mermaid JS markdown
pub fn to_mermaid(gd: &GraphData) -> String {
    let mut out = String::from("```mermaid\ngraph TD;\n");
    for edge in gd.graph.edge_indices() {
        if let Some((src_idx, tgt_idx)) = gd.graph.edge_endpoints(edge) {
            let src = &gd.graph[src_idx];
            let tgt = &gd.graph[tgt_idx];
            let kind = &gd.graph[edge];

            let s = src.replace("-", "_").replace(".", "_").replace("/", "_");
            let t = tgt.replace("-", "_").replace(".", "_").replace("/", "_");
            let lbl = kind.replace("_", " ");

            out.push_str(&format!(
                "    {s}[\"{src}\"] -->|\"{lbl}\"| {t}[\"{tgt}\"];\n"
            ));
        }
    }
    out.push_str("```\n");
    out
}

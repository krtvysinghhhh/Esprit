//! Rust syntax only: no macro expansion, cfg evaluation, or type resolution.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};
use syn::{
    visit::{self, Visit},
    Ident, Item, UseTree,
};

const FILE_LIMIT: u64 = 2 * 1024 * 1024;
const TOTAL_LIMIT: u64 = 32 * 1024 * 1024;

fn read_source(root: &Path, path: &Path, remaining: &mut u64) -> Result<String> {
    let mut full = root.to_owned();
    for part in path.components() {
        match part {
            Component::Normal(segment) => full.push(segment),
            Component::CurDir => continue,
            _ => anyhow::bail!("expected workspace-relative path"),
        }
        ensure!(!full.symlink_metadata()?.is_symlink(), "symlink");
    }
    let limit = FILE_LIMIT.min(*remaining);
    let meta = full.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit,
        "invalid file or size"
    );
    let mut bytes = Vec::new();
    fs::File::open(full)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    *remaining = remaining.saturating_sub(bytes.len() as u64);
    ensure!(bytes.len() as u64 <= limit, "file grew");
    Ok(String::from_utf8(bytes)?)
}

/// Cache syntax per indexed version. File replacement/deletion cascades to
/// the cache; a concurrent edit cannot attach old syntax to a new fingerprint.
pub fn workspace(action: &str, name: Option<&str>) -> Result<Value> {
    let db = crate::database::open_database()?;
    let mut stmt = db.prepare(
        "SELECT f.path,f.size,f.content_hash,s.data,f.language FROM files f
        LEFT JOIN rust_syntax s USING(path)
        WHERE f.language IN ('Rust','Python','JavaScript','TypeScript','Go','Swift','C','C++','Java')
        ORDER BY f.path LIMIT 4097",
    )?;
    let mut rows = stmt.query([])?;
    let mut index = Index::default();
    let mut remaining = TOTAL_LIMIT;
    let mut skipped = 0;
    let mut truncated = false;
    let mut write = None;
    let mut budget = 32 * 1024 * 1024;
    while let Some(row) = rows.next()? {
        let path = row.get_ref(0)?.as_str()?;
        let size = row.get::<_, u64>(1)?;
        if index.files.len() + skipped >= 4096 || size > remaining {
            truncated = true;
            break;
        }
        remaining -= size;
        let mut part: Index = if let Some(data) = row.get_ref(3)?.as_str_or_null()? {
            if data.len() > budget {
                truncated = true;
                break;
            }
            budget -= data.len();
            serde_json::from_str(data)?
        } else {
            let Some(source) = crate::fresh_source(path)? else {
                skipped += 1;
                continue;
            };
            let hash = row.get_ref(2)?.as_str()?;
            let language = row.get_ref(4)?.as_str()?;
            let mut part = Index::default();
            let parsed = if language == "Rust" {
                part.parse(path, &source)
            } else {
                part.parse_ts(path, &source)
            };
            if esprit_utils::sha256(&source) != hash || parsed.is_err() {
                skipped += 1;
                continue;
            }
            let data = serde_json::to_string(&part)?;
            if data.len() > budget {
                truncated = true;
                break;
            }
            budget -= data.len();
            if write.is_none() {
                write = Some(crate::database::connect(false)?)
            }
            if let Some(conn) = &write {
                conn.prepare_cached("INSERT OR IGNORE INTO rust_syntax(path,data) SELECT path,?1 FROM files WHERE path=?2 AND content_hash=?3")?
                    .execute(rusqlite::params![data,path,hash])?;
            }
            part
        };
        index.files.append(&mut part.files);
        index.symbols.append(&mut part.symbols);
        index.references.append(&mut part.references);
        index.calls.append(&mut part.calls);
        index.deps.append(&mut part.deps);
    }
    report(index, action, name, skipped, truncated)
}

/// Query indexed Rust files. Locations are one-based. Unqualified names
/// match all equally named items; callers and impact are candidate matches.
pub fn analyze(
    paths: impl Iterator<Item = PathBuf>,
    action: &str,
    name: Option<&str>,
) -> Result<Value> {
    let root = std::env::current_dir()?.canonicalize()?;
    let mut index = Index::default();
    let mut remaining = TOTAL_LIMIT;
    let mut skipped = 0;
    let mut truncated = false;
    for (i, path) in paths
        .filter(|p| {
            ts_language(&p.to_string_lossy()).is_some()
                || p.extension().is_some_and(|ext| ext == "rs")
        })
        .enumerate()
    {
        if i >= 4096 || remaining == 0 {
            truncated = true;
            break;
        }
        let result = read_source(&root, &path, &mut remaining).and_then(|source| {
            let lossy = path.to_string_lossy();
            if lossy.ends_with(".rs") {
                index.parse(&lossy, &source)
            } else {
                index.parse_ts(&lossy, &source)
            }
        });
        if result.is_err() {
            skipped += 1;
        }
    }
    report(index, action, name, skipped, truncated)
}

fn report(
    index: Index,
    action: &str,
    name: Option<&str>,
    skipped: usize,
    truncated: bool,
) -> Result<Value> {
    let name = name.unwrap_or_default().trim();
    match action {
        "symbols" | "graph" | "outline" | "deps" | "architecture" => (),
        "symbol" | "definition" | "references" | "callers" | "callees" | "impact" => {
            ensure!(!name.is_empty(), "{action} requires a name")
        }
        _ => anyhow::bail!("unknown structure action: {action}"),
    }
    let mut report = json!({"action":action, "analysis":"syn+tree-sitter syntactic (not compiler-verified)", "files":index.files.len(),
        "skipped":skipped, "truncated":truncated});
    report["results"] = index.query(action, name);
    Ok(report)
}

#[derive(Serialize, Deserialize)]
struct Location {
    path: String,
    line: usize,
    column: usize,
}

#[derive(Serialize, Deserialize)]
struct Symbol {
    name: String,
    qualified: String,
    kind: String,
    #[serde(flatten)]
    at: Location,
}

#[derive(Serialize, Deserialize)]
struct Edge {
    source: String,
    target: String,
    kind: String,
    #[serde(flatten)]
    at: Location,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    files: BTreeSet<String>,
    symbols: Vec<Symbol>,
    references: Vec<Edge>,
    calls: Vec<Edge>,
    deps: Vec<Edge>,
}

fn matches_name(candidate: &str, name: &str) -> bool {
    name.is_empty()
        || candidate == name
        || candidate
            .strip_suffix(name)
            .is_some_and(|p| p.ends_with("::"))
}

fn leaf(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

fn ts_language(path: &str) -> Option<tree_sitter::Language> {
    let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "py" => tree_sitter_python::LANGUAGE.into(),
        "js" | "jsx" | "mjs" | "cjs" => tree_sitter_javascript::LANGUAGE.into(),
        "ts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "swift" => tree_sitter_swift::LANGUAGE.into(),
        "c" | "h" => tree_sitter_c::LANGUAGE.into(),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => tree_sitter_cpp::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        _ => return None,
    })
}

fn ts_text<'a>(node: tree_sitter::Node, bytes: &'a [u8]) -> &'a str {
    node.utf8_text(bytes).unwrap_or_default()
}

fn ts_name(node: tree_sitter::Node, bytes: &[u8]) -> Option<String> {
    if let Some(name) = node.child_by_field_name("name") {
        let text = ts_text(name, bytes).trim();
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    // C/C++/Go declarator nesting: first identifier-shaped leaf under declarator.
    fn find(node: tree_sitter::Node, bytes: &[u8]) -> Option<String> {
        if matches!(
            node.kind(),
            "identifier"
                | "field_identifier"
                | "type_identifier"
                | "simple_identifier"
                | "property_identifier"
                | "init_declarator"
        ) && node.child_count() == 0
        {
            let text = ts_text(node, bytes).trim();
            if !text.is_empty() {
                return Some(text.to_string());
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if let Some(found) = find(child, bytes) {
                return Some(found);
            }
        }
        None
    }
    node.child_by_field_name("declarator")
        .and_then(|d| find(d, bytes))
        .or_else(|| {
            // Go type_declaration > type_spec(name); Java/C declarator wrappers.
            fn named(node: tree_sitter::Node, bytes: &[u8], depth: usize) -> Option<String> {
                if depth == 0 {
                    return None;
                }
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if let Some(name) = child.child_by_field_name("name") {
                        let text = ts_text(name, bytes).trim();
                        if !text.is_empty() && !text.contains('\n') {
                            return Some(text.to_string());
                        }
                    }
                    if let Some(found) = named(child, bytes, depth - 1) {
                        return Some(found);
                    }
                }
                None
            }
            named(node, bytes, 3)
        })
}

fn ts_location(path: &str, node: tree_sitter::Node) -> Location {
    let pos = node.start_position();
    Location {
        path: path.to_string(),
        line: pos.row + 1,
        column: pos.column + 1,
    }
}

const TS_FUNCTION_KINDS: &[&str] = &[
    "function_definition",
    "function_declaration",
    "method_definition",
    "method_declaration",
    "constructor_declaration",
];
const TS_CLASS_KINDS: &[&str] = &[
    "class_definition",
    "class_declaration",
    "interface_declaration",
    "protocol_declaration",
    "enum_declaration",
    "struct_declaration",
    "trait_declaration",
    "record_declaration",
];

fn walk_ts(
    index: &mut Index,
    path: &str,
    bytes: &[u8],
    node: tree_sitter::Node,
    scope: &mut Vec<String>,
) {
    let kind = node.kind();
    let source = if scope.is_empty() {
        path.to_string()
    } else {
        scope.join("::")
    };
    let mut pushed = false;
    if TS_FUNCTION_KINDS.contains(&kind) {
        if let Some(name) = ts_name(node, bytes) {
            let mut qualified = scope.clone();
            qualified.push(name.clone());
            index.symbols.push(Symbol {
                name,
                qualified: qualified.join("::"),
                kind: "function".into(),
                at: ts_location(path, node),
            });
        }
    } else if TS_CLASS_KINDS.contains(&kind) {
        if let Some(name) = ts_name(node, bytes) {
            let mut qualified = scope.clone();
            qualified.push(name.clone());
            index.symbols.push(Symbol {
                name: name.clone(),
                qualified: qualified.join("::"),
                kind: kind
                    .trim_end_matches("_declaration")
                    .trim_end_matches("_definition")
                    .to_string(),
                at: ts_location(path, node),
            });
            scope.push(name);
            pushed = true;
        }
    } else if kind == "type_declaration" || kind == "type_alias_declaration" {
        // Go: type_declaration > type_spec(name). C typedef handled by name search.
        if let Some(name) = ts_name(node, bytes) {
            index.symbols.push(Symbol {
                name: name.clone(),
                qualified: scope
                    .iter()
                    .cloned()
                    .chain(std::iter::once(name.clone()))
                    .collect::<Vec<_>>()
                    .join("::"),
                kind: "type".into(),
                at: ts_location(path, node),
            });
        }
    } else if kind == "variable_declarator" {
        let value_kind = node.child_by_field_name("value").map(|v| v.kind());
        if matches!(
            value_kind,
            Some("arrow_function" | "function_expression" | "function")
        ) {
            if let Some(name) = ts_name(node, bytes) {
                let mut qualified = scope.clone();
                qualified.push(name.clone());
                index.symbols.push(Symbol {
                    name,
                    qualified: qualified.join("::"),
                    kind: "function".into(),
                    at: ts_location(path, node),
                });
            }
        }
    }
    if kind.contains("import") && kind.ends_with("statement") || kind == "import_declaration" {
        let target: String = ts_text(node, bytes)
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(96)
            .collect();
        if !target.is_empty() {
            index.deps.push(Edge {
                source: source.clone(),
                target,
                kind: "import".into(),
                at: ts_location(path, node),
            });
        }
    }
    if matches!(kind, "call_expression" | "method_invocation" | "call") {
        let callee = node
            .child_by_field_name("function")
            .or_else(|| node.child_by_field_name("name"))
            .or_else(|| node.child_by_field_name("object"));
        if let Some(callee) = callee {
            let text = ts_text(callee, bytes);
            let target: String = text
                .lines()
                .next()
                .unwrap_or_default()
                .split('(')
                .next()
                .unwrap_or_default()
                .trim()
                .chars()
                .take(64)
                .collect();
            if !target.is_empty() {
                index.calls.push(Edge {
                    source: source.clone(),
                    target,
                    kind: "call".into(),
                    at: ts_location(path, node),
                });
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_ts(index, path, bytes, child, scope);
    }
    if pushed {
        scope.pop();
    }
}

impl Index {
    fn parse(&mut self, path: &str, source: &str) -> Result<()> {
        let file = syn::parse_file(source)?;
        if self.files.insert(path.to_owned()) {
            Collector {
                index: self,
                path,
                scope: Vec::new(),
            }
            .visit_file(&file);
        }
        Ok(())
    }

    /// Tree-sitter extraction for non-Rust languages. Syntactic only:
    /// names come from declared fields/declarators, calls from call-shaped
    /// nodes; no type or cross-file resolution is claimed.
    fn parse_ts(&mut self, path: &str, source: &str) -> Result<()> {
        let language =
            ts_language(path).ok_or_else(|| anyhow::anyhow!("unsupported language for {path}"))?;
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language)
            .map_err(|e| anyhow::anyhow!("tree-sitter language: {e}"))?;
        let Some(tree) = parser.parse(source, None) else {
            anyhow::bail!("tree-sitter parse failed for {path}");
        };
        if self.files.insert(path.to_owned()) {
            let bytes = source.as_bytes();
            walk_ts(self, path, bytes, tree.root_node(), &mut Vec::new());
        }
        Ok(())
    }

    fn query(&self, action: &str, name: &str) -> Value {
        let symbols = self
            .symbols
            .iter()
            .filter(|s| {
                matches_name(&s.qualified, name)
                    || s.at.path == name
                    || (action == "symbols" && s.qualified.contains(name))
            })
            .collect::<Vec<_>>();
        let edges = |items: &[Edge], incoming: bool, outgoing: bool| {
            json!(items
                .iter()
                .filter(|e| e.at.path == name
                    || (incoming && matches_name(&e.target, name))
                    || (outgoing && matches_name(&e.source, name)))
                .collect::<Vec<_>>())
        };
        match action {
            "symbol" | "symbols" | "definition" | "outline" => json!(symbols),
            "callers" => edges(&self.calls, true, false),
            "callees" => edges(&self.calls, false, true),
            "references" => edges(&self.references, true, false),
            "deps" => edges(&self.deps, true, true),
            "graph" => json!({"nodes":symbols,"edges":edges(&self.calls,true,true)}),
            "impact" => self.impact(name),
            "architecture" => {
                let mut kinds = BTreeMap::new();
                for s in &self.symbols {
                    *kinds.entry(&s.kind).or_insert(0usize) += 1;
                }
                json!({"files":self.files,"symbols_by_kind":kinds,
                    "calls":self.calls.len(),"dependencies":self.deps})
            }
            _ => unreachable!("validated action"),
        }
    }

    // Follow reverse call edges once per terminal identifier, even in cycles.
    fn impact(&self, name: &str) -> Value {
        let mut reverse = BTreeMap::<&str, Vec<&str>>::new();
        for edge in &self.calls {
            reverse
                .entry(leaf(&edge.target))
                .or_default()
                .push(&edge.source);
        }
        let mut pending = vec![leaf(name)];
        let mut found = BTreeSet::new();
        while let Some(key) = pending.pop() {
            if let Some(callers) = reverse.remove(key) {
                for caller in callers {
                    if !matches_name(caller, name) && found.insert(caller) {
                        pending.push(leaf(caller));
                    }
                }
            }
        }
        json!(found)
    }
}

struct Collector<'a> {
    index: &'a mut Index,
    path: &'a str,
    scope: Vec<String>,
}

fn path_name(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

impl Collector<'_> {
    fn location(&self, id: &Ident) -> Location {
        let start = id.span().start();
        Location {
            path: self.path.to_owned(),
            line: start.line,
            column: start.column + 1,
        }
    }

    fn named(&mut self, id: &Ident, kind: &'static str, children: impl FnOnce(&mut Self)) {
        self.scope.push(id.to_string());
        self.index.symbols.push(Symbol {
            name: id.to_string(),
            qualified: self.scope.join("::"),
            kind: kind.into(),
            at: self.location(id),
        });
        children(self);
        self.scope.pop();
    }

    fn source(&self) -> String {
        if self.scope.is_empty() {
            self.path.to_owned()
        } else {
            self.scope.join("::")
        }
    }

    fn edge(&self, id: &Ident, kind: &'static str, target: String) -> Edge {
        Edge {
            source: self.source(),
            target,
            kind: kind.into(),
            at: self.location(id),
        }
    }

    fn import(&mut self, tree: &UseTree, prefix: &str) {
        let (id, target) = match tree {
            UseTree::Path(p) => return self.import(&p.tree, &format!("{prefix}{}::", p.ident)),
            UseTree::Group(g) => {
                for item in &g.items {
                    self.import(item, prefix);
                }
                return;
            }
            UseTree::Name(n) => (&n.ident, format!("{prefix}{}", n.ident)),
            UseTree::Rename(r) => (&r.ident, format!("{prefix}{}", r.ident)),
            UseTree::Glob(g) => {
                let start = g.star_token.spans[0].start();
                self.index.deps.push(Edge {
                    source: self.source(),
                    target: format!("{prefix}*"),
                    kind: "use".into(),
                    at: Location {
                        path: self.path.into(),
                        line: start.line,
                        column: start.column + 1,
                    },
                });
                return;
            }
        };
        self.index
            .references
            .push(self.edge(id, "use", target.clone()));
        self.index.deps.push(self.edge(id, "use", target));
    }
}

impl<'ast> Visit<'ast> for Collector<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        let (id, kind) = match item {
            Item::Fn(i) => (&i.sig.ident, "function"),
            Item::Struct(i) => (&i.ident, "struct"),
            Item::Enum(i) => (&i.ident, "enum"),
            Item::Union(i) => (&i.ident, "union"),
            Item::Trait(i) => (&i.ident, "trait"),
            Item::Type(i) => (&i.ident, "type"),
            Item::Const(i) => (&i.ident, "const"),
            Item::Static(i) => (&i.ident, "static"),
            Item::Mod(i) => {
                if i.content.is_none() {
                    self.index
                        .deps
                        .push(self.edge(&i.ident, "mod", i.ident.to_string()));
                }
                (&i.ident, "module")
            }
            Item::Macro(i) if i.ident.is_some() => (i.ident.as_ref().unwrap(), "macro"),
            Item::ExternCrate(i) => {
                self.index
                    .deps
                    .push(self.edge(&i.ident, "extern_crate", i.ident.to_string()));
                return;
            }
            Item::Use(i) => return self.import(&i.tree, ""),
            Item::Impl(i) => {
                if let syn::Type::Path(ty) = i.self_ty.as_ref() {
                    self.scope.push(path_name(&ty.path));
                    visit::visit_item(self, item);
                    self.scope.pop();
                    return;
                }
                return visit::visit_item(self, item);
            }
            _ => return visit::visit_item(self, item),
        };
        self.named(id, kind, |this| visit::visit_item(this, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.named(&item.sig.ident, "method", |this| {
            visit::visit_impl_item_fn(this, item)
        });
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.named(&item.sig.ident, "method", |this| {
            visit::visit_trait_item_fn(this, item)
        });
    }

    fn visit_variant(&mut self, item: &'ast syn::Variant) {
        self.named(&item.ident, "variant", |this| {
            visit::visit_variant(this, item)
        });
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if let Some(last) = path.segments.last() {
            self.index
                .references
                .push(self.edge(&last.ident, "path", path_name(path)));
        }
        visit::visit_path(self, path);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(p) = call.func.as_ref() {
            if let Some(last) = p.path.segments.last() {
                self.index
                    .calls
                    .push(self.edge(&last.ident, "call", path_name(&p.path)));
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let id = &call.method;
        self.index
            .calls
            .push(self.edge(id, "method", id.to_string()));
        self.index
            .references
            .push(self.edge(id, "method", id.to_string()));
        visit::visit_expr_method_call(self, call);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Index {
        let mut index = Index::default();
        index
            .parse(
                "src/lib.rs",
                r#"use crate::io::{read, write as save};
mod inner {
    pub struct Worker;
    impl Worker { fn run(&self) { crate::read(); self.finish(); } }
    fn start(w: Worker) { w.run(); /* fake() */ let _ = "fake()"; }
}
fn read() { read(); }
"#,
            )
            .unwrap();
        index
    }

    #[test]
    fn preserves_scope_positions_and_nested_imports() {
        let index = fixture();
        let query = |action, name| index.query(action, name);
        let def = query("definition", "Worker::run");
        assert_eq!(def[0]["qualified"], "inner::Worker::run");
        assert_eq!(def[0]["line"], 4);
        assert_eq!(query("outline", "src/lib.rs").as_array().unwrap().len(), 5);
        assert_eq!(query("deps", "")[1]["target"], "crate::io::write");
        assert_eq!(query("references", "Worker")[1]["line"], 5);
    }

    #[test]
    fn tracks_calls_and_terminates_on_recursion() {
        let index = fixture();
        assert_eq!(index.query("callers", "run")[0]["source"], "inner::start");
        assert_eq!(index.query("callees", "run")[1]["target"], "finish");
        assert_eq!(index.query("references", "fake"), json!([]));
        assert_eq!(
            index.query("impact", "read"),
            json!(["inner::Worker::run", "inner::start"])
        );
        assert_eq!(
            index.query("graph", "")["edges"].as_array().unwrap().len(),
            4
        );
    }

    #[test]
    fn enforces_read_budget_before_parsing() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = Path::new("src/lib.rs");
        let mut remaining = 1;
        assert!(read_source(root, path, &mut remaining).is_err());
        assert_eq!(remaining, 1);
        remaining = FILE_LIMIT;
        let source = read_source(root, path, &mut remaining).unwrap();
        assert_eq!(remaining, FILE_LIMIT - source.len() as u64);
        let mut index = Index::default();
        assert!(index.parse("broken.rs", "fn {").is_err());
        assert!(index.files.is_empty());
    }

    #[test]
    fn tree_sitter_extracts_python_go_and_typescript() {
        let mut index = Index::default();
        index
            .parse_ts(
                "app.py",
                "import os\nclass Worker:\n    def run(self):\n        helper()\ndef top():\n    pass\n",
            )
            .unwrap();
        index
            .parse_ts(
                "main.go",
                "package main\nimport \"fmt\"\nfunc Authenticate() { check() }\ntype Session struct{}\n",
            )
            .unwrap();
        index
            .parse_ts(
                "ui.ts",
                "export function render() { draw(); }\nconst load = () => fetchData();\n",
            )
            .unwrap();
        let find = |name: &str| {
            index
                .symbols
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.qualified.clone())
        };
        assert_eq!(find("run").as_deref(), Some("Worker::run"));
        assert_eq!(find("top").as_deref(), Some("top"));
        assert_eq!(find("Authenticate").as_deref(), Some("Authenticate"));
        assert_eq!(find("Session").as_deref(), Some("Session"));
        assert_eq!(find("render").as_deref(), Some("render"));
        assert_eq!(find("load").as_deref(), Some("load"));
        assert!(index.calls.iter().any(|c| c.target == "helper"));
        assert!(index.calls.iter().any(|c| c.target == "check"));
        assert!(index.deps.iter().any(|d| d.target.contains("import os")));
    }

    #[test]
    fn rejects_unsafe_paths_and_invalid_queries() {
        let paths = ["../lib.rs", "/lib.rs", "missing.rs", "data.txt"].map(PathBuf::from);
        let report = analyze(paths.into_iter(), "symbols", None).unwrap();
        assert_eq!(report["skipped"], 3);
        assert_eq!(report["results"], json!([]));
        assert!(analyze(std::iter::empty(), "definition", None).is_err());
        assert!(analyze(std::iter::empty(), "unknown", None).is_err());
    }
}

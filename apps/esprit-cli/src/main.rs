#![forbid(unsafe_code)]
mod developer;
mod mcp;
use anyhow::{ensure, Context as _, Result};
use clap::{Parser, Subcommand};
use esprit_config::Registry;
use esprit_index as index;
use esprit_memory as memory;
use serde_json::{json, Value};
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(
    name = "esprit",
    version,
    about = "Local workspace search and Rust intelligence"
)]
struct Cli {
    #[arg(long, global = true)]
    workspace: Option<String>,
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true)]
    offline: bool,
    #[arg(long, global = true)]
    quiet: bool,
    #[arg(long, global = true)]
    verbose: bool,
    #[arg(long, global = true)]
    no_color: bool,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Workspace {
    Add {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
    },
    Use {
        name: String,
    },
    List,
    Info,
    Remove {
        name: String,
    },
    Repair,
}
#[derive(Subcommand)]
enum Memory {
    List,
    Add {
        text: String,
    },
    Search {
        query: String,
    },
    Forget {
        id: i64,
    },
    Stats,
    Export {
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    Clear {
        #[arg(long)]
        confirm: bool,
    },
}
#[derive(Subcommand)]
enum Model {
    List,
    Status,
    Inspect { model: PathBuf },
    Verify { model: PathBuf },
    Use { model: PathBuf },
}
#[derive(Subcommand)]
enum Runs {
    List,
    Inspect { id: String },
    Cancel { id: String },
}
#[derive(Subcommand)]
enum Mcp {
    Serve,
    Inspect,
    Config,
}
#[derive(Subcommand)]
enum Command {
    Welcome,
    Version,
    Doctor,
    Privacy,
    Config,
    Update {
        #[arg(long)]
        check: bool,
    },
    #[command(subcommand)]
    Workspace(Workspace),
    /// Reconcile files transactionally. Incremental by default.
    Index {
        folder: Option<PathBuf>,
        #[arg(long)]
        incremental: bool,
        /// Reconcile a known changed or deleted file without rescanning unrelated directories.
        #[arg(long, conflicts_with_all=["status","verify","repair"])]
        file: Option<PathBuf>,
        #[arg(long,conflicts_with_all=["verify","repair"])]
        status: bool,
        #[arg(long, conflicts_with = "repair")]
        verify: bool,
        #[arg(long)]
        repair: bool,
    },
    Rebuild,
    Watch {
        folder: Option<PathBuf>,
    },
    #[command(alias = "index-stats", alias = "status")]
    Stats,
    Db,
    Search {
        pattern: String,
        #[arg(long, short)]
        regex: bool,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        path: Option<String>,
        #[arg(long)]
        case_sensitive: bool,
        #[arg(long)]
        smart_case: bool,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    Find {
        query: String,
    },
    Symbols,
    Symbol {
        name: String,
    },
    Definition {
        name: String,
    },
    References {
        name: String,
    },
    Callers {
        name: String,
    },
    Callees {
        name: String,
    },
    Graph,
    Deps,
    Architecture,
    Impact {
        name: String,
    },
    Outline {
        file: String,
    },
    Context {
        question: String,
        /// Token budget (approx. 4 chars/token), 256..=200000.
        #[arg(long)]
        budget: Option<usize>,
        #[arg(long, value_parser = ["json", "markdown"])]
        format: Option<String>,
        /// Include retrieval reason/score explanations per chunk.
        #[arg(long)]
        explain: bool,
        /// Boost files changed in the working tree (requires ESPRIT_TRUST_GIT=1).
        #[arg(long)]
        changed: bool,
        /// Prepend the definition evidence for this symbol.
        #[arg(long)]
        symbol: Option<String>,
    },
    Ask {
        prompt: String,
        #[arg(short, long)]
        sources: bool,
    },
    Semantic {
        question: String,
    },
    Embed {
        #[arg(long)]
        status: bool,
        #[arg(long, conflicts_with = "verify")]
        rebuild: bool,
        #[arg(long)]
        verify: bool,
    },
    #[command(subcommand)]
    Model(Model),
    #[command(subcommand)]
    Memory(Memory),
    Diary {
        note: Option<String>,
    },
    MemoryStats,
    /// Execute one strict JSON tool request. No shell interpretation.
    #[command(alias = "os")]
    Agent {
        operation: String,
    },
    #[command(subcommand)]
    Runs(Runs),
    #[command(subcommand)]
    Mcp(Mcp),
    Duplicates {
        folder: PathBuf,
    },
    Organize {
        folder: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    Storage {
        folder: Option<PathBuf>,
    },
    Largest {
        folder: Option<PathBuf>,
    },
    Recent {
        folder: Option<PathBuf>,
    },
    FileInfo {
        file: PathBuf,
    },
    Review {
        #[arg(long)]
        staged: bool,
    },
    Diff {
        #[arg(long)]
        staged: bool,
    },
    TestGaps,
    Triage,
    Trace {
        name: String,
    },
    Report,
    Plan {
        goal: String,
    },
    Explain {
        file: String,
    },
    Annotate {
        file: String,
    },
    Drift {
        file: String,
    },
}
use Command::*;

fn main() -> std::process::ExitCode {
    let cli = Cli::try_parse().unwrap_or_else(|err| {
        if err.use_stderr() && env::args_os().any(|a| a == "--json") {
            println!("{}", json!({"error":err.to_string()}));
            std::process::exit(2)
        }
        err.exit()
    });
    let start = std::time::Instant::now();
    let json_mode = cli.json;
    let quiet = cli.quiet;
    let verbose = cli.verbose;
    let result = run(cli);
    if verbose {
        eprintln!("elapsed: {:?}", start.elapsed());
    }
    match result {
        Ok(value) => {
            if !value.is_null() && (json_mode || !quiet) {
                let mut out = io::stdout().lock();
                if json_mode {
                    let _ = writeln!(out, "{value}");
                } else if let Some(text) = value.as_str() {
                    let _ = writeln!(out, "{text}");
                } else {
                    let _ = writeln!(out, "{value:#}");
                }
            }
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            if json_mode {
                println!("{}", json!({"error":format!("{e:#}")}));
            } else {
                eprintln!("esprit: {e:#}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn workspace(action: Workspace, selected: Option<&str>) -> Result<Value> {
    let mut registry = Registry::open()?;
    Ok(match action {
        Workspace::Add { path, name } => json!({"root":registry.add(&path,name.as_deref())?}),
        Workspace::Use { name } => json!({"root":registry.select(&name)?}),
        Workspace::List => json!(registry
            .list()?
            .into_iter()
            .map(|(name, root, active)| json!({"name":name,"root":root,"active":active}))
            .collect::<Vec<_>>()),
        Workspace::Info => json!({"root":registry.resolve(selected)?}),
        Workspace::Remove { name } => {
            registry.remove(&name)?;
            json!({"unregistered":name,"data_retained":true})
        }
        Workspace::Repair => {
            let missing = registry
                .list()?
                .into_iter()
                .filter(|(_, path, _)| !Path::new(path).is_dir())
                .collect::<Vec<_>>();
            json!({"missing":missing,"resolution":"remove the old registration, add the new root, then index"})
        }
    })
}

fn stats() -> Result<Value> {
    let s = index::index_stats()?;
    Ok(json!({"files":s.file_count,"bytes":s.total_bytes}))
}
fn structure(action: &str, name: Option<&str>) -> Result<Value> {
    let mut report = index::structure::workspace(action, name)?;
    if matches!(action, "deps" | "architecture" | "graph") {
        let graph = index::graph::build_graph()?.graph;
        report["manifests"] = json!(graph
            .edge_indices()
            .filter_map(|e| {
                let (a, b) = graph.edge_endpoints(e)?;
                Some(json!({"source":graph[a],"target":graph[b],"kind":graph[e]}))
            })
            .collect::<Vec<_>>());
    }
    Ok(report)
}

fn confirm(preview: &str) -> bool {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return false;
    }
    eprintln!("{preview}\nType approve to proceed:");
    let mut input = String::new();
    io::stdin().read_line(&mut input).is_ok() && input.trim() == "approve"
}

fn run(cli: Cli) -> Result<Value> {
    let command = cli.command.unwrap_or(Welcome);
    match &command {
        Privacy => {
            return Ok(
                json!({"implicit_network":false,"network_operations":["update --check (updates feature only)"],"automatic_history":false,"encrypted_storage":false}),
            )
        }
        Version => return Ok(json!(env!("CARGO_PKG_VERSION"))),
        Update { check } => {
            ensure!(
                *check && !cli.offline,
                "only explicit online update --check is supported"
            );
            return update_check();
        }
        _ => {}
    }
    if let Workspace(action) = command {
        return workspace(action, cli.workspace.as_deref());
    }
    let explicit = match &command {
        Index { folder, .. }
        | Watch { folder }
        | Storage { folder }
        | Largest { folder }
        | Recent { folder } => folder.as_ref(),
        Duplicates { folder } | Organize { folder, .. } => Some(folder),
        _ => None,
    };
    let root = if let Some(folder) = explicit {
        ensure!(
            cli.workspace.is_none(),
            "choose either --workspace or a directory"
        );
        folder.canonicalize()?
    } else if matches!(command, Mcp(_)) && cli.workspace.is_none() {
        // A client must never inherit a different project's active CLI selection.
        env::current_dir()?.canonicalize()?
    } else {
        Registry::open()?.resolve(cli.workspace.as_deref())?
    };
    env::set_current_dir(&root)?;
    if matches!(command, Index { .. } | Rebuild | Watch { .. }) {
        ensure!(
            !esprit_config::home()?.starts_with(&root),
            "place ESPRIT_HOME outside the indexed workspace"
        );
    }
    let value = match command {
        Welcome if !cli.json => {
            let version = env!("CARGO_PKG_VERSION");
            let files = index::index_stats()?.file_count;
            format!("Esprit {version}  |  {}\n{files} files indexed\nindex   search   symbols   context   workspace   --help",root.display()).into()
        }
        Welcome | Doctor | Config => {
            json!({"root":root,"version":env!("CARGO_PKG_VERSION"),"os":env::consts::OS,"arch":env::consts::ARCH,"native":cfg!(feature="native"),"index":stats()?})
        }
        Stats | Index { status: true, .. } => stats()?,
        Index { verify: true, .. } => {
            index::verify()?;
            json!({"verified":true})
        }
        Rebuild | Index { repair: true, .. } => {
            index::rebuild_search_index()?;
            index::verify()?;
            stats()?
        }
        Index {
            file: Some(file), ..
        } => {
            ensure!(
                !file.is_dir(),
                "expected a single file; omit --file for directory changes"
            );
            index::update_file(&file)?;
            json!({"reconciled":file})
        }
        Index { .. } => json!({"files":index::index(".")?}),
        Watch { .. } => {
            esprit_platform::watch(".")?;
            Value::Null
        }
        Db => json!(index::all_files()?
            .into_iter()
            .map(|f| f.path)
            .collect::<Vec<_>>()),
        Find { query } => developer::find(&query)?,
        Search {
            pattern,
            regex,
            lang,
            path,
            case_sensitive,
            smart_case,
            limit,
            offset,
        } => {
            let hits = index::search_lines(
                &pattern,
                &index::SearchOptions {
                    limit,
                    offset,
                    lang,
                    path,
                    regex,
                    case_sensitive: case_sensitive
                        || (smart_case && pattern.contains(char::is_uppercase)),
                },
            )?;
            if cli.json {
                json!(hits)
            } else {
                json!(hits
                    .iter()
                    .map(|h| format!("{}:{}: {}", h.path, h.line, h.text)
                        .escape_debug()
                        .to_string())
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
        }
        Symbols => structure("symbols", None)?,
        Symbol { name } => structure("symbol", Some(&name))?,
        Definition { name } => structure("definition", Some(&name))?,
        References { name } => structure("references", Some(&name))?,
        Callers { name } | Trace { name } => structure("callers", Some(&name))?,
        Callees { name } => structure("callees", Some(&name))?,
        Graph => structure("graph", None)?,
        Deps => structure("deps", None)?,
        Architecture => structure("architecture", None)?,
        Impact { name } => structure("impact", Some(&name))?,
        Outline { file } => structure("outline", Some(&file))?,
        Context {
            question,
            budget,
            format,
            explain,
            changed,
            symbol,
        } => {
            let bytes = budget
                .map(|t| t.saturating_mul(4).clamp(1024, 800_000))
                .unwrap_or(4800);
            let mut evidence = esprit_rag::context_budget(&question, bytes)?;
            if let Some(name) = &symbol {
                let defs = structure("definition", Some(name))?;
                if let Some(rows) = defs["results"].as_array() {
                    for row in rows {
                        if let (Some(path), Some(line)) = (
                            row["path"].as_str(),
                            row["line"].as_u64().map(|n| n as usize),
                        ) {
                            if let Some(source) = index::fresh_source(path)? {
                                let start = line.saturating_sub(2).max(1);
                                let excerpt: Vec<&str> =
                                    source.lines().skip(start - 1).take(5).collect();
                                evidence.insert(
                                    0,
                                    esprit_rag::Evidence {
                                        path: path.to_string(),
                                        start,
                                        end: start + excerpt.len() - 1,
                                        fingerprint: esprit_utils::sha256(&source),
                                        excerpt: excerpt.join("\n"),
                                        score: 1.0,
                                        reason: format!("symbol:{name}"),
                                        fresh: true,
                                    },
                                );
                                break;
                            }
                        }
                    }
                }
            }
            if changed {
                evidence = developer::boost_changed(evidence);
            }
            match format.as_deref() {
                Some("markdown") => json!(developer::evidence_markdown(&evidence, explain)),
                _ => {
                    if explain {
                        json!({"evidence": evidence, "matched": evidence.len()})
                    } else {
                        json!(evidence)
                    }
                }
            }
        }
        Ask { prompt, sources } => {
            let evidence = esprit_rag::hybrid(&prompt)?;
            if evidence.is_empty() {
                json!({"answer":"Insufficient fresh evidence.","sources":[]})
            } else {
                let stream = !cli.json && !cli.quiet && !sources && io::stdout().is_terminal();
                let (answer, _) = esprit_rag::generate(&prompt, &evidence, |chunk| {
                    if stream {
                        print!("{}", chunk.replace('\x1b', ""));
                        let _ = io::stdout().flush();
                    }
                })?;
                if stream {
                    println!();
                    Value::Null
                } else if sources || cli.json {
                    json!({"answer":answer,"sources":evidence})
                } else {
                    json!(answer)
                }
            }
        }
        Semantic { question } => match esprit_rag::semantic::search(&question) {
            Ok(hits) if !hits.is_empty() => json!({"mode":"semantic","sources":hits}),
            _ => json!({"mode":"lexical","sources":esprit_rag::context(&question)?}),
        },
        Embed { rebuild: true, .. } => json!({"chunks":esprit_rag::semantic::rebuild()?}),
        Embed { verify: true, .. } => {
            esprit_rag::semantic::verify()?;
            json!({"verified":true})
        }
        Embed { .. } => json!({"chunks":esprit_vectors::count()?,"native":cfg!(feature="native")}),
        Model(action) => model(action)?,
        Memory(action) => mem(action)?,
        Diary { note: Some(note) } => json!({"id":memory::remember_branch("diary",&note,"",None)?}),
        Diary { note: None } => json!(memory::recall_session("diary", 50)?),
        MemoryStats => mem(Memory::Stats)?,
        Agent { operation } => esprit_agents::tools::execute(&operation, confirm)?,
        Runs(action) => {
            let op = match action {
                Runs::List => json!({"op":"runs"}),
                Runs::Inspect { id } => json!({"op":"audit","run_id":id}),
                Runs::Cancel { id } => json!({"op":"cancel","run_id":id}),
            };
            esprit_agents::tools::execute(&op.to_string(), confirm)?
        }
        Mcp(Mcp::Serve) => {
            mcp::serve()?;
            Value::Null
        }
        Mcp(Mcp::Inspect) => mcp::inspect(),
        Mcp(Mcp::Config) => {
            json!({"command":env::current_exe()?,"args":["mcp","serve"],"cwd":root})
        }
        Duplicates { .. } => json!(esprit_filesystem::duplicates(".")?),
        Organize { dry_run, .. } => {
            ensure!(
                dry_run,
                "only --dry-run is enabled until journaled moves are available"
            );
            json!(esprit_filesystem::organize_dry_run(".")?
                .into_iter()
                .map(|op| json!({"from":op.from,"to":op.to}))
                .collect::<Vec<_>>())
        }
        Storage { .. }
        | Largest { .. }
        | Recent { .. }
        | FileInfo { .. }
        | Review { .. }
        | Diff { .. }
        | TestGaps
        | Triage
        | Report
        | Plan { .. }
        | Explain { .. }
        | Annotate { .. }
        | Drift { .. } => developer::run(command)?,
        Workspace(_) | Update { .. } | Privacy | Version => unreachable!(),
    };
    Ok(value)
}

fn mem(action: Memory) -> Result<Value> {
    Ok(match action {
        Memory::List => json!(memory::search("", 0, 50)?),
        Memory::Export { offset } => json!(memory::search("", offset, 100)?),
        Memory::Stats => json!({"entries":memory::count()?}),
        Memory::Search { query } => json!(memory::search(&query, 0, 50)?),
        Memory::Add { text } => {
            ensure!(!text.trim().is_empty(), "empty note");
            json!({"id":memory::remember_branch("note",&text,"",None)?})
        }
        Memory::Forget { id } => json!({"deleted":memory::forget(id)?}),
        Memory::Clear { confirm } => {
            ensure!(confirm, "pass --confirm to clear this workspace's memory");
            json!({"deleted":memory::clear_all()?})
        }
    })
}

fn model(action: Model) -> Result<Value> {
    use esprit_models as models;
    Ok(match action {
        Model::List => json!(models::list_status()?
            .into_iter()
            .map(|(m, installed)| json!({"id":m.id,"installed":installed}))
            .collect::<Vec<_>>()),
        Model::Status => {
            json!({"native":cfg!(feature="native"),"generation_available":models::active_llm_path().is_ok(),"embedding_available":models::active_embed_path().is_ok()})
        }
        Model::Inspect { model } | Model::Verify { model } => {
            models::validate_gguf(&model)?;
            json!({"format":"GGUF","bytes":model.metadata()?.len(),"verification":"header only"})
        }
        Model::Use { model } => {
            let path = model.canonicalize()?;
            models::validate_gguf(&path)?;
            esprit_config::Config::load()?
                .set_model(path.to_str().context("expected UTF-8 path")?)?;
            json!({"selected":path})
        }
    })
}

#[cfg(not(feature = "updates"))]
fn update_check() -> Result<Value> {
    anyhow::bail!("build with --features updates for explicit GitHub checks")
}
#[cfg(feature = "updates")]
fn update_check() -> Result<Value> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("esprit")
        .timeout(std::time::Duration::from_secs(8))
        .build()?;
    let response: Value = client
        .get("https://api.github.com/repos/krtvysinghhhh/Esprit/commits/main")
        .send()?
        .error_for_status()?
        .json()?;
    Ok(json!({"remote_head":response["sha"].as_str().context("missing commit")?}))
}

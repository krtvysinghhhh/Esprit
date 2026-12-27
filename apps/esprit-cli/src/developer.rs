use super::{index, stats, structure, Command};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    io::Read,
    path::Path,
    process::{Command as Process, Stdio},
    time::Duration,
};

pub fn find(query: &str) -> Result<Value> {
    let query = query.to_lowercase();
    let mut matches = Vec::new();
    for file in index::all_files()? {
        let name = file.path.to_string_lossy().to_lowercase();
        let mut chars = name.chars();
        let rank = if name.rsplit(['/', '\\']).next() == Some(query.as_str()) {
            0
        } else if name.contains(&query) {
            1
        } else if query.chars().all(|c| chars.any(|x| x == c)) {
            2
        } else {
            continue;
        };
        matches.push((rank, name.len(), file.path));
    }
    matches.sort();
    Ok(json!(matches
        .into_iter()
        .take(100)
        .map(|(_, _, path)| path)
        .collect::<Vec<_>>()))
}

// Never run external diff drivers or text conversion. Git can still invoke
// configured clean filters; require a separate trust decision for these commands.
fn diff(staged: bool) -> Result<String> {
    ensure!(
        std::env::var("ESPRIT_TRUST_GIT").as_deref() == Ok("1"),
        "Git may invoke configured filters; set ESPRIT_TRUST_GIT=1 for a trusted repository"
    );
    let mut cmd = Process::new("git");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
        ]);
    if staged {
        cmd.arg("--cached");
    }
    let mut child = cmd
        .arg("--")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let pipe = child.stdout.take().context("missing git output")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.take(256 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            child.wait()?;
            anyhow::bail!("git diff timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("git reader failed"))??;
    ensure!(bytes.len() <= 256 * 1024, "diff exceeds 256 KiB");
    ensure!(status.success(), "git diff failed");
    Ok(String::from_utf8(bytes)?)
}

fn files(recent: bool) -> Result<Value> {
    let mut top = Vec::new();
    let (mut count, mut bytes) = (0u64, 0u64);
    let mut walk = ignore::WalkBuilder::new(".");
    walk.add_custom_ignore_filename(".espritignore")
        .require_git(false)
        .filter_entry(|e| {
            !matches!(
                e.file_name().to_str(),
                Some("target" | "node_modules" | "vendor" | "dist")
            )
        });
    for entry in walk.build() {
        let entry = entry?;
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let meta = entry.metadata()?;
        bytes += meta.len();
        count += 1;
        let time = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        top.push((
            if recent { time } else { meta.len() },
            entry.into_path(),
            meta.len(),
            time,
        ));
        if top.len() > 20 {
            top.sort_unstable();
            top.remove(0);
        }
    }
    top.sort_unstable();
    Ok(
        json!({"files":count,"bytes":bytes,"top":top.into_iter().rev().map(|(_,path,size,time)|json!({"path":path,"bytes":size,"modified":time})).collect::<Vec<_>>()}),
    )
}

pub fn run(command: Command) -> Result<Value> {
    use Command::*;
    Ok(match command {
        Recent { .. } => files(true)?,
        Storage { .. } | Largest { .. } => files(false)?,
        FileInfo { file } => {
            let m = file.symlink_metadata()?;
            json!({"path":file,"bytes":m.len(),"symlink":m.is_symlink(),"directory":m.is_dir(),"readonly":m.permissions().readonly()})
        }
        Diff { staged } => json!({"diff":diff(staged)?}),
        Review { staged } => {
            let diff = diff(staged)?;
            let mut file = "";
            let mut findings = Vec::new();
            for (i, line) in diff.lines().enumerate() {
                if let Some(name) = line.strip_prefix("+++ ") {
                    file = name;
                    continue;
                }
                if line.starts_with('+') {
                    for pattern in ["unwrap(", "panic!(", "unsafe {", "TODO", "FIXME"] {
                        if line.contains(pattern) {
                            findings.push(json!({"file":file,"diff_line":i+1,"pattern":pattern}));
                        }
                    }
                }
            }
            json!({"method":"added-line pattern scan","findings":findings})
        }
        TestGaps | Triage => {
            let mut candidates = Vec::new();
            for f in index::all_files()? {
                if f.path.extension().is_some_and(|e| e == "rs") && !f.path.starts_with("tests") {
                    let path = f.path.to_str().context("invalid path")?;
                    if index::fresh_source(path)?
                        .is_some_and(|s| !s.contains("#[test]") && !s.contains("#[cfg(test)]"))
                    {
                        candidates.push(f.path);
                    }
                }
            }
            json!({"method":"no inline Rust test marker; not measured coverage","candidates":candidates})
        }
        Report => json!({"index":stats()?,"rust":structure("architecture",None)?}),
        Plan { goal } => {
            json!({"goal":goal,"inspect":esprit_rag::context(&goal)?,"execution":false})
        }
        Explain { file } | Annotate { file } | Drift { file } => {
            ensure!(
                Path::new(&file).extension().is_some_and(|e| e == "rs"),
                "Rust source required"
            );
            let source = index::fresh_source(&file)?.context("not indexed or stale")?;
            let outline = structure("outline", Some(&file))?;
            json!({"outline":outline,"lines":source.lines().count(),"doc_comment_lines":source.lines().filter(|line|line.trim_start().starts_with("///")).count(),"analysis":"syntax only, not semantic drift"})
        }
        _ => anyhow::bail!("unsupported analysis"),
    })
}

/// Move evidence from working-tree-changed files first (stable within groups).
pub fn boost_changed(mut evidence: Vec<esprit_rag::Evidence>) -> Vec<esprit_rag::Evidence> {
    let Ok(diff) = diff(false) else {
        return evidence;
    };
    let changed: std::collections::HashSet<&str> = diff
        .lines()
        .filter_map(|l| l.strip_prefix("+++ b/"))
        .collect();
    if changed.is_empty() {
        return evidence;
    }
    evidence.sort_by_key(|e| !changed.contains(e.path.as_str()));
    for e in &mut evidence {
        if changed.contains(e.path.as_str()) {
            e.reason.push_str("+changed");
        }
    }
    evidence
}

pub fn evidence_markdown(evidence: &[esprit_rag::Evidence], explain: bool) -> String {
    let mut out = String::from("# Context evidence\n");
    for (i, e) in evidence.iter().enumerate() {
        out.push_str(&format!(
            "\n## [{}] {}:{}-{}\n_fingerprint {}",
            i + 1,
            e.path,
            e.start,
            e.end,
            &e.fingerprint[..12.min(e.fingerprint.len())]
        ));
        if explain {
            out.push_str(&format!(
                " · reason {} · score {:.3} · fresh {}",
                e.reason, e.score, e.fresh
            ));
        }
        out.push_str(&format!("\n~~~\n{}\n~~~\n", e.excerpt));
    }
    out
}

#![forbid(unsafe_code)]
mod config;

pub use config::Config;

use anyhow::{ensure, Context, Result};
use directories::ProjectDirs;
use rusqlite::{Connection, OptionalExtension};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub fn home() -> Result<PathBuf> {
    let path = match env::var_os("ESPRIT_HOME") {
        Some(p) => PathBuf::from(p),
        None => ProjectDirs::from("dev", "esprit", "esprit")
            .context("set ESPRIT_HOME to an absolute directory")?
            .data_local_dir()
            .to_owned(),
    };
    ensure!(path.is_absolute(), "ESPRIT_HOME must be absolute");
    fs::create_dir_all(&path)?;
    Ok(path.canonicalize()?)
}

pub fn state_dir() -> Result<PathBuf> {
    let root = env::current_dir()?.canonicalize()?;
    workspace_dir(&root)
}

pub fn workspace_dir(root: &Path) -> Result<PathBuf> {
    let identity = root.to_str().context("workspace path must be UTF-8")?;
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        let m = root.metadata()?;
        format!("{}:{}:{identity}", m.dev(), m.ino())
    };
    let id = esprit_utils::sha256(identity);
    let dir = home()?.join("workspaces").join(id);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    ensure!(
        dir.canonicalize()? == dir,
        "unexpected symlink in workspace state"
    );
    Ok(dir)
}

pub struct Registry(Connection);
impl Registry {
    pub fn open() -> Result<Self> {
        let db = Connection::open(home()?.join("registry.sqlite"))?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS roots(name TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, active INTEGER NOT NULL DEFAULT 0);
            CREATE UNIQUE INDEX IF NOT EXISTS selection ON roots(active) WHERE active=1;")?;
        Ok(Self(db))
    }
    pub fn add(&self, path: &Path, name: Option<&str>) -> Result<PathBuf> {
        let root = path.canonicalize()?;
        ensure!(root.is_dir(), "not a directory");
        let name = name
            .or_else(|| root.file_name()?.to_str())
            .context("specify --name")?;
        ensure!(
            !name.trim().is_empty() && !name.contains(char::is_control),
            "invalid workspace name"
        );
        self.0.execute("INSERT INTO roots(name,path) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET path=excluded.path WHERE roots.path=excluded.path",
            [name,root.to_str().context("workspace path must be UTF-8")?])
            .context("already registered under a different name")?;
        ensure!(
            self.resolve(Some(name))? == root,
            "name already used; specify --name"
        );
        Ok(root)
    }
    pub fn list(&self) -> Result<Vec<(String, String, bool)>> {
        let mut q = self
            .0
            .prepare("SELECT name,path,active FROM roots ORDER BY name")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    pub fn select(&mut self, name: &str) -> Result<PathBuf> {
        let path = self.resolve(Some(name))?;
        let tx = self.0.transaction()?;
        tx.execute("UPDATE roots SET active=0 WHERE active=1", [])?;
        ensure!(
            tx.execute(
                "UPDATE roots SET active=1 WHERE name=? AND path=?",
                rusqlite::params![name, path.to_str()]
            )? == 1,
            "registration changed"
        );
        tx.commit()?;
        Ok(path)
    }
    pub fn remove(&self, name: &str) -> Result<()> {
        ensure!(
            self.0.execute("DELETE FROM roots WHERE name=?", [name])? == 1,
            "unknown workspace"
        );
        Ok(())
    }
    pub fn resolve(&self, name: Option<&str>) -> Result<PathBuf> {
        let cwd = env::current_dir()?.canonicalize()?;
        let path = if let Some(n) = name {
            self.0
                .query_row("SELECT path FROM roots WHERE name=?", [n], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                .context("unknown workspace")?
                .into()
        } else {
            let roots = self.list()?;
            let registered = roots
                .iter()
                .filter(|(_, p, _)| cwd.starts_with(p))
                .max_by_key(|(_, p, _)| p.len())
                .map(|(_, p, _)| PathBuf::from(p));
            let repository = cwd
                .ancestors()
                .find(|p| p.join(".git").exists())
                .map(Path::to_owned);
            registered
                .into_iter()
                .chain(repository)
                .max_by_key(|p| p.components().count())
                .or_else(|| {
                    roots
                        .iter()
                        .find(|(_, _, active)| *active)
                        .map(|(_, p, _)| PathBuf::from(p))
                })
                .unwrap_or(cwd)
        };
        ensure!(
            path.is_dir() && path.canonicalize()? == path,
            "workspace moved; remove registration and add the new root"
        );
        Ok(path)
    }
}

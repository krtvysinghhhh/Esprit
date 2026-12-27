#![forbid(unsafe_code)]
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

// ── Known models ─────────────────────────────────────────────────────────────

/// A model entry in the registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    pub id: &'static str,
    pub display: &'static str,
    pub description: &'static str,
    pub url: &'static str,
    pub filename: &'static str,
    /// Expected file size in bytes (approximate, not an integrity check).
    pub size_bytes: u64,
    pub kind: ModelKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModelKind {
    /// General-purpose language model.
    Llm,
    /// Embedding model (returns vectors, not text).
    Embedding,
}

/// All models Esprit knows about, with informational source URLs.
pub const REGISTRY: &[ModelEntry] = &[
    ModelEntry {
        id: "qwen3:0.6b",
        display: "Qwen3 0.6B (default, fast)",
        description: "Small but capable bilingual model. ~390 MB.",
        url: "https://huggingface.co/Qwen/Qwen3-0.6B-GGUF/resolve/main/qwen3-0.6b-q4_k_m.gguf",
        filename: "qwen3-0.6b-q4_k_m.gguf",
        size_bytes: 409_000_000,
        kind: ModelKind::Llm,
    },
    ModelEntry {
        id: "qwen3:1.7b",
        display: "Qwen3 1.7B (balanced)",
        description: "Better reasoning, more memory. ~1.1 GB.",
        url: "https://huggingface.co/Qwen/Qwen3-1.7B-GGUF/resolve/main/qwen3-1.7b-q4_k_m.gguf",
        filename: "qwen3-1.7b-q4_k_m.gguf",
        size_bytes: 1_100_000_000,
        kind: ModelKind::Llm,
    },
    ModelEntry {
        id: "nomic-embed",
        display: "Nomic Embed Text v1.5 (semantic search)",
        description: "High-quality embedding model. ~80 MB.",
        url: "https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF/resolve/main/nomic-embed-text-v1.5.Q4_K_M.gguf",
        filename: "nomic-embed-text-v1.5.Q4_K_M.gguf",
        size_bytes: 80_000_000,
        kind: ModelKind::Embedding,
    },
];

// ── Paths ─────────────────────────────────────────────────────────────────────

/// Local registry directory. Discovery never creates model files.
pub fn models_dir() -> Result<PathBuf> {
    let dir = esprit_config::state_dir()?.join("models");
    if dir.try_exists()? {
        let meta = fs::symlink_metadata(&dir)?;
        ensure!(
            meta.is_dir(),
            "Expected a local models directory: {}",
            dir.display()
        );
    }
    Ok(dir)
}

fn check_filename(filename: &str) -> Result<()> {
    ensure!(
        !filename.contains(['/', '\\', ':', '\0'])
            && filename.trim() == filename
            && Path::new(filename)
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf")),
        "Expected a single GGUF filename"
    );
    Ok(())
}

pub fn model_path(filename: &str) -> Result<PathBuf> {
    check_filename(filename)?;
    Ok(models_dir()?.join(filename))
}

/// Cheap structural preflight only. Use trusted local files; llama.cpp parses the full model.
pub fn validate_gguf(path: &Path) -> Result<()> {
    check_filename(
        path.file_name()
            .and_then(|n| n.to_str())
            .context("Invalid model filename")?,
    )?;
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("Cannot inspect local model {}", path.display()))?;
    ensure!(
        meta.is_file() && meta.len() > 24,
        "Expected a regular GGUF file: {}",
        path.display()
    );
    let mut header = [0; 24];
    fs::File::open(path)?.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"GGUF" && matches!(u32::from_le_bytes(header[4..8].try_into()?), 2 | 3),
        "Invalid or unsupported GGUF header"
    );
    let tensors = u64::from_le_bytes(header[8..16].try_into()?);
    let fields = u64::from_le_bytes(header[16..24].try_into()?);
    ensure!(
        tensors > 0
            && fields > 0
            && tensors
                .saturating_mul(24)
                .saturating_add(fields.saturating_mul(13))
                < meta.len() - 24,
        "Invalid or truncated GGUF model"
    );
    Ok(())
}

// ── Lookup ────────────────────────────────────────────────────────────────────

/// Find a registry entry by model ID (e.g. `"qwen3:0.6b"`).
pub fn lookup(id: &str) -> Option<&'static ModelEntry> {
    REGISTRY.iter().find(|e| e.id == id)
}

/// The default LLM model entry.
pub fn default_llm() -> &'static ModelEntry {
    &REGISTRY[0]
}

/// The default embedding model entry.
pub fn default_embed() -> &'static ModelEntry {
    &REGISTRY[2]
}

/// A present but invalid model is not usable.
pub fn is_installed(entry: &ModelEntry) -> Result<bool> {
    Ok(validate_gguf(&model_path(entry.filename)?).is_ok())
}

pub fn require(entry: &ModelEntry) -> Result<PathBuf> {
    let path = model_path(entry.filename)?;
    validate_gguf(&path).with_context(|| {
        format!(
            "Install a trusted local {} GGUF at {}",
            entry.id,
            path.display()
        )
    })?;
    Ok(path)
}

/// No registry entry has a pinned, verified digest yet.
pub fn pull(entry: &ModelEntry) -> Result<PathBuf> {
    bail!(
        "Model downloads disabled: no verified checksum for {}. Supply a trusted local GGUF.",
        entry.id
    )
}

/// Remove an installed model.
pub fn remove(entry: &ModelEntry) -> Result<()> {
    let path = model_path(entry.filename)?;
    if path.exists() {
        fs::remove_file(&path)?;
    }
    Ok(())
}

// ── Listing ───────────────────────────────────────────────────────────────────

/// Return all models with their installation status.
pub fn list_status() -> Result<Vec<(&'static ModelEntry, bool)>> {
    let mut out = Vec::new();
    for entry in REGISTRY {
        let installed = is_installed(entry)?;
        out.push((entry, installed));
    }
    Ok(out)
}

// ── Path resolution for AI backends ──────────────────────────────────────────

fn resolve(selection: Option<&str>, default: &ModelEntry) -> Result<PathBuf> {
    let Some(value) = selection else {
        return model_path(default.filename);
    };
    if let Some(entry) = lookup(value) {
        ensure!(
            entry.kind == default.kind,
            "Incorrect model kind for {value}"
        );
        return model_path(entry.filename);
    }
    let path = Path::new(value);
    ensure!(
        path.is_absolute(),
        "Expected a known model ID or absolute local GGUF path"
    );
    Ok(path.to_owned())
}

fn selected(var: &str, default: &ModelEntry) -> Result<PathBuf> {
    let selection = std::env::var_os(var);
    let value = selection
        .as_ref()
        .map(|s| s.to_str().context("Invalid model selection"))
        .transpose()?;
    resolve(value, default).with_context(|| format!("Invalid {var}"))
}

fn checked(path: PathBuf) -> Result<PathBuf> {
    validate_gguf(&path)
        .with_context(|| format!("Expected a trusted local GGUF at {}", path.display()))?;
    Ok(path)
}

/// ESPRIT_MODEL accepts a registry ID or an absolute local GGUF path.
pub fn active_llm_path() -> Result<PathBuf> {
    if std::env::var_os("ESPRIT_MODEL").is_none() {
        let configured = esprit_config::Config::load()?.ai_model;
        if Path::new(&configured).is_absolute() {
            return checked(configured.into());
        }
    }
    checked(selected("ESPRIT_MODEL", default_llm())?)
}

/// ESPRIT_EMBED_MODEL accepts a registry ID or an absolute local GGUF path.
pub fn active_embed_path() -> Result<PathBuf> {
    checked(selected("ESPRIT_EMBED_MODEL", default_embed())?)
}

pub fn optional_embed_path() -> Result<Option<PathBuf>> {
    let path = selected("ESPRIT_EMBED_MODEL", default_embed())?;
    if !path.try_exists()? {
        return Ok(None);
    }
    checked(path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selections_fail_closed() {
        for name in [
            "../a.gguf",
            "a/b.gguf",
            "a\\b.gguf",
            "/a.gguf",
            "a.part",
            "",
        ] {
            assert!(check_filename(name).is_err());
        }
        for id in ["unknown", "nomic-embed", "https://example.org/a.gguf"] {
            assert!(resolve(Some(id), default_llm()).is_err());
        }
        assert!(resolve(Some(default_llm().id), default_embed()).is_err());
        assert!(pull(default_llm())
            .unwrap_err()
            .to_string()
            .contains("disabled"));
    }

    #[test]
    fn preflight_checks_regular_files_and_header() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a.gguf");
        assert_eq!(resolve(path.to_str(), default_llm())?, path);
        assert!(validate_gguf(&path).is_err());
        let mut bytes = [0u8; 128];
        for (offset, value) in [
            (0, &b"GGUF"[..]),
            (4, &[3][..]),
            (8, &[1][..]),
            (16, &[1][..]),
        ] {
            fs::write(&path, bytes)?;
            assert!(validate_gguf(&path).is_err());
            bytes[offset..offset + value.len()].copy_from_slice(value);
        }
        fs::write(&path, bytes)?;
        validate_gguf(&path)?;
        #[cfg(unix)]
        {
            let link = dir.path().join("link.gguf");
            std::os::unix::fs::symlink(&path, &link)?;
            assert!(validate_gguf(&link).is_err());
        }
        fs::write(&path, &bytes[..24])?;
        assert!(validate_gguf(&path).is_err());
        Ok(())
    }
}

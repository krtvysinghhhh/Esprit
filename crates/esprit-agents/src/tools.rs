//! Strict local operations. Only `create_directory` can mutate the workspace.
use anyhow::Result;
use serde_json::Value;

/// Execute one JSON object relative to the canonical current directory.
/// The caller must display the complete preview and require affirmative consent.
pub fn execute(input: &str, approve: impl FnOnce(&str) -> bool) -> Result<Value> {
    #[cfg(unix)]
    {
        local::run(
            &std::env::current_dir()?.canonicalize()?,
            &esprit_config::state_dir()?,
            input,
            approve,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (input, approve);
        anyhow::bail!("workspace tools require Unix descriptor-relative filesystem operations")
    }
}

#[cfg(unix)]
mod local;

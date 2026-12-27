#![forbid(unsafe_code)]
#[cfg(not(feature = "native"))]
pub fn embed(_: &str) -> anyhow::Result<Option<Vec<f32>>> {
    anyhow::bail!("Local embeddings unavailable: rebuild with the native feature")
}

#[cfg(not(feature = "native"))]
pub fn embed_for_model(text: &str, _: &str) -> anyhow::Result<Option<Vec<f32>>> {
    embed(text)
}

#[cfg(feature = "native")]
pub use native::{embed, embed_for_model};

#[cfg(feature = "native")]
mod native {
    use anyhow::{anyhow, ensure, Result};
    use esprit_ai::backend;
    use llama_cpp_2::{
        context::params::LlamaContextParams,
        llama_batch::LlamaBatch,
        model::{params::LlamaModelParams, AddBos, LlamaModel},
    };
    use std::{
        num::NonZeroU32,
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    struct Cached {
        path: PathBuf,
        fingerprint: String,
        model: Arc<LlamaModel>,
    }

    fn embed_model(fingerprint: &str) -> Result<Option<Arc<LlamaModel>>> {
        static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
        let Some(path) = esprit_models::optional_embed_path()? else {
            return Ok(None);
        };
        let mut cache = CACHE
            .lock()
            .map_err(|_| anyhow!("Embedding model cache poisoned"))?;
        if let Some(cached) = cache.as_ref() {
            if cached.path == path && cached.fingerprint == fingerprint {
                return Ok(Some(Arc::clone(&cached.model)));
            }
        }
        let model = Arc::new(
            LlamaModel::load_from_file(backend()?, &path, &LlamaModelParams::default())
                .map_err(|e| anyhow!("Cannot load embedding model {}: {e}", path.display()))?,
        );
        *cache = Some(Cached {
            path,
            fingerprint: fingerprint.to_owned(),
            model: Arc::clone(&model),
        });
        Ok(Some(model))
    }

    /// Generate an embedding vector for `text`.
    ///
    /// Returns `Ok(None)` if the embedding model is not installed (the caller
    /// should degrade gracefully to keyword-only search rather than erroring).
    pub fn embed(text: &str) -> Result<Option<Vec<f32>>> {
        embed_for_model(text, "")
    }

    /// Include the caller's content fingerprint in the local model cache key.
    pub fn embed_for_model(text: &str, fingerprint: &str) -> Result<Option<Vec<f32>>> {
        let model = match embed_model(fingerprint)? {
            Some(m) => m,
            None => return Ok(None), // not installed — degrade gracefully
        };

        let bk = backend()?;

        let ctx_params = LlamaContextParams::default()
            .with_n_ctx(Some(NonZeroU32::new(512).expect("n_ctx non-zero")))
            .with_n_batch(512)
            .with_embeddings(true);

        let mut ctx = model
            .new_context(bk, ctx_params)
            .map_err(|e| anyhow!("Embedding context failed: {e}"))?;

        let tokens = model
            .str_to_token(text, AddBos::Always)
            .map_err(|e| anyhow!("Embed tokenise failed: {e}"))?;

        ensure!(!tokens.is_empty(), "Empty embedding input");
        let tokens = &tokens[..tokens.len().min(512)];

        let mut batch = LlamaBatch::new(tokens.len(), 1);
        for (i, &token) in tokens.iter().enumerate() {
            batch
                .add(token, i as i32, &[0], i == tokens.len() - 1)
                .map_err(|e| anyhow!("Embed batch add: {e}"))?;
        }

        ctx.decode(&mut batch)
            .map_err(|e| anyhow!("Embed decode: {e}"))?;

        // Sequence-level pooled embedding (mean pool over sequence 0)
        let emb = ctx
            .embeddings_seq_ith(0)
            .map_err(|e| anyhow!("Embeddings extraction failed: {e}"))?;

        ensure!(
            emb.iter().all(|x| x.is_finite()) && emb.iter().any(|&x| x != 0.0),
            "Invalid embedding"
        );
        Ok(Some(emb.to_vec()))
    }
}

/// Returns `true` if the embedding model is installed and ready.
pub fn is_available() -> bool {
    cfg!(feature = "native") && esprit_models::active_embed_path().is_ok()
}

#[cfg(all(test, not(feature = "native")))]
#[test]
fn disabled_embeddings_are_explicit() {
    assert!(!is_available());
    assert!(embed("hello").unwrap_err().to_string().contains("native"));
}

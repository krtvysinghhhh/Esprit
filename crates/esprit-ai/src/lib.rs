#![forbid(unsafe_code)]
#[cfg(feature = "http")]
mod http;
#[cfg(feature = "native")]
use anyhow::anyhow;
use anyhow::{bail, Result};
#[cfg(feature = "native")]
use anyhow::Context as _;
#[cfg(feature = "native")]
use llama_cpp_2::{
    context::params::LlamaContextParams,
    llama_backend::LlamaBackend,
    llama_batch::LlamaBatch,
    model::{params::LlamaModelParams, AddBos, LlamaModel},
    sampling::LlamaSampler,
};
#[cfg(feature = "native")]
use std::{num::NonZeroU32, sync::OnceLock};

// ── Backend (one per process) ─────────────────────────────────────────────────

/// Shared by inference and embeddings. Serialize initialization, including failure.
#[cfg(feature = "native")]
#[doc(hidden)]
pub fn backend() -> Result<&'static LlamaBackend> {
    static BACKEND: OnceLock<Result<LlamaBackend, String>> = OnceLock::new();
    BACKEND
        .get_or_init(|| {
            let mut backend =
                LlamaBackend::init().map_err(|e| format!("llama backend init: {e}"))?;
            backend.void_logs();
            Ok(backend)
        })
        .as_ref()
        .map_err(|e| anyhow!("{e}"))
}

// ── Public types ──────────────────────────────────────────────────────────────

/// Metadata returned alongside a generation response.
#[derive(Debug, Clone)]
pub struct AiMeta {
    /// Number of tokens generated.
    pub tokens: u64,
    /// Wall-clock time for generation in milliseconds.
    pub duration_ms: u64,
}

/// Inference client backed by a local GGUF model via llama.cpp.
///
/// Loading a model is expensive (~100–500 ms depending on size).
/// Reuse the same `Ai` instance for multiple calls where possible.
pub struct Ai {
    #[cfg(feature = "native")]
    model: Option<LlamaModel>,
    #[cfg(feature = "http")]
    endpoint: Option<http::Endpoint>,
    /// Maximum new tokens to generate per call.
    max_tokens: usize,
}

impl Ai {
    /// Load a model from a GGUF file path.
    #[cfg(feature = "native")]
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self> {
        esprit_models::validate_gguf(path.as_ref())?;
        let bk = backend()?;
        let params = LlamaModelParams::default();
        let model = LlamaModel::load_from_file(bk, path.as_ref(), &params).map_err(|e| {
            anyhow!(
                "Failed to load model from {}: {e}. Some GGUF variants (e.g. ternary PTQ) require a compatible external server: set ESPRIT_INFERENCE_URL and ESPRIT_LLAMA_SERVER_BIN to a matching llama-server build",
                path.as_ref().display()
            )
        })?;
        Ok(Self {
            model: Some(model),
            #[cfg(feature = "http")]
            endpoint: None,
            max_tokens: 1024,
        })
    }

    /// Load the model identified by `ESPRIT_MODEL` env var, or the default.
    /// An explicitly configured loopback endpoint (ESPRIT_INFERENCE_URL)
    /// takes precedence so compatible external servers (llama-prism,
    /// llama.cpp server, OpenAI-compatible runtimes) can serve models that
    /// stock embedded llama.cpp cannot.
    #[cfg(feature = "native")]
    pub fn default_model() -> Result<Self> {
        #[cfg(feature = "http")]
        if let Some(endpoint) = http::connect()? {
            return Ok(Self {
                model: None,
                endpoint: Some(endpoint),
                max_tokens: 1024,
            });
        }
        let path = esprit_models::active_llm_path()?;
        Self::load(path)
    }

    #[cfg(not(feature = "native"))]
    pub fn load(_: impl AsRef<std::path::Path>) -> Result<Self> {
        Self::default_model()
    }

    #[cfg(not(feature = "native"))]
    pub fn default_model() -> Result<Self> {
        #[cfg(feature = "http")]
        if let Some(endpoint) = http::connect()? {
            return Ok(Self {
                #[cfg(feature = "http")]
                endpoint: Some(endpoint),
                max_tokens: 1024,
            });
        }
        bail!("Local inference unavailable: rebuild with --features native, or set ESPRIT_INFERENCE_URL to a loopback server")
    }

    #[cfg(all(not(feature = "native"), feature = "http"))]
    fn generate<F: FnMut(&str)>(&self, prompt: &str, mut cb: F) -> Result<(String, AiMeta)> {
        let start = std::time::Instant::now();
        let Some(ep) = &self.endpoint else {
            bail!("no inference endpoint configured");
        };
        let (text, tokens) = http::generate(ep, prompt, self.max_tokens, &mut cb)?;
        Ok((
            text,
            AiMeta {
                tokens,
                duration_ms: start.elapsed().as_millis() as u64,
            },
        ))
    }

    #[cfg(not(any(feature = "native", feature = "http")))]
    fn generate<F: FnMut(&str)>(&self, _: &str, _: F) -> Result<(String, AiMeta)> {
        bail!("Local inference unavailable: rebuild with --features native, or set ESPRIT_INFERENCE_URL to a loopback server")
    }

    /// Override the maximum number of tokens to generate.
    pub fn with_max_tokens(mut self, n: usize) -> Self {
        self.max_tokens = n;
        self
    }

    /// Generate a response to `prompt` and return the text.
    pub fn ask(&self, prompt: &str) -> Result<String> {
        Ok(self.ask_with_meta(prompt)?.0)
    }

    /// Generate a response and stream each text piece to `cb`.
    pub fn ask_stream<F>(&self, prompt: &str, cb: F) -> Result<AiMeta>
    where
        F: FnMut(&str),
    {
        let (_, meta) = self.generate(prompt, cb)?;
        Ok(meta)
    }

    /// Generate a response and return the full text plus metadata.
    pub fn ask_with_meta(&self, prompt: &str) -> Result<(String, AiMeta)> {
        self.generate(prompt, |_| {})
    }

    /// Shared generation loop used by both streaming and buffered callers.
    #[cfg(feature = "native")]
    fn generate<F>(&self, prompt: &str, mut cb: F) -> Result<(String, AiMeta)>
    where
        F: FnMut(&str),
    {
        #[cfg(feature = "http")]
        if let Some(ep) = &self.endpoint {
            let start = std::time::Instant::now();
            let (text, tokens) = http::generate(ep, prompt, self.max_tokens, &mut cb)?;
            return Ok((
                text,
                AiMeta {
                    tokens,
                    duration_ms: start.elapsed().as_millis() as u64,
                },
            ));
        }
        let model = self.model.as_ref().context("no model loaded")?;
        let bk = backend()?;

        let ctx_params = LlamaContextParams::default()
            .with_n_ctx(Some(NonZeroU32::new(8192).expect("n_ctx must be non-zero")))
            .with_n_batch(512);

        let mut ctx = model
            .new_context(bk, ctx_params)
            .map_err(|e| anyhow!("Context creation failed: {e}"))?;

        let tokens = model
            .str_to_token(prompt, AddBos::Always)
            .map_err(|e| anyhow!("Tokenisation failed: {e}"))?;

        if tokens.is_empty() {
            bail!("Prompt produced zero tokens");
        }

        if self.max_tokens > 8192usize.saturating_sub(tokens.len()) || tokens.len() > 8192 {
            bail!("Prompt and output exceed the 8192-token context");
        }
        let mut batch = LlamaBatch::new(512, 1);
        for (chunk_index, chunk) in tokens.chunks(512).enumerate() {
            batch.clear();
            for (i, &token) in chunk.iter().enumerate() {
                let pos = chunk_index * 512 + i;
                batch
                    .add(token, pos as i32, &[0], pos + 1 == tokens.len())
                    .map_err(|e| anyhow!("Batch add failed: {e}"))?;
            }
            ctx.decode(&mut batch)
                .map_err(|e| anyhow!("Prefill decode failed: {e}"))?;
        }

        let mut sampler = LlamaSampler::chain_simple([
            LlamaSampler::top_p(0.9, 1),
            LlamaSampler::temp(0.7),
            LlamaSampler::dist(42),
        ]);
        let mut output = String::with_capacity(512);
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut n_cur = tokens.len();
        let start = std::time::Instant::now();
        let mut n_generated: u64 = 0;

        loop {
            let token = sampler.sample(&ctx, batch.n_tokens() - 1);
            sampler.accept(token);

            if model.is_eog_token(token) || n_generated as usize >= self.max_tokens {
                break;
            }

            if let Ok(piece) = model.token_to_piece(token, &mut decoder, false, None) {
                output.push_str(&piece);
                cb(&piece);
            }
            n_generated += 1;

            batch.clear();
            batch
                .add(token, n_cur as i32, &[0], true)
                .map_err(|e| anyhow!("Batch add failed: {e}"))?;
            n_cur += 1;

            ctx.decode(&mut batch)
                .map_err(|e| anyhow!("Decode failed: {e}"))?;
        }

        Ok((
            output,
            AiMeta {
                tokens: n_generated,
                duration_ms: start.elapsed().as_millis() as u64,
            },
        ))
    }

    /// Check whether the model file exists (no inference performed).
    pub fn is_available() -> bool {
        #[cfg(feature = "http")]
        if http::loopback_base().is_ok_and(|o| o.is_some()) {
            return true;
        }
        cfg!(feature = "native") && esprit_models::active_llm_path().is_ok()
    }
}

#[cfg(all(test, not(feature = "native")))]
mod tests {
    use super::*;
    #[test]
    fn disabled_inference_is_explicit() {
        assert!(!Ai::is_available());
        assert!(Ai::load("missing.gguf")
            .err()
            .unwrap()
            .to_string()
            .contains("native"));
        assert!(Ai::default_model().is_err());
    }
}

#[cfg(all(test, feature = "native"))]
#[test]
fn concurrent_backend_calls_share_one_instance() {
    let handles: Vec<_> = (0..4)
        .map(|_| std::thread::spawn(|| backend().unwrap()))
        .collect();
    for handle in handles {
        assert!(std::ptr::eq(handle.join().unwrap(), backend().unwrap()));
    }
}

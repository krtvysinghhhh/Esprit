//! OpenAI-compatible loopback inference (llama.cpp / llama-prism servers).
//! Only explicitly configured loopback URLs are ever contacted.
use anyhow::{bail, ensure, Context, Result};
use std::{
    env,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub struct Endpoint {
    pub base: String,
    owned: Option<Child>,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if let Some(mut child) = self.owned.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn loopback_base() -> Result<Option<String>> {
    let Some(raw) = env::var_os("ESPRIT_INFERENCE_URL") else {
        return Ok(None);
    };
    let raw = raw.to_str().context("ESPRIT_INFERENCE_URL must be UTF-8")?;
    let url = reqwest::Url::parse(raw).context("invalid ESPRIT_INFERENCE_URL")?;
    ensure!(
        url.scheme() == "http",
        "inference endpoint must be http loopback"
    );
    let host = url.host_str().unwrap_or_default();
    ensure!(
        matches!(host, "127.0.0.1" | "localhost" | "::1"),
        "inference endpoint must be loopback (127.0.0.1, localhost, ::1)"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "endpoint must not embed credentials"
    );
    Ok(Some(raw.trim_end_matches('/').to_string()))
}

fn client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()
        .context("build HTTP client")
}

/// Connect to the configured endpoint, spawning an owned server only when
/// ESPRIT_LLAMA_SERVER_BIN is explicitly set and the endpoint is not ready.
pub fn connect() -> Result<Option<Endpoint>> {
    let Some(base) = loopback_base()? else {
        return Ok(None);
    };
    let client = client()?;
    if client
        .get(format!("{base}/health"))
        .send()
        .is_ok_and(|r| r.status().is_success())
    {
        return Ok(Some(Endpoint { base, owned: None }));
    }
    let Some(bin) = env::var_os("ESPRIT_LLAMA_SERVER_BIN") else {
        bail!("no inference server answering at {base}; start one (e.g. llama-server) or set ESPRIT_LLAMA_SERVER_BIN");
    };
    let model = esprit_models::active_llm_path()?;
    let url = reqwest::Url::parse(&base)?;
    let port = url.port().unwrap_or(8080).to_string();
    let mut command = Command::new(bin);
    command
        .args(["-m"])
        .arg(&model)
        .args(["--host", "127.0.0.1", "--port", &port, "-c", "8192"]);
    // Backend-specific flags (e.g. prism's --reasoning off) are opt-in.
    if let Some(extra) = env::var_os("ESPRIT_LLAMA_SERVER_EXTRA_ARGS") {
        if let Some(extra) = extra.to_str() {
            command.args(extra.split_whitespace());
        }
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn configured llama server")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(180) {
        if client
            .get(format!("{base}/health"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(Some(Endpoint {
                base,
                owned: Some(child),
            }));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    bail!("owned llama server did not become ready within 180s");
}

pub fn generate(
    ep: &Endpoint,
    prompt: &str,
    max_tokens: usize,
    cb: &mut dyn FnMut(&str),
) -> Result<(String, u64)> {
    let body = serde_json::json!({
        "model": "local",
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": max_tokens,
        "stream": false,
        "temperature": 0.7,
    });
    let resp = client()?
        .post(format!("{}/v1/chat/completions", ep.base))
        .json(&body)
        .send()
        .context("inference request failed")?;
    let status = resp.status();
    let value: serde_json::Value = resp.json().context("invalid inference response")?;
    ensure!(status.is_success(), "inference server returned {status}");
    let message = &value["choices"][0]["message"];
    // Reasoning models may leave content empty within the token budget.
    let text = message["content"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| message["reasoning_content"].as_str())
        .context("inference response has no content")?
        .to_string();
    cb(&text);
    let tokens = value["usage"]["total_tokens"].as_u64().unwrap_or(0);
    Ok((text, tokens))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_http_endpoints_are_accepted() {
        for (raw, ok) in [
            ("http://127.0.0.1:8080", true),
            ("http://localhost:11434", true),
            ("https://127.0.0.1:8080", false),
            ("http://192.168.1.5:8080", false),
            ("http://user:pass@127.0.0.1:8080", false),
            ("http://example.com", false),
        ] {
            env::set_var("ESPRIT_INFERENCE_URL", raw);
            assert_eq!(loopback_base().is_ok(), ok, "{raw}");
        }
        env::remove_var("ESPRIT_INFERENCE_URL");
        assert!(loopback_base().unwrap().is_none());
    }
}

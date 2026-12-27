use anyhow::Result;
use esprit_ai::Ai;
use esprit_embeddings::embed;
use esprit_index::search;
use esprit_memory::{recall, remember};
use esprit_vectors::{nearest, store};
use std::fs;

const CONTEXT_CHARS: usize = 3_500;
const MAX_CONTEXT_FILES: usize = 8;

/// Ask a question against the indexed project, using hybrid retrieval
/// (keyword search + semantic vector search where embeddings are available).
pub fn ask(question: &str) -> Result<String> {
    let (answer, _meta) = ask_with_meta(question)?;
    Ok(answer)
}

/// Ask and stream the answer, returning the full text plus AI metadata.
pub fn ask_stream<F>(question: &str, mut cb: F) -> Result<(String, esprit_ai::AiMeta)>
where
    F: FnMut(&str),
{
    let prompt = build_prompt(question, &retrieve_paths(question));
    let ai = Ai::default_model()?;
    let mut answer = String::new();
    let meta = ai.ask_stream(&prompt, |chunk| {
        answer.push_str(chunk);
        cb(chunk);
    })?;
    persist(question, &answer);
    Ok((answer, meta))
}

/// Ask and return the answer plus AI metadata (token count, duration).
pub fn ask_with_meta(question: &str) -> Result<(String, esprit_ai::AiMeta)> {
    let prompt = build_prompt(question, &retrieve_paths(question));
    let ai = Ai::default_model()?;
    let (answer, meta) = ai.ask_with_meta(&prompt)?;
    persist(question, &answer);
    Ok((answer, meta))
}

/// Return only the list of source file paths that would be used as context
/// for the given question — useful for attribution display.
pub fn source_files(question: &str) -> Result<Vec<String>> {
    Ok(retrieve_paths(question))
}

/// Merge semantic and keyword hits, deduplicated and capped.
fn retrieve_paths(question: &str) -> Vec<String> {
    let query_vec = embed(question).ok().flatten();
    let mut paths: Vec<String> = Vec::new();

    if let Some(ref qv) = query_vec {
        if esprit_vectors::count().unwrap_or(0) > 0 {
            paths = nearest(qv, MAX_CONTEXT_FILES)
                .unwrap_or_default()
                .into_iter()
                .map(|(k, _)| k)
                .collect();
        }
    }

    for p in search(question).unwrap_or_default() {
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths.truncate(MAX_CONTEXT_FILES);
    paths
}

fn build_prompt(question: &str, paths: &[String]) -> String {
    let mut context = String::new();
    for file in paths {
        context.push_str(&format!("\n===== {} =====\n", file));
        if let Ok(text) = fs::read_to_string(file) {
            let snippet: String = text.chars().take(CONTEXT_CHARS).collect();
            context.push_str(&snippet);
        }
    }

    let history = recall(5)
        .unwrap_or_default()
        .into_iter()
        .rev() // oldest first so the model sees chronological order
        .map(|(q, a)| format!("User: {q}\nAssistant: {a}"))
        .collect::<Vec<_>>()
        .join("\n\n");

    let history_section = if history.is_empty() {
        String::new()
    } else {
        format!("# Conversation History\n\n{history}\n\n")
    };
    let context_section = if context.is_empty() {
        "No relevant project files were found for this query.".to_string()
    } else {
        format!("# Project Context\n{context}")
    };

    format!(
        r#"You are Esprit AI, an expert assistant with access to the user's indexed project.

Answer ONLY from the supplied context. If the answer is absent, say:
"I couldn't find that in the indexed project."

{history_section}{context_section}

# Question

{question}

Answer:"#
    )
}

/// Persist the exchange to memory and store an embedding for future recall.
fn persist(question: &str, answer: &str) {
    let _ = remember(question, answer);
    if let Some(av) = embed(answer).ok().flatten() {
        let key = format!("answer:{}", esprit_utils::sha256(question.as_bytes()));
        let _ = store(&key, &av);
    }
}

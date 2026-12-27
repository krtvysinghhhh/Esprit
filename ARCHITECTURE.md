# Architecture & Technical Design

**Esprit** is an air-gapped, local-first AI workspace and developer intelligence
layer built in Rust. It provides local project indexing, full-text and semantic
search, embedded llama.cpp inference, and RAG-based agent workflows.

---

## 1. System Topology

```mermaid
flowchart TD
    CLI["Esprit CLI (apps/esprit-cli)"]

    subgraph Workspace
        Config["Config (esprit-config)"]
        Platform["Doctor & File Watcher (esprit-platform)"]
        Filesystem["Duplicates & Organizer (esprit-filesystem)"]
        Index["SQLite + Tantivy Index (esprit-index)"]
    end

    subgraph Memory
        ChatMemory["Conversation Memory (esprit-memory)"]
        Vectors["Vector Store (esprit-vectors)"]
    end

    subgraph AI
        Models["Model Registry & Downloads (esprit-models)"]
        Embeddings["Embedding Model (esprit-embeddings)"]
        Inference["Embedded llama.cpp (esprit-ai)"]
        Rag["RAG & Agents (esprit-rag, esprit-agents, esprit-workflows)"]
    end

    CLI --> Config
    CLI --> Platform
    CLI --> Filesystem
    CLI --> Index
    CLI --> Rag
    Index --> Embeddings
    Index --> Vectors
    Platform --> Index
    Rag --> Index
    Rag --> ChatMemory
    Rag --> Vectors
    Rag --> Embeddings
    Rag --> Inference
    Inference --> Models
    Embeddings --> Models
```

---

## 2. Workspace Crates

| Crate / Directory | Responsibility |
| :--- | :--- |
| **`apps/esprit-cli`** | Primary CLI binary (`esprit`), command dispatch and terminal UI. |
| **`crates/esprit-core`** | Banner and version helpers. |
| **`crates/esprit-config`** | TOML configuration persisted in the user config directory. |
| **`crates/esprit-filesystem`** | SHA-256 file hashing, duplicate detection (size prefilter), and organizer. |
| **`crates/esprit-index`** | SQLite file metadata and dependency graph, Tantivy full-text index, regex search. |
| **`crates/esprit-memory`** | SQLite-backed conversation memory. |
| **`crates/esprit-vectors`** | SQLite-backed embedding storage and cosine nearest-neighbour search. |
| **`crates/esprit-models`** | Local GGUF registry, resumable downloads, and model lifecycle. |
| **`crates/esprit-embeddings`** | Local embedding generation via llama.cpp. |
| **`crates/esprit-ai`** | Local LLM loading and streaming/buffered generation via llama.cpp. |
| **`crates/esprit-rag`** | Hybrid retrieval (keyword + semantic), prompt construction, and persistence. |
| **`crates/esprit-agents`** | Chat, Code, and Search agent definitions. |
| **`crates/esprit-workflows`** | Explain, review, and search workflows over agents. |
| **`crates/esprit-platform`** | System diagnostics (`doctor`) and recursive filesystem watcher. |
| **`crates/esprit-telemetry`** | Tracing subscriber initialization. |
| **`crates/esprit-utils`** | SHA-256 helper. |

---

## 3. Local Model Provisioning & Inference Flow

1. **Storage Topology**:
   * **macOS**: `~/Library/Application Support/dev.esprit.esprit/models/`
   * **Linux**: `~/.local/share/esprit/models/`
   * **Windows**: `%LOCALAPPDATA%\esprit\models\`
2. **Registered Models**:
   * **Fast / Default LLM**: `qwen3:0.6b` (~390 MB).
   * **Balanced LLM**: `qwen3:1.7b` (~1.1 GB).
   * **Semantic Embedder**: `nomic-embed` (~80 MB).
3. **Hardware Acceleration**: on macOS, `llama-cpp-2` enables the Metal backend
   for embedded inference; other platforms use CPU execution.

---

## 4. Privacy & Zero-Telemetry Contract

* **Local by Default**: Indexing, embeddings, retrieval, and inference run locally.
* **Explicit Network Use**: Model downloads and update checks are user-initiated;
  routine CLI commands only read the local update cache.
* **Safe Execution**: Every LLM-proposed shell command requires explicit
  confirmation before execution.

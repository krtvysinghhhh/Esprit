# Esprit

Local-first workspace search and Rust code intelligence that works fully
offline. SQLite FTS5 lexical search, `syn`-based Rust structure, optional
local GGUF inference/embeddings, project-scoped memory, permissioned tools,
and a stdio MCP server. No telemetry, no implicit networking, no shell
execution of model output.

## Install

Verified local-binary installer (digest must come from a trusted source):

```bash
cargo build --release --locked -p esprit-cli
bash scripts/install.sh --prefix ~/.local --binary target/release/esprit \
  --sha256 "$(shasum -a 256 < target/release/esprit | cut -d' ' -f1)"
```

Native inference is an opt-in feature (compiles llama.cpp, Metal on macOS):

```bash
cargo build --release --locked -p esprit-cli --features native
```

## Quick start

```bash
export ESPRIT_HOME="$HOME/.local/share/esprit"   # or platform data dir
esprit workspace add .
esprit index .
esprit search "authenticate" --lang rust
esprit definition authenticate
esprit callers authenticate
esprit context "Where is authentication handled?"
esprit ask "Where is authentication handled?" --sources   # needs --features native
esprit memory add "build with cargo test"
esprit mcp serve                                            # stdio MCP
```

State lives under `ESPRIT_HOME/workspaces/<hash>/` (index, memory, vectors,
models) — never inside your sources. Removing a workspace registration
never deletes source files.

## Capability matrix

| Capability | Status |
|---|---|
| Incremental SQLite FTS5 indexing, gitignore/`.espritignore`, secret-file exclusion | Verified |
| Lexical search (literal, regex, filters, pagination, JSON) | Verified |
| Rust syntax symbols/definitions/references/callers/impact/graph (cached) | Verified |
| Evidence context with path/line/fingerprint, stale rejection | Verified |
| Optional embeddings + hybrid retrieval (`--features native`) | Implemented; no compatible local embedding model on this machine |
| Local GGUF generation (`--features native`, `ESPRIT_MODEL`) | Implemented; ternary Bonsai weights need a custom llama.cpp build — stock loader rejects them |
| Project-scoped memory (add/search/forget/export, secret refusal) | Verified |
| Permissioned tools (reads; directory creation needs exact approval) | Verified |
| MCP stdio (modern 2026-07-28 + legacy 2025-11-25) | Verified with independent client |
| Developer helpers (diff/review/test-gaps/storage/duplicates) | Implemented (pattern-based review, not coverage) |
| Resident daemon/API | Not implemented — no measured need |
| Multi-language structure (Python/TS/Swift/…) | Not implemented — Rust only |

## Privacy

Default commands make no network requests. The only network path is
`esprit update --check`, and only in builds with `--features updates`
(explicit, never automatic). `esprit privacy` prints this contract.
Indexed files get untrusted-data treatment in prompts; tools never run
shell strings.

## Measured performance (release, M2, `scripts/benchmark.py`, 100 searches)

| Files | Initial index | Unchanged reindex | Single-file update | Search p95 | State size |
|---:|---:|---:|---:|---:|---:|
| 1,000 | 90 ms | 43 ms | 9 ms | 8.4 ms | 0.4 MB |
| 10,000 | 509 ms | 329 ms | 9 ms | 8.1 ms | 3.1 MB |
| 100,000 | 9.9 s | 13.1 s | 22 ms | 12.3 ms | 32 MB |

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --release --locked
python3 scripts/mcp_test.py target/release/esprit
bash scripts/install_test.sh target/release/esprit
```

See `docs/engineering/IMPLEMENTATION_STATUS.md` for the evidence ledger and
remaining limitations.

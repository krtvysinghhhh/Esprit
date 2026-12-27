# Esprit integration ledger

Baseline preserved: snapshot `6b6e586` (97-file consolidation on `8add415`);
original `~/Projects/Esprit` checkout untouched. Integration branch
`integration/local-first` in `~/Projects/Esprit-integration`.

- P0 PRESERVE — TESTED. Snapshot via temp index, Gitleaks clean; canonical
  owner verified `krtvysinghhhh/Esprit`; remote `6dadb08` fetched read-only.
- P1 BUILD — TESTED. Stable toolchain (pinned 1.97.1 was incomplete);
  fmt/clippy(-D warnings)/tests/release all pass; native+updates feature
  clippy pass. 29 tests pass.
- P2 WORKSPACES — TESTED. Registry SQLite, canonical roots, nested repo
  discovery, per-workspace state under `ESPRIT_HOME`/`workspace_dir`,
  private (0700/0600, no-follow) state; removal never touches sources.
- P3 INDEX/SEARCH — TESTED. Transactional incremental SQLite FTS5 (trigram),
  gitignore + `.espritignore`, secret/binary/symlink/hardlink exclusion,
  hashes, stale pruning, verify/repair, schema v2 validation + v1 migration,
  `--file` targeted reconcile. Benchmarks in README (100k files).
- P4 RUST STRUCTURE — TESTED. `syn` symbols/defs/refs/callers/callees/impact/
  outline/graph/deps/architecture, persistent per-file syntax cache keyed by
  content hash; syntactic only, labeled as such. Other languages: NOT IMPLEMENTED.
- P5/P6 VECTORS/RAG — IMPLEMENTED, PARTIALLY VERIFIED. Chunked embeddings,
  model fingerprint, atomic rebuild, stale pruning, ranked fusion with
  lexical evidence; no compatible embedding GGUF exists on this machine, so
  semantic search fell back to lexical in the end-to-end run (verified path).
- P7 INFERENCE — IMPLEMENTED, BLOCKED BY MODEL FORMAT. Native build compiles,
  Metal backend initializes, GGUF header preflight works; local ternary
  Bonsai (PTQ1_0) is rejected by stock llama.cpp ("null result") because it
  requires the custom llama-prism build. No genuine generation observed.
  Resume: provide a stock GGUF (e.g. Qwen3 Q4_K_M) via `ESPRIT_MODEL`, rerun
  `esprit ask ... --sources` in a fixture (command in README).
- P8 MEMORY — TESTED. Workspace-scoped, secret refusal, forget/export/clear,
  bounded recall. Storage is plaintext SQLite in the private state dir
  (documented; encryption NOT IMPLEMENTED).
- P9 AGENT — TESTED. Typed JSON tools, Unix fd-relative confinement (no-follow),
  exact approval binding, target recheck after approval, cancel wins,
  append-only audit journals. Mutation surface is only `create_directory`.
  Non-Unix: fail-closed. `esprit os` shell execution removed.
- P10/P11 DEV/FILE — PARTIALLY VERIFIED. Diff/review require
  `ESPRIT_TRUST_GIT=1`; review is added-line pattern scan; test-gaps is a
  marker heuristic (never presented as coverage). Duplicates size→hash,
  hardlink-aware; organize is dry-run only.
- P12 MCP — TESTED. Stdio, modern 2026-07-28 discovery + legacy
  2025-11-25 initialize, 10 read-only tools, bounded frames, independent
  Python client under network-denied sandbox.
- P13 DAEMON/API — DEFERRED_WITH_REASON. No measured need; would add a
  resident process contrary to the product contract.
- P14 TUI — NOT IMPLEMENTED. Compact text welcome only; no Ratatui dashboard.
- P15 PERF — TESTED via `scripts/benchmark.py` (see README table). Unchanged
  full reindex still rescans (8.7 s @100k); single-file path is the fast path.
- P16 TESTS — TESTED locally (29 unit/integration + MCP + installer scripts).
  Cross-platform hosted CI is configured but has not run (branch unpublished).
- P17 CI/RELEASE — IMPLEMENTED, NOT PUBLISHED. One workflow (Linux/macOS/
  Windows, stable): fmt, strict clippy, tests, release, installer smoke,
  native check. Installers are local-binary + trusted SHA-256 with atomic
  replace/rollback; stale-asset publication workflows removed, Homebrew
  formula disabled pending a real release. Nothing pushed.
- P18 DOCS — TESTED. README rewritten to measured truth; this ledger.
  Per-topic docs pages not created (consolidated into README by design).
- P19 ACCEPTANCE — PARTIALLY VERIFIED. Fixture E2E (workspace add, index,
  search, definition, callers, context, memory isolation across two
  workspaces, denied tool op, semantic→lexical fallback, installer
  install/rollback, MCP under sandbox) passed. Generation, embeddings,
  hosted CI, Windows run, TUI, daemon: open items above.

Exact resume point: provide a stock-format GGUF LLM + embedding model, set
`ESPRIT_MODEL`/`ESPRIT_EMBED_MODEL`, run the README quick-start ask/embed
commands in a fixture, then publish the branch and watch CI.

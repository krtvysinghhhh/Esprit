# Changelog

All notable changes to this project will be documented in this file.

## [1.0.0] - 2026-12-22

### Changed

- Removed unused and stub crates, the desktop crate, dead scripts, and unreachable CLI commands (`daemon`, `plugin`, `dashboard`, `stats`).
- Deduplicated AI generation and RAG retrieval paths.
- `esprit search --regex` now works for keyword search and across workspaces.
- Duplicate detection now pre-filters by file size before hashing.
- Fixed UTF-8 truncation when embedding indexed source files.
- Model downloads now validate `206`/`Content-Range` before appending resumed bytes.
- Tantivy rebuilds now build into a temporary directory and swap atomically.
- `esprit os` now requires explicit confirmation for every LLM-proposed command.
- Update notifications now read only the local cache and no longer block CLI startup on network I/O.

### Added

- Regression tests for duplicate detection and regex matching.

## [0.1.0] - 2026-08-08

### Added

- Initial development release of the Esprit workspace.
- Base infrastructure for HTTP API and background daemon.
- Early implementations of Semantic search, RAG, and AI agents.

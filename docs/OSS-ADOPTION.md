# OSS adoption log

Policy: dependencies only under MIT/Apache-2.0/BSD/Unlicense/CC0
with attribution in `NOTICE`; mechanisms from other projects are
reimplemented, never copied. GPL/AGPL/FSL/proprietary = ideas only.
Full research: 2026-12-29 adoption report (stars/licenses/downloads
verified via GitHub + crates.io APIs that day).

## 2026-12-29 wave

| Adoption | Source | License | Where |
|---|---|---|---|
| `ignore` 0.4 gitignore-aware walker | ripgrep project (251.9M downloads) | MIT OR Unlicense | `fs_search` in dream-tools; symlink-escape guard + caps preserved, regression-tested |
| `similar` 2 unified diff | Armin Ronacher (302.4M downloads) | Apache-2.0 | `fs_compare` in dream-tools; insertion no longer marks every following line changed |
| Doom-loop detector | OpenCode mechanism (MIT) | MIT | Reimplemented `DoomLoopDetector` in dream-reasoning, wired into dream-runtime step loop |

## Next candidates (ranked, not yet adopted)

1. `rmcp` official MCP SDK (Apache-2.0) — replace hand-rolled MCP
   only after protocol-version compatibility spike.
2. Repo map: `tree-sitter` (MIT) + `petgraph` (MIT/Apache).
3. `notify` (CC0) file watching; `tantivy` (MIT) OR `lancedb`
   (Apache-2.0) retrieval — pick one, never both.
4. Bounded frozen memory (Hermes mechanism, MIT).

## Rejected

Claude Code code/prompts (proprietary), Crush (FSL), Zed GPL parts,
AutoGPT platform (Polyform), qdrant-client (server dependency),
swiftide (87.5k downloads, too small), local inference now
(mistral.rs/candle), framework-owned agent loop (rig/genai only
behind our own provider trait, if ever).

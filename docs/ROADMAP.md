# Roadmap — Dream Agent, Phases 1–8

We do not attempt to implement all 20 systems simultaneously. That
would create an enormous, fragile project. We build in phases.

## Phase 1 — Core foundation ✅ (v0.1.0)

- Rust workspace monorepo (16 crates)
- Multi-model provider system (11 adapters + demo + fallback)
- Agent execution loop (goal → plan → act → verify → replan)
- Tool registry (10 tools, permission-gated)
- Basic memory (SQLite + FTS5) and session persistence
- Event journal (append-only)
- CLI (`dream run/plan/chat/sessions/memory/config/tools/router/serve`)
- Permission engine (Observe / Supervised / Autonomous, default-deny)
- Intelligence Router + cost estimation
- Proof-of-completion verifier + independent Reviewer
- Evaluation Lab (records outcomes; never rewrites code/policies)
- MCP protocol types + read-only server; minimal HTTP API
- Lua skill loader + sandbox policy (execution in Phase 5)

## Phase 2 — Autonomous execution ✅ (v0.2.0)

- Filesystem tools (full): append/move/copy/delete (checkpoint + trash)/compare/ZIP extract/backups — done, 28 tools total
- Terminal with working-directory confinement and command history — done
- Git (status/log/diff/branch/commit, push/pull with explicit approval, PRs via `gh`, conflict detection, auto-rollback on failure) — done
- Sandboxed code execution (OS/container isolation; Docker / Bubblewrap / user-namespace / restricted process, detected at runtime) — done; Docker backend untested (no Docker in this VM)
- Task planning v2 (dependencies, retries with backoff, recovery) — done
- Checkpoints with rollback (`dream checkpoint list|create|restore|rollback`) — done
- Testing and verification (test generation, sandboxed execution, regression checks) — done
- Recovery mechanisms (replan / retry / ask user / roll back) — done
- MCP transport (stdio) — real MCP client and server; SSE remains for a later phase — done

## Phase 3 — Intelligence ✅ (v0.3.0)

- Deep research engine (System 4): multi-engine search
  (DuckDuckGo + Wikipedia, GitHub at depth deep), source
  credibility scoring, cross-source verification (2+ independent
  domains to verify), contradiction detection, citations, Markdown
  reports — done; `dream research`, `research_topic` tool (29th).
  Live smoke test: 12 real sources, 12 verified facts for
  "Rust programming language". Transport: shared `dream-http`
  layer (system TLS roots + env proxy + curl fallback) — done.
- Advanced memory (System 6): TF-IDF ranked retrieval (honestly
  labelled), knowledge-graph typed relations with BFS paths,
  session summarisation, context compression with pinned safety
  policy and goal, dedup, expiry (decisions never expire), project
  continuity via `dream resume` — done (vector index landed in
  Phase 5; see `docs/MEMORY.md`)
- Model routing v2 (System 1): `dream router benchmark` from
  recorded Lab history only ("no data yet" when empty), parallel
  reasoning with verification-score selection, uncertainty and
  contradiction detection in reasoning — done
- Multi-agent orchestration (System 5): dynamic teams, parallel
  groups, agent-to-agent messages via the event journal,
  independent agent memory, performance scores from Lab history,
  Reviewer-wins-on-evidence disagreement resolution, automatic
  reassignment, human intervention points — done;
  `dream team run` shows delegation
- Context management: token-budgeted context blocks, pinned
  safety policy + goal, per-project `dream-agent.yaml` — done
- Self-improvement through evaluations (System 12): `dream lab
  propose|list|apply|rollback`, config-level changes only,
  versioned and reversible, never rewrites code or safety
  policies — done
- 42 new tests (189 total, 0 failures); `cargo fmt --check`
  clean; `cargo clippy --workspace --all-targets` 0 warnings

## Phase 4 — Computer operation — done (v0.4.0, 2026-11-28)

- Browser automation (System 8): two drivers, never faked — HTTP-DOM
  (always available; fetch + DOM parse + form fill/submit + selector
  checks) and Chromium (`--dump-dom`, `--screenshot`) when a binary is
  installed. `dream browser open|click|type|shot|test|tabs|login`.
  Click/type on Chromium are STUBs (need CDP). No Playwright (not
  installed in the VM). See `docs/BROWSER.md` — done
- Visual computer control (System 2, safe subset): window list/focus
  via `wmctrl`, allowlisted app launching, clipboard via `xclip`/`xsel`,
  screen capture via `scrot`/`import`, screenshot understanding
  (PNG dimensions + tesseract OCR when installed), "Dream is controlling
  X" banner with pause/resume. `dream computer list|focus|launch|shot|
  clipboard|banner`. **No raw mouse/keyboard injection — deliberate
  safety limit.** See `docs/COMPUTER.md` — done
- Desktop applications, cross-application workflows: the visual
  verification loop — `dream verify-page <file>` opens a local HTML page
  the agent created, checks it renders, screenshots when possible, writes
  a Markdown report — done
- Screen recording: not done (screenshot + action history only)
- Action history: browser `history.jsonl` + event journal — done
- 43 new tests (232 total, 0 failures); `cargo fmt --check` clean;
  `cargo clippy --workspace --all-targets` 0 warnings. Live smoke test in
  the headless VM: verify-page PASS, real-web browser test PASS
  (example.com via curl fallback), 1password launch correctly refused,
  list/shot honestly report no display tooling.
- Honest limits: no real display tested (headless VM, no DISPLAY /
  chromium / wmctrl / scrot / xclip / tesseract); no Windows/macOS
  testing; no security audit; no benchmarks run

## Phase 5 — Extensibility ✅ (v0.5.0)

- Real Lua execution (`runtimes/lua`, mlua): sandboxed Lua 5.4,
  dangerous globals removed, 32 MiB memory + 2,000,000-instruction
  caps, capability interface (`list_files`, `read_file`,
  `calculator`) only, result validation — done; the
  `skills/project_inspector.lua` example executes for real, plus 3
  more example skills (`file_summarizer`, `todo_scanner`,
  `workspace_stats`) — done
- WASM plugins (`runtimes/wasm`, Wasmtime): real execution with a
  fuel limit (1,000,000), only `env.log` importable, ABI v1 — done;
  example plugin built for real from Rust (`plugins/example.wasm`,
  `add`/`describe`) — done
- Full MCP: SSE transport (client + server), prompts/resources
  support, server exposes the full tool registry with permission
  checks (Observe = 10 read-only tools), protocol `2026-03-19` —
  done
- Skill marketplace, local-first (`core/skills`): registry format
  with permissions manifest, versioning, install/uninstall/search/
  info/rate, keyword-based recommendations (labelled as such),
  `dream skill test` — done; no online store
- Plugin SDK + Developer API (`core/plugin-sdk`, `protocols/api`):
  Rust trait + Lua/WASM adapters, `dream plugin new`
  scaffolding, full Axum HTTP API (run/plan/sessions/memory/tools/
  skills, MCP SSE, token auth) — done
- Real vector index (`memory`): Ollama embeddings when available,
  otherwise TF-IDF vectors with cosine similarity, stored in
  SQLite, mode labelled honestly on every hit — done

## Phase 6 — User experience ✅ (v0.6.0)

- Web dashboard (`protocols/api/dashboard.html`, served at `GET /`):
  Home / Run a goal / Sessions / Memory explorer / Tools / Skills /
  Workflows / Monitor / Workspace — vanilla JS + fetch, no build
  step, 10 s polling (labelled as such, no WebSocket) — done;
  `dream serve [--open]`, `dream dashboard` — done
- Project workspace: `dream workspace init|show`, `dream-agent.yaml`
  + `.dream/` + `workflows/`, registered in memory for `dream resume`
  — done; `GET /v1/workspace` — done
- Visual workflow editor (`core/workflows`): JSON steps
  (tool/skill/research/run/team) with dependencies, validation
  (ids, kinds, references, cycles), topological execution with
  checkpoint + per-step evidence reports, dashboard editor
  (add/remove/reorder, save, save & run), 3 example workflows — done
- Agent monitoring (`core/monitor`): sessions, event counts, Lab
  evaluations (cost/success per provider, "no data yet" when empty),
  tool usage from workflow run reports — done; `dream monitor`,
  `GET /v1/monitor` — done
- Memory explorer: knowledge-graph SVG + decision history with
  reasons — done; `GET /v1/memory/graph` — done
- Desktop application: Tauri 2 scaffold (`apps/desktop/`) with tray
  menu and commands — done as a scaffold; **not compiled in this VM**
  (no WebKitGTK/GTK dev libs, no cargo-tauri), so no binary exists —
  see `docs/DESKTOP.md`
- 31 new tests (304 total, 0 failures); `cargo fmt --check` clean;
  `cargo clippy --workspace --all-targets` 0 warnings. Live smoke
  test: dashboard + API over real HTTP, research-then-write workflow
  end-to-end with the Demo provider, `dream monitor`, all 3 example
  workflows validated

## Phase 7 — Advanced capabilities ✅ (v0.7.0, 2026-11-28)

- Voice and multimodal workflows — done: `dream voice transcribe|speak|run` (whisper.cpp or OpenAI Whisper API, honest error when neither exists), `dream vision describe|ocr` (AI vision or labelled local analysis), `dream run --image`, dashboard Voice tab. 8 voice + 8 vision tests. See `docs/VOICE.md`, `docs/VISION.md`
- Advanced creative production — done: `dream create report|slides|summary|newsletter` (research-backed reports, HTML slide decks, extractive summaries, memory+research newsletters). 8 creative tests. See `docs/CREATIVE.md`
- Scheduled automation (full) — done: real 5-field cron in Rust, JSON store, `dream schedule add|list|remove|run-now|run`, runs while `dream serve` is alive, dashboard Monitor panel. 9 cron tests. See `docs/SCHEDULING.md`
- Cloud execution, distributed agents — done, local-first: `dream remote add|list|check|run` against the real Axum API, `dream serve --expose` with a token warning, `dream team run --remote`. **No hosted Dream cloud exists.** 3 remote tests + 5 API tests. See `docs/REMOTE.md`
- Data analysis — done: `dream analyze <csv|md>` with real computed stats. 10 analysis tests. See `docs/ANALYSIS.md`
- 62 new tests (366 total, 0 failures); `cargo fmt --check` clean; `cargo clippy --workspace --all-targets` 0 warnings. Live smoke test: voice transcribe (honest no-engine error), vision describe on a generated PNG, `dream create slides`, schedule run-now, remote run against a local `dream serve`, `dream analyze` on a real CSV

## Phase 8 — Public release ✅ (v1.0.0, 2026-11-28)

- Security audit — done: `cargo audit` over the dependency tree
  (see `docs/SECURITY-AUDIT-1.0.md` for the result), plus a
  code review of the permission engine, sandbox, MCP server and
  API auth. Two real findings fixed in 1.0.0: the terminal tool
  let `git push` / `cargo publish` bypass the Publish hard
  boundary, and file tools followed symlinks out of the
  workspace. API bearer-token comparison is now constant-time.
  The Phase 5 MCP Observe-mode git leak fix re-verified: still
  closed. `dream doctor` health checks — done.
- Benchmarks — done: a public, reproducible 10-task suite
  (`dream benchmark`, Demo provider + local tools) with results
  in `benchmarks/results/<date>.json`; see `docs/BENCHMARKS.md`
  for the real numbers from this VM. No comparison with any
  other agent is claimed.
- Documentation — done: docs index, CONTRIBUTING.md,
  CODE_OF_CONDUCT.md, SECURITY.md (vulnerability reporting),
  getting-started guide, full README rewrite accurate to 1.0.0.
- Installation packages — done: `scripts/install.sh` (builds
  from source, installs to `~/.local/bin`, verifies),
  `Dockerfile` (builds and runs `dream serve`; **not** built in
  this VM — no Docker there — and never pushed to a registry),
  `.github/workflows/ci.yml` (test/fmt/clippy) and `release.yml`
  (release binaries; at 1.0.0 neither had run on GitHub yet).
- Release — done: `docs/RELEASE-CHECKLIST-1.0.md`,
  `docs/RELEASE-NOTES-1.0.md`, CHANGELOG 1.0.0 entry.
- Community — done: skill + plugin contribution templates,
  issue/PR templates, GOVERNANCE.md (single maintainer: Polash).
- 31 new tests (397 total, 0 failures); `cargo fmt --check`
  clean; `cargo clippy --workspace --all-targets` 0 warnings.
  Live smoke test in the headless VM: `dream doctor` (healthy:
  7 pass, 1 warn, 0 fail, 6 info), the benchmark suite
  end-to-end (10/10, results in
  `benchmarks/results/2026-11-28.json` — the first attempts
  found and fixed two real bugs, see `docs/BENCHMARKS.md`),
  `scripts/install.sh` in a scratch prefix (installed binary
  runs, doctor healthy), and `dream run` with the Demo provider
  (Completed, `output.md` created)

## What is next (post-1.0)

All 8 phases are done. The repository is public, and v1.0.1 was
published on 2026-12-26 with unsigned binaries for Linux, macOS
and Windows. Still open on the post-1.0 roadmap: release signing,
Windows/macOS testing and a compiled desktop app, real
integrations (ten reliable ones before a hundred unreliable
ones), prompt-injection scanning of tool outputs, and an online
skill/plugin store. None of that is claimed in 1.0.1.

## Differentiators we are building toward

1. **Universal project continuity** — leave a project for three
   months, return, and continue without re-explaining everything.
2. **Self-organising agent workforce** — the coordinator creates
   specialised agents, distributes tasks, replaces failing workers.
3. **Proof-of-completion** — evidence (tests, builds, verified
   deployments), not a model's word.
4. **Intelligent model marketplace** — compare models on task
   performance, cost, latency, context and reliability.
5. **Universal computer operator** — APIs when available, browser
   automation when appropriate, visual control when necessary.
6. **Experience-based improvement** — learn from actual execution
   results, not imaginary self-learning.
7. **Transactional autonomy** — every important operation can be
   checkpointed, inspected and rolled back.
8. **Universal agent interoperability** — MCP, custom tools and
   third-party applications working together through standard
   protocols.

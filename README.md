# Dream Agent

[![CI](https://github.com/problemsolver-web/dream-agent/actions/workflows/ci.yml/badge.svg)](https://github.com/problemsolver-web/dream-agent/actions/workflows/ci.yml)
![License](https://img.shields.io/badge/license-MIT-green)
![Rust](https://img.shields.io/badge/Rust-stable-orange)

**An autonomous AI operating system — not just an agent that answers questions or writes code.**

Dream Agent understands a goal, researches it, makes decisions, uses computers, writes and executes code, manages projects, learns from previous work, collaborates with other agents, detects its own mistakes, and delivers finished results — with proof.

> **Status: 1.0.1 — Public Release (all 8 phases done).** The Rust runtime, multi-model router, tool registry, permission engine, memory and CLI work end-to-end today, plus Phase 2 (OS-sandboxed code execution, full filesystem/terminal/git tools, checkpoints with rollback, test generation/execution/regression, MCP stdio transport, Evaluation Lab v2), Phase 3 (deep research engine, advanced memory, model routing v2, multi-agent orchestration, context management, and self-improvement through evaluations), Phase 4 (browser automation, safe visual computer control, and the visual verification loop), Phase 5 (real Lua execution, WASM plugins, full MCP with SSE, local skill marketplace, plugin SDK, Axum API, real vector index), Phase 6 (web dashboard, project workspace, visual workflow editor, agent monitoring, memory explorer, and a Tauri desktop scaffold), Phase 7 (voice input/output, multimodal image input, creative production studio, scheduled automation, remote execution over the real API, distributed teams, and data analysis), and Phase 8: a security audit with fixes, a public benchmark suite, a health-check command, documentation, installation packages, and a community system. Everything in this README is labelled with the phase that delivered it. Nothing is claimed before it is built and tested.

## Five integrated capabilities

These are integrated capabilities, not separate features that barely communicate:

1. **Think** — understand complex goals, reason, research, plan and decide.
2. **Act** — operate computers, browsers, terminals, applications and APIs.
3. **Build** — create software, websites, games, applications and deliverables.
4. **Remember** — retain knowledge, project history, preferences and lessons.
5. **Improve** — evaluate its own work, detect failures, optimise workflows, get better over time.

## Architecture — 7 layers

```
L1  Experience            Desktop · Web UI · CLI · Voice · Developer API
L2  Application Services  Sessions · Projects · Tasks · Workflows · Settings · Notifications
L3  Intelligence Engine   Reasoning · Planning · Model routing · Context · Memory retrieval
L4  Autonomous Orchestration  Agent teams · Scheduler · Delegation · State machine · Recovery
L5  Execution             Tools · Browser · Terminal · Filesystem · Computer control · Lua · WASM
L6  Trust & Safety        Permissions · Policy engine · Sandboxes · Secrets · Audit · Rollback
L7  Local Infrastructure  SQLite · Vector index · Files · Processes · Local models · Event journal
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full diagram, including the Rust + Lua design.

## Stack

| Language | Purpose | Priority |
|---|---|---|
| Rust | Core engine and execution | Essential |
| TypeScript | Desktop UI and web dashboard | Essential |
| Lua | Custom scripting and skills | Optional |
| Python | AI/ML integrations and data science | Optional |
| SQL | Persistent data and memory | Essential |
| WASM | Portable sandboxed extensions | Recommended |

Core: Tokio, Serde, rusqlite/SQLite, Tracing, mlua, Wasmtime, Tauri, Axum.

## Quick start

See [docs/GETTING-STARTED.md](docs/GETTING-STARTED.md) for the full guide. The short version:

```bash
# Install Rust (if needed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source ~/.cargo/env

# Install from source (builds the release binary to ~/.local/bin/dream)
./scripts/install.sh

# Check the install
dream doctor

# Run — no API key needed (Demo provider runs offline)
dream run "Create a file with a hello message" --mode autonomous
dream plan "Build me a website"
dream router
dream tools
dream chat
dream sessions
dream memory search bakery

# Or build and test from the checkout without installing:
cargo test --workspace        # 465 tests at 1.0.1
cargo clippy --workspace --all-targets
cargo fmt --all
cargo run -p dream-cli -- run "Create a file with a hello message" --mode autonomous
```

Or install the binary and use it directly:

```bash
cargo install --path apps/cli
dream run "Create a file with a hello message" --mode autonomous
```

### Use a real model

```bash
export OPENAI_API_KEY=sk-...      # OpenAI
export ANTHROPIC_API_KEY=...      # Anthropic
export GOOGLE_API_KEY=...         # Gemini
export DEEPSEEK_API_KEY=...       # DeepSeek
export GROQ_API_KEY=...           # Groq (fast/cheap default)
export OPENROUTER_API_KEY=...     # OpenRouter
# Ollama needs no key:
ollama serve && ollama pull llama3.1
```

Without a key, the chain is `ollama → demo`; with a key, `<provider> → ollama → demo`. Keys are read from the environment only — never from code or config files.

## What works in Phase 1

- **Agent loop** — goal → plan → delegate → act → observe → verify with evidence → replan on failure → report. A task is only marked complete with proof (file exists, exit code 0, computed result, passing test). See `core/runtime`.
- **Intelligence Router** — per-task-type model selection (simple → fast/cheap, research → strong, coding → high-reasoning, review → independent second model, vision → vision model, private → local Ollama, verification → a different model), user override in config, fallback chain, cost estimation before selection. See [docs/MODEL-ROUTER.md](docs/MODEL-ROUTER.md).
- **Tool registry** — 10 local tools, all through the permission engine: file read/write/list/search, terminal (allowlisted, no shell), git read-only, calculator (real parser), web fetch (domain allowlist, off by default). See [docs/TOOLS.md](docs/TOOLS.md).
- **Permission engine** — Observe / Supervised / Autonomous modes, default-deny, per-category grants, hard boundaries (secrets, publish, spend need explicit per-action approval in every mode), audit log, emergency stop. See [docs/SECURITY.md](docs/SECURITY.md).
- **Memory** — short-term in-memory buffer, SQLite conversations/decisions (with reasons)/attempts (error + fix + verification)/workflows/facts, FTS5 search, knowledge-graph edges, export and delete-all.
- **Multi-agent orchestration** — 15 agent specs, coordinator delegation, and an independent Reviewer that verifies evidence instead of trusting the implementer.
- **Sessions** — SQLite-persisted sessions so work survives restarts.
- **Event journal** — append-only JSON-lines audit trail.
- **Evaluation Lab** — records success rate, cost, latency and error class per run. It improves strategies from evidence; it never rewrites core code or safety policies.
- **MCP** — JSON-RPC protocol types and a read-only server tool list.
- **HTTP API** — `GET /health`, `GET /v1/status` (`dream serve`).
- **Lua skills** — loader + sandbox policy validated; example skill in `skills/project_inspector.lua`. Execution lands in Phase 5 (mlua).

## What works in Phase 2 (new in v0.2.0)

- **Sandboxed code execution** — untrusted code never runs on the host directly. Backends detected at runtime: Docker (full container, only when a working daemon exists), Bubblewrap (user + network namespaces, workspace-only writes, `/home` and `/root` hidden, env scrubbed, no network), user-namespace `unshare`, and a restricted process as last resort. The backend used and what it actually isolates is recorded in every result. See [docs/SANDBOX.md](docs/SANDBOX.md).
- **Full filesystem tools** — append, move/rename, copy, compare, backup, and delete that checkpoints first and moves to trash (restorable, never silent), plus path-traversal-safe ZIP extraction. 28 tools in total in v0.2.0 (29 in v0.3.0 with `research_topic`, 42 in v0.4.0 with browser + computer tools).
- **Full terminal** — working-directory confinement and a JSONL command history in the event data.
- **Full git** — branch list/create/switch, commit (checkpoint first, automatic rollback if the commit fails), push/pull only with explicit approval (publishing is a hard boundary), PR creation via `gh` when installed, merge-conflict detection that reports and never auto-resolves.
- **Checkpoints and rollback** — every run starts with a checkpoint; every meaningful change is recoverable. `dream checkpoint list|create|restore|rollback`. A failed Autonomous run rolls the workspace back automatically. See [docs/CHECKPOINTS.md](docs/CHECKPOINTS.md).
- **Task planning v2** — steps declare dependencies, run in topological order, steps whose dependencies failed are skipped instead of running against a broken state; retries with exponential backoff; recovery strategies (replan, retry, ask user, roll back).
- **Testing and verification** — test generation (skeletons for Rust/Python/JS), test execution in the sandbox (`cargo test` / `npm test` / `pytest` detected by project type), test-failure analysis, and regression checks against a baseline.
- **MCP transport** — real stdio client and server (`dream mcp serve|list|call`). The server is read-only by design. See [docs/MCP.md](docs/MCP.md).
- **Evaluation Lab v2** — per-run records now include recovery outcome, step count and evidence count, persisted in SQLite; `dream eval` prints the report.

## What works in Phase 3 (new in v0.3.0)

- **Deep research engine** — multi-engine search (DuckDuckGo + Wikipedia, GitHub at depth deep), credibility scoring, cross-source verification (2+ independent domains to verify), contradiction detection, citations, Markdown reports. `dream research "<topic>" --depth quick|deep`. Live verified: 12 real sources for "Rust programming language". The Planner can research before coding (`research_topic` tool, 29th). See [docs/RESEARCH.md](docs/RESEARCH.md).
- **Advanced memory** — TF-IDF ranked search, knowledge-graph relations with reasons (`decided_because` …), session summarisation, context compression that never drops the safety policy or the goal, dedup, expiry that never deletes decisions, and `dream resume <project>` for cross-session continuity. See [docs/MEMORY.md](docs/MEMORY.md).
- **Model routing v2** — `dream router benchmark` ranks providers only from recorded Lab history ("no data yet" when empty), parallel reasoning over 2–3 approaches picked by verification score, uncertainty and contradiction detection.
- **Multi-agent orchestration** — `dream team run "<goal>"` shows delegation across Planner/Researcher/Coder/Reviewer/Tester/Security/Documentation, parallel groups, agent-to-agent messages via the event journal, performance scores from real outcomes, Reviewer-wins-on-evidence disagreements, automatic reassignment, human intervention points. See [docs/ORCHESTRATION.md](docs/ORCHESTRATION.md).
- **Self-improvement through evaluations** — `dream lab propose|list|apply|rollback`: evidence-based, config-level-only, versioned and reversible proposals. Never rewrites code or safety policies.
- **Context management** — token-budgeted context blocks and per-project `dream-agent.yaml`.

## What works in Phase 4 (new in v0.4.0)

- **Browser automation** — two drivers, chosen at runtime and never faked: an HTTP-DOM driver (always available; fetch via the shared HTTP layer, DOM parsing for title/text/links/forms, form fill + submit, selector checks) and a Chromium driver (when a chromium binary is installed; `--headless=new --dump-dom` for the rendered DOM and `--screenshot` for a real PNG). `dream browser open|click|type|shot|test|tabs|login`. Multi-tab sessions persist across CLI invocations (`data/browser/session.json` + `history.jsonl`, credentials never recorded). Website testing: `dream browser test <url> --expect <selector>`. Click/type on the Chromium driver are STUBs — they need Chrome DevTools Protocol, which is not implemented in this phase; the error says so. See [docs/BROWSER.md](docs/BROWSER.md).
- **Visual computer control (safe subset)** — window list/focus via `wmctrl` when a display exists, application launching from an allowlist only (banking/health/messaging/password-manager apps are hard-refused before the allowlist is even checked), clipboard via `xclip`/`xsel`, screen capture via `scrot`/`import`, screenshot understanding (PNG dimensions + OCR via `tesseract` when installed, honest "no OCR available" otherwise). `dream computer list|focus|launch|shot|clipboard|banner`. The control banner ("Dream is controlling X", pause/resume/stop) is persisted so a later invocation can see it. See [docs/COMPUTER.md](docs/COMPUTER.md).
- **Visual verification loop** — `dream verify-page <file>` opens a local HTML page the agent created, checks it loads, checks the title and expected elements, screenshots it when Chromium is available, and writes a Markdown report to `data/shots/verify-<name>.md`. This is the build → launch → inspect → fix loop for System 3.
- **Error detection and recovery** — after each browser/computer interaction the expected state is verified (element present, window focused, file created); on failure the tool retries once with the other driver, then fails honestly instead of pretending success. Every interaction is recorded in the event journal and the browser action history.
- **Safety** — every computer action goes through the Phase 1 permission engine (Observe/Supervised/Autonomous) under the new `Browser` and `ComputerControl` categories; purchases are never auto-made. **No raw mouse/keyboard injection exists in this phase — deliberately.** That is a safety limit, documented in [docs/COMPUTER.md](docs/COMPUTER.md), not a missing feature we hid.
- **42 tools in total** (13 new in Phase 4). See [docs/TOOLS.md](docs/TOOLS.md).

## What works in Phase 5 (new in v0.5.0)

- **Real Lua execution** — the `skills/project_inspector.lua` example now executes for real (mlua, Lua 5.4): dangerous globals (`io`, `os`, `package`, `debug`, `dofile`, `loadfile`, `load`, `require`) removed, 32 MiB memory limit, 2,000,000-instruction budget via hook, `print` captured, capability interface only (`list_files` workspace-confined, `read_file` 256 KiB cap, `calculator` via the tested parser), output validation (must be a table with boolean `success`). 3 more example skills: `file_summarizer`, `todo_scanner`, `workspace_stats`. `dream skill run <skill.lua>` / `dream skill test <skill.lua>`. See [docs/SKILLS.md](docs/SKILLS.md).
- **WASM plugins** — real execution with Wasmtime: fuel limit (1,000,000 instructions per call), only `env.log` importable, ABI v1. The example plugin is built for real from Rust (`plugins/example.wasm`, `add`/`describe`). `dream wasm run plugins/example.wasm add 40 2` → `42`. See [docs/WASM.md](docs/WASM.md).
- **Full MCP** — SSE transport (client + server) in addition to stdio, prompts/resources support (`plan-goal`, `review-changes`; `dream://status`, `dream://tools`), and the server now exposes the full tool registry with permission checks (Observe = 9 read-only tools; Supervised lists all but mutating calls fail with "needs approval", Autonomous follows the policy). Protocol `2026-03-19`. `dream mcp serve`, `dream mcp sse <url>`, `dream mcp prompts|resources <server-cmd...>`. See [docs/MCP.md](docs/MCP.md).
- **Skill marketplace (local-first)** — registry with permissions manifest, versioning, install/uninstall/search/info/rate, keyword-based recommendations (labelled as such), `dream skill test` in a scratch workspace. `dream skill list|bundled|install|uninstall|info|search|run|test|rate|recommend`. No online store. See [docs/SKILLS.md](docs/SKILLS.md).
- **Plugin SDK + Developer API** — Rust trait (`DreamPlugin`/`PluginRegistry`) + Lua/WASM adapters, `dream plugin new <name>` scaffolding, and the full Axum HTTP API replacing the minimal server: `POST /v1/plan`, `POST /v1/run`, `GET /v1/sessions`, `GET /v1/memory/search|vector`, `GET /v1/tools`, `GET /v1/skills`, `POST /v1/skills/run|test`, `GET /mcp/sse` + `POST /mcp/messages`, with `DREAM_API_TOKEN` Bearer auth. See [docs/PLUGINS.md](docs/PLUGINS.md) and [docs/API.md](docs/API.md).
- **Real vector index** — `dream memory vector <query>` / `dream memory index`: Ollama embeddings (`nomic-embed-text`) when Ollama is running, otherwise TF-IDF vectors with cosine similarity, stored in SQLite; the mode is labelled honestly on every hit. See [docs/MEMORY.md](docs/MEMORY.md).
- **273 tests, 0 failures** (232 in Phase 4 → 273); `cargo fmt --check` clean; `cargo clippy --workspace --all-targets` 0 warnings. Live smoke test in the headless VM: Lua `project_inspector` and `todo_scanner` ran for real, WASM `add(40, 2) = 42`, skill install + run + test + recommend + rate round-tripped, the HTTP API answered health/status/tools/plan/vector live, the MCP SSE client connected and listed the 10 Observe-mode tools, and `dream mcp serve` in Observe mode refused `git_push` while `calculator` returned 42 with evidence.

## What works in Phase 6 (new in v0.6.0)

- **Web dashboard** (`protocols/api/dashboard.html`, served at `GET /`): a single static HTML page, no build step, vanilla JS + fetch. Tabs: Home, Run a goal, Sessions, Memory explorer, Tools, Skills, Workflows, Monitor, Workspace. Live data is polled every 10 s and the page says so — no WebSocket streaming. Every number comes from the real API; a failed call shows its error honestly. Token box in the header when `DREAM_API_TOKEN` is set (browser local storage only). CLI: `dream serve [--open]`, `dream dashboard`. See [docs/DASHBOARD.md](docs/DASHBOARD.md).
- **Project workspace**: `dream workspace init [path] [--name NAME]` creates `dream-agent.yaml` + `.dream/` + `workflows/` and registers the project in memory (so `dream resume <name>` works); `dream workspace show [path]` prints the config and top-level files; `GET /v1/workspace` serves the same to the dashboard (real file listing, max 100).
- **Visual workflow editor** (`core/workflows`): a workflow is a JSON list of steps (`tool` | `skill` | `research` | `run` | `team`) with `depends_on`; validation catches duplicate ids, unknown kinds/tools, missing names/topics/goals, unknown or self dependencies, and cycles; execution is topological (Kahn), dependents of a failed step are skipped, a checkpoint is taken first, and a per-step evidence report is written to `<data_dir>/workflows/runs/<run_id>.json`. CLI: `dream workflow list|validate|run`. API: `GET /v1/workflows`, `POST /v1/workflows/run|validate|save`. Dashboard editor: add/remove/reorder steps, set dependencies, save as JSON, save & run. 3 example workflows in `workflows/examples/`. See [docs/WORKFLOWS.md](docs/WORKFLOWS.md).
- **Agent monitoring** (`core/monitor`): one summary from real persisted data only — sessions by status and last run, event-kind counts, evaluations from the Lab history with "no data yet" when empty, and per-tool usage counted from workflow run reports (labelled `source: "workflow_runs"`; runtime-level per-tool counters are not persisted yet). CLI: `dream monitor`. API: `GET /v1/monitor`. Dashboard Monitor panel.
- **Memory explorer**: `GET /v1/memory/graph` (graph edges, facts, recent decisions with reasons) backs the dashboard's knowledge-graph SVG and decision history.
- **Desktop application**: Tauri 2 scaffold (`apps/desktop/`) with tray menu and commands — done as a scaffold; **not compiled in this VM** (no WebKitGTK/GTK dev libs, no cargo-tauri), so no binary exists — see [docs/DESKTOP.md](docs/DESKTOP.md).
- **304 tests, 0 failures** (273 in Phase 5 → 304); `cargo fmt --check` clean; `cargo clippy --workspace --all-targets` 0 warnings. Live smoke test in the headless VM: `dream serve` answered dashboard HTML + `/health` + `/v1/status` + `/v1/tools` + `/v1/memory/search` over real HTTP; `dream workflow run` on research-then-write completed end-to-end with the Demo provider; `dream monitor` printed the summary; all 3 example workflows validated.

## What works in Phase 7 (new in v0.7.0)

- **Voice input/output** — `dream voice transcribe <audio.wav>` (whisper.cpp when installed, else OpenAI Whisper API; honest "no transcription engine available" when neither exists — never an invented transcript), `dream voice speak <text>` (espeak-ng / festival / macOS `say`), `dream voice run <audio.wav>` (transcribe, then run the text as a goal). Transcripts are stored in memory with `source: voice`. The dashboard has a Voice tab (MediaRecorder → `POST /v1/voice/transcribe`). See [docs/VOICE.md](docs/VOICE.md).
- **Multimodal image input** — `dream vision describe <image.png>`: AI vision when `OPENAI_API_KEY` is set (`vision: ai`), otherwise honest local analysis — format, dimensions from the PNG/JPEG/GIF/BMP headers, dominant colours sampled from real pixels via ffmpeg — labelled `vision: local`, explicitly "not AI vision". `dream run "<goal>" --image chart.png` attaches an image to a goal. `dream vision ocr` reuses tesseract when installed. See [docs/VISION.md](docs/VISION.md).
- **Creative production studio** — `dream create report|slides|summary|newsletter`: research-backed Markdown reports and self-contained HTML slide decks (arrow-key navigation), extractive document summaries (sentences from the source only, nothing added), and newsletters from recent memory decisions + research. All outputs are real files with sources cited. See [docs/CREATIVE.md](docs/CREATIVE.md).
- **Scheduled automation** — real 5-field cron in Rust (no system cron): `dream schedule add <name> --cron "0 9 * * *" --workflow <file>|--goal "<goal>"`, `list|remove|run-now`, and `dream schedule run` (daemon, 30 s tick). Schedules persist in `<data_dir>/schedules.json` and also run while `dream serve` is alive. The dashboard Monitor panel lists them. See [docs/SCHEDULING.md](docs/SCHEDULING.md).
- **Remote execution (local-first, no hosted cloud)** — `dream remote add <name> <url> [--token X]`, `check|list|remove|run`: real client code against another Dream Agent server's `/v1/run` API. `dream serve --expose` binds `0.0.0.0:8080` and is refused without `DREAM_API_TOKEN` (unless `--i-understand-the-risk`). See [docs/REMOTE.md](docs/REMOTE.md).
- **Distributed teams** — `dream team run "<goal>" --remote <name>` delegates the Researcher role to a remote server; its evidence is merged and labelled by origin (remote), never presented as local work. The protocol is HTTP + the existing API, not a new distributed runtime. See [docs/REMOTE.md](docs/REMOTE.md).
- **Data analysis** — `dream analyze <file.csv|file.md>`: RFC 4180-style CSV parsing, per-column numeric stats (mean/median/min/max/stddev) and top categorical values, text stats — all computed from the file, empty cells counted not zeroed, as a Markdown report plus JSON. See [docs/ANALYSIS.md](docs/ANALYSIS.md).
- **366 tests, 0 failures** (304 in Phase 6 → 366); `cargo fmt --check` clean; `cargo clippy --workspace --all-targets` 0 warnings. Live smoke test in the headless VM: voice transcribe on a generated tone WAV (honest no-engine error), vision describe on a generated red PNG (local analysis, 4x3, dominant red), `dream create slides` built a real HTML deck, schedule add + run-now executed a workflow, a remote pointed at a local `dream serve` ran a goal through it, and `dream analyze` computed real stats from a CSV.

## What works in Phase 8 (new in v1.0.0)

- **Security audit** — `cargo audit` over the dependency tree (cargo-audit 0.23.0) plus a code review of the permission engine, sandbox, MCP server and API auth. Found and fixed in 1.0.0: wasmtime 30.0.2 → 36.0.23 (27 advisories, including critical sandbox escapes), rusqlite 0.32.1 → 0.41.1 (libsqlite3-sys CVE-2026-119375), a terminal-tool bypass of the Publish hard boundary (`git push` / `cargo publish` through the terminal), and a symlink escape in file tools. API bearer-token comparison is now constant-time. The Phase 5 MCP Observe-mode git leak fix was re-verified and still holds. One residual warning remains (fxhash, unmaintained, no fix available). See [docs/SECURITY-AUDIT-1.0.md](docs/SECURITY-AUDIT-1.0.md) and [SECURITY.md](SECURITY.md).
- **Health check** — `dream doctor` probes the install (Rust version, `cargo`/`git`, data-dir writability, API token, sandbox backend, Ollama reachability, optional tools) and prints a health report, exiting non-zero when something required is broken. `dream doctor --json` prints the same report as JSON. See [docs/GETTING-STARTED.md](docs/GETTING-STARTED.md).
- **Public benchmark suite** — `dream benchmark` runs a fixed 10-task set (file creation, research, code fix, workflow run, skill run, memory recall, git operation, analysis, slides creation, team run) with the Demo provider and local tools, and records success/latency/evidence counts to `benchmarks/results/<date>.json`. Results are Dream Agent's own numbers only — no comparison with any other agent is claimed. See [docs/BENCHMARKS.md](docs/BENCHMARKS.md).
- **Installation packages** — `scripts/install.sh` builds from source with cargo, installs to `~/.local/bin`, and verifies with `dream --version` and `dream doctor`; a `Dockerfile` builds Dream Agent and runs `dream serve` (not built in the development VM — no Docker there — and never pushed to a registry); `.github/workflows/ci.yml` (test, fmt, clippy) and `release.yml` (release binaries on version tags).
- **Documentation** — docs index ([docs/README.md](docs/README.md)), `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `SECURITY.md` with a vulnerability-reporting process, a getting-started guide ([docs/GETTING-STARTED.md](docs/GETTING-STARTED.md)), and this README rewritten for 1.0.0.
- **Community system** — skill contribution template (`skills/TEMPLATE.lua`, `skills/CONTRIBUTING-SKILL.md`), plugin template (`plugins/TEMPLATE.md`), issue/PR templates in `.github/`, and `GOVERNANCE.md` (single maintainer: Polash).
- **397 tests, 0 failures** (366 in Phase 7 → 397); `cargo fmt --check` clean; `cargo clippy --workspace --all-targets` 0 warnings. Live smoke test in the headless VM: `dream doctor`, the benchmark suite end-to-end (real results file), `scripts/install.sh` in a scratch directory, and a `dream run` with the Demo provider. See [docs/RELEASE-NOTES-1.0.md](docs/RELEASE-NOTES-1.0.md).

## What is NOT in 1.0.0 (honest list)

- No hosted Dream cloud — "remote" means another `dream serve` you run yourself. No shared memory, leader election, or distributed runtime; team distribution is delegation over HTTP.
- No transcription or TTS engine is bundled: whisper.cpp, espeak-ng, tesseract and ffmpeg are system tools the user installs. Without them, voice/vision/OCR report honestly and do nothing.
- AI vision needs an `OPENAI_API_KEY`; without one, vision is local analysis only (dimensions + colours, not content understanding).
- Schedules only run while a Dream process (`dream serve` / `dream schedule run`) is alive — no system-cron or cloud scheduler.
- No WebSocket streaming of run progress. No multi-user support, no rate limiting, no TLS on the API — localhost or behind a reverse proxy with a token.
- No raw mouse/keyboard injection — deliberate safety limit. No real display was tested (headless VM). No Playwright; Chromium click/type need CDP (still not implemented).
- No real integrations (Gmail/Calendar/GitHub/Slack) — ten reliable integrations beat a hundred unreliable ones.
- No Docker in this VM, so the Docker sandbox backend is implemented but untested here; the Bubblewrap backend is the one verified live. The Dockerfile was not built here.
- Real provider calls via rustls are rejected by this VM's TLS-terminating egress proxy; Demo provider and local Ollama are unaffected, and research and browser fetches work via the system-curl fallback. On a normal network, provider calls work directly.
- Public since December 2026 with CI on GitHub; still a young project with a single maintainer and no user-count or popularity claims. No Windows/macOS testing yet. The desktop app is a scaffold that has never been compiled. Release binaries are unsigned (no signing key yet).
- No security audit by an independent auditor — the 1.0.0 audit was done by the project's own agent. See [docs/SECURITY-AUDIT-1.0.md](docs/SECURITY-AUDIT-1.0.md) for the residual risks, including zip symlink entries and prompt injection.

## Three things we deliberately do NOT do

1. **We do not train our own foundation model.** We build an excellent agent harness that uses the strongest available models.
2. **We do not build 100 integrations before a reliable execution engine.** Ten integrations that work beat a hundred that don't.
3. **We do not promise to beat every existing agent.** The goal is to outperform competitors on clearly defined tasks and dimensions, measured in public (see `benchmarks/`).

## Project layout

```
dream-agent/
├── apps/         desktop (Phase 6) · web (Phase 6) · cli (Phase 1)
├── core/         runtime · reasoning · orchestrator · scheduler · permissions · events · sessions · research (P3) · skills (P5) · plugin-sdk (P5) · workflows (P6) · monitor (P6) · voice (P7) · vision (P7) · creative (P7) · cron (P7) · remote (P7) · analysis (P7) · doctor (P8) · benchmarks (P8)
├── providers/    openai · anthropic · google · deepseek · mistral · qwen · groq · openrouter · ollama · compatible
├── agents/       planner · researcher · coder · reviewer · tester · computer (+9 more specs)
├── tools/        filesystem · terminal · browser (P4) · computer (P4) · git · web
├── memory/       short_term · long_term · semantic · project · knowledge_graph
├── runtimes/     lua · wasm (P5) · containers (P2)
├── protocols/    mcp · api
├── skills/       example Lua skills
├── plugins/      Phase 5
├── workflows/    example workflows
├── benchmarks/   public suite + results (P8)
├── scripts/      install.sh (P8)
├── security/     see SECURITY.md
├── tests/        workspace test notes
└── docs/         architecture · security · roadmap · tools · model router · voice · vision · creative · scheduling · remote · analysis · benchmarks · audit
```

## Security model

Dream Agent executes tools, code, and browser/computer actions, so
the trust layer is a first-class subsystem (L6), not a prompt:

- **Permission engine, default-deny** — Observe / Supervised /
  Autonomous modes with per-category grants (filesystem, terminal,
  network, browser, git, secrets, publish, spend, computer control,
  memory write). Secrets, publish, and spend are hard boundaries:
  explicit per-action approval in every mode, including Autonomous.
- **OS-enforced sandboxing for code execution** — Docker, Bubblewrap
  (user + network namespaces, workspace-only writes, `/home` hidden,
  no network), user-namespace `unshare`, or a restricted process as
  a labelled last resort. The backend used and what it isolates is
  recorded in every result; it is never faked.
- **Workspace confinement** — path traversal and symlink escapes out
  of the workspace are rejected; deletes checkpoint first and go to
  trash; terminal commands are allowlisted with destructive and
  publish subcommands blocked.
- **Sandboxed extensions** — Lua skills run with dangerous globals
  removed plus memory/instruction caps and capability-only access;
  WASM plugins run in Wasmtime with a fuel limit and a single
  `env.log` import.
- **Audited decisions** — every permission check is logged and the
  event journal is append-only; API access uses a bearer token with
  constant-time comparison and non-loopback binds are refused
  without one.

Known limits (prompt-injection scanning of tool outputs, API rate
limiting/TLS, terminal-tool sandboxing) are listed honestly in
[SECURITY.md](SECURITY.md), which also has the supported-versions
table and private vulnerability-reporting route. The 1.0.0 audit
record is [docs/SECURITY-AUDIT-1.0.md](docs/SECURITY-AUDIT-1.0.md);
1.0.1 was a further security/correctness audit (see CHANGELOG.md).

## Honest status and roadmap

- **Current release:** 1.0.1 (465 tests at 1.0.1, `cargo test
  --workspace`; CI on GitHub). All 8 planned phases are complete;
  post-1.0 work is tracked in [docs/ROADMAP.md](docs/ROADMAP.md)
  and as GitHub issues (`good first issue` / `help wanted`).
- **Known gaps:** unsigned release binaries, no Windows/macOS
  testing, desktop app is an uncompiled scaffold, Chromium
  click/type need CDP (not implemented), Docker sandbox backend and
  Dockerfile not verified in the development environment, no
  independent security audit, one residual unmaintained-dependency
  warning (fxhash).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for setup, tests, the PR
process, and good-first-issue guidance, [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md),
and [GOVERNANCE.md](GOVERNANCE.md) (single maintainer: Polash).
Every subsystem has a documented contract (README in its directory)
and independently testable implementation. Security problems:
[SECURITY.md](SECURITY.md), never a public issue.

## License

MIT — see [LICENSE](LICENSE).

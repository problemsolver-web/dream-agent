# Architecture — Dream Agent

## The 7 layers

```
┌─────────────────────────────────────────────────────────────────┐
│ LAYER 1 — EXPERIENCE                                            │
│ Desktop · Web UI · CLI · Voice · Developer API                  │
├─────────────────────────────────────────────────────────────────┤
│ LAYER 2 — APPLICATION SERVICES                                  │
│ Sessions · Projects · Tasks · Workflows · Settings · Notifications│
├─────────────────────────────────────────────────────────────────┤
│ LAYER 3 — INTELLIGENCE ENGINE                                   │
│ Reasoning · Planning · Model routing · Context · Memory retrieval│
├─────────────────────────────────────────────────────────────────┤
│ LAYER 4 — AUTONOMOUS ORCHESTRATION                              │
│ Agent teams · Scheduler · Delegation · State machine · Recovery │
├─────────────────────────────────────────────────────────────────┤
│ LAYER 5 — EXECUTION                                             │
│ Tools · Browser · Terminal · Filesystem · Computer control      │
│ Lua · WASM                                                      │
├─────────────────────────────────────────────────────────────────┤
│ LAYER 6 — TRUST & SAFETY                                        │
│ Permissions · Policy engine · Sandboxes · Secrets · Audit · Rollback│
├─────────────────────────────────────────────────────────────────┤
│ LAYER 7 — LOCAL INFRASTRUCTURE                                  │
│ SQLite · Vector index · Files · Processes · Local models · Event journal│
└─────────────────────────────────────────────────────────────────┘
```

Rules:

- A layer only talks to the layer below it through a documented
  interface. L5 tools never decide policy; L6 decides, L5 executes.
- L3 never touches the filesystem or network directly — it asks L5
  through tools, which go through L6.
- L7 is the only layer that touches storage directly.

## Proposed Rust + Lua architecture

```
┌─────────────────────────────────────────────────────────────────┐
│                        User Interface                           │
│                   Desktop / Web / CLI / API                     │
├─────────────────────────────────────────────────────────────────┤
│                        Rust Agent Core                          │
│   Reasoning orchestration · Model routing · Permissions         │
│   Memory · Scheduler                                            │
├──────────────────────────────┬──────────────────────────────────┤
│       Rust Execution         │          Lua Runtime             │
│ Terminal · Browser · Files   │  Skills · Plugins · Workflows    │
│ APIs · Sandbox               │  Scripts                         │
├──────────────────────────────┴──────────────────────────────────┤
│                        External Systems                         │
│ LLM providers · MCP servers · Applications · Databases          │
│ Cloud services                                                  │
└─────────────────────────────────────────────────────────────────┘
```

This gives performance and control in the core, while letting
developers extend functionality without rebuilding the application.

## Where Rust is used

| Component | Why Rust |
|---|---|
| Agent runtime | Reliable concurrent execution |
| Model router | Efficient asynchronous requests |
| Tool execution engine | Controlled process management |
| Permission engine | Strong types and explicit policies |
| Memory manager | Efficient storage and retrieval |
| Session manager | Reliable state management |
| Event system | High-performance event processing |
| Multi-agent scheduler | Concurrent task coordination |
| Filesystem engine | Safe file operations |
| Terminal engine | Process and command management |
| API server | Efficient networking |
| Plugin host | Controlled extension execution |
| Desktop backend | Native application integration |
| Sandbox integration | OS-level security mechanisms |

Crates: Tokio (async), Serde (serialisation), rusqlite/SQLite
(persistence), Tracing (observability). Later: Axum (HTTP API),
Tree-sitter (code parsing), Wasmtime (sandboxed WASM), mlua (Lua).

Rust is a sensible choice for this foundation, but it does not
automatically make software secure. Permissions, isolation and
careful architecture still matter.

## Where Lua is used

Lua is the programmable extension layer: custom skills, workflows,
event handlers, task automation, agent behaviour customisation,
plugin configuration, custom tool composition, conditional
execution, user-defined business logic.

A skill is a Lua script, for example `skills/project_inspector.lua`:

```lua
local skill = {}

skill.name = "project_inspector"

function skill.execute(context)
    local files = context.tools.list_files({
        path = context.project_path
    })

    return {
        success = true,
        files = files
    }
end

return skill
```

The Rust engine:

1. Loads the Lua script.
2. Validates its permissions.
3. Exposes approved functions to it.
4. Executes it in an isolated environment.
5. Enforces time and memory limits.
6. Validates its output.
7. Returns the result to the agent.

### One critical security decision

Lua must not receive unrestricted filesystem, process or network
access. All sensitive operations go through Rust-controlled
capability interfaces. Also, Lua sandboxing alone is not equivalent
to OS-level isolation.

Status: the loader, capability validation and execution via mlua
are implemented in `runtimes/lua` (see [SKILLS.md](SKILLS.md)). The
loader rejects any skill requesting a capability outside the allowlist
(`list_files`, `read_file`, `calculator`).

## Other languages

| Language | Purpose | Priority |
|---|---|---|
| Rust | Core engine and execution | Essential |
| TypeScript | Desktop UI and web dashboard | Essential |
| Lua | Custom scripting and skills | Optional |
| Python | AI/ML integrations and data science | Optional |
| SQL | Persistent data and memory | Essential |
| WASM | Portable sandboxed extensions | Recommended |

Building a UI, integrating experimental AI libraries, creating
extensions and maintaining an ecosystem are different engineering
problems. The core stays in Rust; other languages integrate through
defined interfaces.

## The agent loop (Phase 1)

```
goal → plan → delegate → for each step:
         route model → permission check → act (tool) → observe
         → verify with evidence → on failure: record attempt,
           replan, retry once → next step
      → report (complete only with evidence)
```

## Proof-of-completion

A task is only marked complete with evidence: a file exists, a
command exited 0, a computed result, a passing test. The Reviewer
agent verifies evidence independently — it does not trust the
implementer's word. A passing model response alone never completes
a task.

Evidence types (`dream-tools::Evidence`): `FileExists`,
`FileCreated`, `CommandExit`, `HttpStatus`, `TestPassed`,
`Reasoning` (reasoning-only steps only), `Computed`.

## Memory layers

| Layer | Storage |
|---|---|
| Short-term session | In-memory state |
| Persistent conversations | SQLite |
| Project knowledge | SQLite + indexed documents |
| Semantic retrieval | SQLite FTS5 in Phase 1; vector index in Phase 3 |
| Relationships | Knowledge graph (`graph_edges`) |
| Execution history | Append-only event log |

The agent remembers not just what happened, but *why*: decisions
store their reason; failed attempts store error + attempted fix +
verification result.

## Multi-agent orchestration

15 agent specs (`agents/`), a coordinator (`core/orchestrator`)
that delegates plan steps by tool and role, and a Reviewer whose
evidence-based verdict wins disagreements. Agents share project
context but keep independent memory.

## What each crate owns

| Crate | Owns |
|---|---|
| `dream-events` | Append-only event journal |
| `dream-permissions` | Modes, policy, audit log, emergency stop |
| `dream-sessions` | Session persistence |
| `dream-memory` | All memory layers |
| `dream-providers` | Provider trait + adapters + fallback |
| `dream-tools` | Tool registry + evidence |
| `dream-reasoning` | Router, planner, verifier, reflection |
| `dream-scheduler` | Scheduled tasks |
| `dream-orchestrator` | Coordinator + Reviewer |
| `dream-agents` | Agent specs |
| `dream-runtime` | Agent loop + Evaluation Lab |
| `dream-lua` | Lua skill loader + sandbox policy |
| `dream-wasm` | WASM plugin contract (Phase 5) |
| `dream-mcp` | MCP protocol types + read-only server |
| `dream-api` | HTTP API (`/health`, `/v1/status`) |
| `dream-cli` | The `dream` binary |

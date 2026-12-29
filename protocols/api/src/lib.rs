//! `dream-api` — Protocols: the full HTTP API (Phase 5, Axum).
//!
//! Phase 1 shipped a minimal hand-rolled server (`/health`,
//! `/v1/status`). Phase 5 replaces it with the real Axum API
//! (System 14). Routes (see `docs/API.md`):
//!
//! * `GET /health` — no auth, liveness.
//! * `GET /v1/status` — version, mode, session count.
//! * `POST /v1/plan {"goal": ...}` — plan a goal (no execution).
//! * `POST /v1/run {"goal": ...}` — run a goal end-to-end and
//!   return the run report (proof-of-completion evidence included).
//! * `GET /v1/sessions?limit=N` — past sessions.
//! * `GET /v1/memory/search?q=...` — TF-IDF ranked memory search.
//! * `GET /v1/memory/vector?q=...` — vector memory search
//!   (reports which embedding mode is active).
//! * `GET /v1/tools` — the tool registry.
//! * `GET /v1/skills` — installed skills.
//! * `POST /v1/skills/run {"name": ...}` — run an installed skill.
//! * `POST /v1/skills/test {"name": ...}` — test an installed skill.
//! * `GET /` — the web dashboard (Phase 6, static HTML, no build step).
//! * `GET /v1/monitor` — agent monitoring summary (real numbers only).
//! * `GET /v1/workspace` — project workspace files + `dream-agent.yaml`.
//! * `GET /v1/memory/graph` — knowledge-graph edges, facts, decisions.
//! * `GET /v1/workflows` — workflow files (project + examples).
//! * `POST /v1/workflows/run|validate|save` — workflow execution.
//! * `POST /v1/voice/transcribe {"audio_b64": ..., "format": "wav"}` —
//!   transcribe audio (Phase 7; honest error when no engine exists).
//! * `GET /v1/schedules` + `POST /v1/schedules` + `POST
//!   /v1/schedules/run-now {"name": ...}` — scheduled automation
//!   (Phase 7; schedules run while this server is alive).
//! * `GET /v1/remotes` + `POST /v1/remotes` + `POST /v1/remote/run
//!   {"name": ..., "goal": ...}` — delegate a run to another
//!   Dream Agent server (Phase 7; no hosted cloud exists).
//! * `GET /mcp/sse` + `POST /mcp/messages?session_id=...` — MCP
//!   over Server-Sent Events (2026 spec, protocol `2026-03-19`).
//!
//! Auth: when `DREAM_API_TOKEN` is set (or a token is passed to
//! `ApiServer::new_with_token`), every `/v1/*` and `/mcp/*` route
//! requires `Authorization: Bearer <token>`; `/health` stays open
//! so a load balancer can check liveness. Without a token the API
//! binds to localhost only — do not expose it publicly unauthenticated.
//!
//! Runs execute with the **Demo provider** (no API key) unless the
//! caller sets a provider API key in the environment first, exactly
//! like the CLI. Interactive approvals are denied over the API
//! (there is no stdin to ask on); in Autonomous mode the policy
//! pre-grants the run's categories, matching the CLI.

use anyhow::{anyhow, Result};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use dream_mcp::{JsonRpcRequest, McpServer};
use dream_permissions::{Category, Mode, Policy};
use dream_providers::DemoProvider;
use dream_runtime::{AgentRuntime, Approver, RuntimeConfig};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::{mpsc, Mutex};
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_stream::StreamExt as _;
use tower_http::cors::CorsLayer;

pub const API_VERSION: &str = "1.0.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub status: String,
    pub version: String,
    pub mode: String,
    pub sessions: usize,
}

/// The API denies interactive approvals: there is no user at a
/// terminal to ask. Autonomous runs still work because the policy
/// pre-grants their categories (same as the CLI).
struct ApiApprover;

impl Approver for ApiApprover {
    fn approve(&self, _category: Category, _action: &str) -> bool {
        false
    }
}

pub struct ApiState {
    pub mode: String,
    pub data_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub token: Option<String>,
    pub sessions: AtomicUsize,
    pub mcp: Arc<McpServer>,
    pub mcp_sessions: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
    pub runtime: Mutex<Option<AgentRuntime>>,
}

impl ApiState {
    fn memory_path(&self) -> PathBuf {
        self.data_dir.join("memory.db")
    }

    fn skills_dir(&self) -> PathBuf {
        self.data_dir.join("skills")
    }

    /// Build the runtime on first use (Demo provider, same defaults
    /// as the CLI: workspace allowed, read-only inspection commands
    /// allowed, Autonomous pre-grants its categories).
    async fn ensure_runtime(&self) -> Result<tokio::sync::MutexGuard<'_, Option<AgentRuntime>>> {
        let mut guard = self.runtime.lock().await;
        if guard.is_none() {
            let mode = Mode::parse(&self.mode).unwrap_or(Mode::Supervised);
            let mut config =
                RuntimeConfig::new(mode, self.workspace_root.clone(), self.data_dir.clone());
            let mut policy =
                Policy::with_mode(mode).allow_path(self.workspace_root.to_string_lossy().as_ref());
            for cmd in ["ls", "pwd", "echo", "cat", "cargo", "git"] {
                policy = policy.allow_command(cmd);
            }
            if mode == Mode::Autonomous {
                policy = policy
                    .grant(Category::FilesystemRead)
                    .grant(Category::FilesystemWrite)
                    .grant(Category::Terminal)
                    .grant(Category::Git)
                    // Git was split into read-only Git and mutating
                    // GitWrite: git_commit / git_branch need the
                    // GitWrite grant or Autonomous runs deny them.
                    .grant(Category::GitWrite);
            }
            config.policy = policy;
            let mut runtime = AgentRuntime::new(config, vec![Box::new(DemoProvider)])?;
            runtime.set_approver(Arc::new(ApiApprover));
            *guard = Some(runtime);
        }
        Ok(guard)
    }
}

pub struct ApiServer {
    pub addr: String,
    pub mode: String,
    pub allow_unauthenticated_expose: bool,
    pub token: Option<String>,
    pub data_dir: PathBuf,
    pub workspace_root: PathBuf,
}

impl ApiServer {
    /// Localhost-only defaults: current directory as workspace,
    /// `~/.local/share/dream-agent` (or `.dream-agent`) as data dir.
    pub fn new(addr: &str, mode: &str) -> Self {
        Self {
            addr: addr.to_string(),
            mode: mode.to_string(),
            allow_unauthenticated_expose: false,
            token: std::env::var("DREAM_API_TOKEN").ok(),
            data_dir: default_data_dir(),
            workspace_root: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }

    pub fn new_with_token(addr: &str, mode: &str, token: Option<String>) -> Self {
        let mut s = Self::new(addr, mode);
        s.token = token;
        s
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = data_dir;
        self
    }

    pub fn allow_unauthenticated_expose(mut self, allow: bool) -> Self {
        self.allow_unauthenticated_expose = allow;
        self
    }

    pub fn with_workspace(mut self, workspace: PathBuf) -> Self {
        self.workspace_root = workspace;
        self
    }

    pub fn router(&self) -> Router {
        self.router_with_state(self.build_state())
    }

    fn build_state(&self) -> Arc<ApiState> {
        let mcp = Arc::new(McpServer::with_registry(
            self.workspace_root.clone(),
            self.data_dir.clone(),
            Mode::Observe,
        ));
        Arc::new(ApiState {
            mode: self.mode.clone(),
            data_dir: self.data_dir.clone(),
            workspace_root: self.workspace_root.clone(),
            token: self.token.clone(),
            sessions: AtomicUsize::new(0),
            mcp,
            mcp_sessions: Arc::new(Mutex::new(HashMap::new())),
            runtime: Mutex::new(None),
        })
    }

    fn router_with_state(&self, state: Arc<ApiState>) -> Router {
        let protected = Router::new()
            .route("/v1/status", get(status))
            .route("/v1/plan", post(plan))
            .route("/v1/run", post(run))
            .route("/v1/sessions", get(sessions))
            .route("/v1/memory/search", get(memory_search))
            .route("/v1/memory/vector", get(memory_vector))
            .route("/v1/memory/graph", get(memory_graph))
            .route("/v1/tools", get(tools))
            .route("/v1/skills", get(skills))
            .route("/v1/skills/run", post(skill_run))
            .route("/v1/skills/test", post(skill_test))
            .route("/v1/monitor", get(monitor))
            .route("/v1/workspace", get(workspace))
            .route("/v1/workflows", get(workflows_list))
            .route("/v1/workflows/run", post(workflow_run))
            .route("/v1/workflows/validate", post(workflow_validate))
            .route("/v1/workflows/save", post(workflow_save))
            .route("/v1/voice/transcribe", post(voice_transcribe))
            .route("/v1/schedules", get(schedules_list))
            .route("/v1/schedules", post(schedules_add))
            .route("/v1/schedules/run-now", post(schedules_run_now))
            .route("/v1/remotes", get(remotes_list))
            .route("/v1/remotes", post(remotes_add))
            .route("/v1/remote/run", post(remote_run))
            .route("/mcp/sse", get(mcp_sse))
            .route("/mcp/messages", post(mcp_messages))
            .layer(middleware::from_fn_with_state(state.clone(), auth))
            .with_state(state.clone());
        Router::new()
            // Only the public health probe gets CORS (the desktop
            // shell polls it cross-origin). Permissive CORS on the
            // whole router let any website call the localhost API
            // from the user's browser and read the responses.
            .route("/health", get(health).layer(CorsLayer::permissive()))
            .route("/", get(dashboard))
            .merge(protected)
    }

    pub async fn serve(&self) -> Result<()> {
        // Non-loopback binds require a real token, whatever --addr
        // the caller passed (not only via an --expose flag).
        let socket: std::net::SocketAddr = self
            .addr
            .parse()
            .map_err(|e| anyhow!("invalid bind address {}: {}", self.addr, e))?;
        let has_token = self
            .token
            .as_deref()
            .map(|t| !t.trim().is_empty())
            .unwrap_or(false);
        if !socket.ip().is_loopback() && !has_token && !self.allow_unauthenticated_expose {
            return Err(anyhow!(
                "refusing to bind {} without an API token (set DREAM_API_TOKEN, or explicitly allow unauthenticated expose)",
                self.addr
            ));
        }
        let listener = tokio::net::TcpListener::bind(&self.addr).await?;
        // Schedules run while the server is alive (Phase 7): a
        // background task ticks every 30 s and executes due
        // schedules, exactly like `dream schedule run`.
        let state = self.build_state();
        let tick_state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                run_due_schedules(&tick_state).await;
            }
        });
        axum::serve(listener, self.router_with_state(state)).await?;
        Ok(())
    }
}

fn default_data_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("dream-agent");
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("dream-agent");
    }
    PathBuf::from(".dream-agent")
}

/// Constant-time string equality for bearer tokens: fold every
/// byte through XOR (including a length difference) so the runtime
/// does not depend on where the first mismatch is.
fn tokens_equal(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        let x = *a.get(i).unwrap_or(&0);
        let y = *b.get(i).unwrap_or(&0);
        diff |= x ^ y;
    }
    diff == 0
}

async fn auth(
    State(state): State<Arc<ApiState>>,
    headers: HeaderMap,
    req: axum::http::Request<axum::body::Body>,
    next: Next,
) -> Response {
    // Observe mode is read-only at the API boundary too, not only
    // inside the runtime: mutating endpoints are refused outright.
    if state.mode == "observe" && req.method() == axum::http::Method::POST {
        let path = req.uri().path();
        // Allowlist, not denylist: every POST is refused in Observe
        // mode except these provably read-only ones (pure planning,
        // workflow validation, and MCP messages — the MCP layer
        // itself refuses mutating tools in Observe mode). A new
        // mutating endpoint is therefore blocked by default instead
        // of leaking until someone updates a denylist (the old list
        // missed /v1/run).
        const READ_ONLY_POST: &[&str] = &["/v1/plan", "/v1/workflows/validate", "/mcp/messages"];
        if !READ_ONLY_POST.contains(&path) {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({"error": "observe mode is read-only; this endpoint mutates state"})),
            )
                .into_response();
        }
    }
    if let Some(token) = &state.token {
        // An empty configured token must fail closed, never match
        // a bare "Bearer " header.
        if token.trim().is_empty() {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "API token is configured but empty; refusing all requests"})),
            )
                .into_response();
        }
        // Phase 8 (security audit): compare in constant time so the
        // check does not leak the token's correct prefix through
        // timing. The expected value is built once per request; the
        // comparison itself never short-circuits.
        let expected = format!("Bearer {}", token);
        let presented = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let ok = tokens_equal(presented, &expected);
        if !ok {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "missing or invalid Bearer token"})),
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".into(),
        version: API_VERSION.into(),
    })
}

async fn status(State(state): State<Arc<ApiState>>) -> Json<StatusResponse> {
    Json(StatusResponse {
        status: "ok".into(),
        version: API_VERSION.into(),
        mode: state.mode.clone(),
        sessions: state.sessions.load(Ordering::SeqCst),
    })
}

#[derive(Debug, Deserialize)]
struct GoalRequest {
    goal: String,
}

async fn plan(
    State(_state): State<Arc<ApiState>>,
    Json(body): Json<GoalRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    // Planning is pure: Planner::plan_v2 needs no runtime, no
    // provider and no lock. It must NOT go through ensure_runtime —
    // the runtime mutex is held for the whole of a supervised run
    // (including while it blocks awaiting approval), so a plan
    // request that took the same lock would wedge behind the run.
    let plan = dream_reasoning::Planner::plan_v2(&body.goal);
    Ok(Json(serde_json::to_value(plan).map_err(err500)?))
}

async fn run(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<GoalRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut guard = state.ensure_runtime().await.map_err(err500)?;
    let runtime = guard
        .as_mut()
        .ok_or_else(|| err500(anyhow!("no runtime")))?;
    let report = runtime.run(&body.goal).await.map_err(err500)?;
    state.sessions.fetch_add(1, Ordering::SeqCst);
    Ok(Json(serde_json::to_value(report).map_err(err500)?))
}

#[derive(Debug, Deserialize)]
struct LimitQuery {
    limit: Option<i64>,
}

async fn sessions(
    State(state): State<Arc<ApiState>>,
    Query(q): Query<LimitQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let store =
        dream_sessions::SessionStore::open(&state.data_dir.join("sessions.db")).map_err(err500)?;
    let list = store.list(q.limit.unwrap_or(20)).map_err(err500)?;
    Ok(Json(serde_json::to_value(list).map_err(err500)?))
}

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: Option<String>,
    limit: Option<usize>,
}

async fn memory_search(
    State(state): State<Arc<ApiState>>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let store = dream_memory::MemoryStore::open(&state.memory_path()).map_err(err500)?;
    let hits = store
        .search_ranked(q.q.as_deref().unwrap_or(""), q.limit.unwrap_or(10))
        .map_err(err500)?;
    Ok(Json(serde_json::to_value(hits).map_err(err500)?))
}

async fn memory_vector(
    State(state): State<Arc<ApiState>>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let store = dream_memory::MemoryStore::open(&state.memory_path()).map_err(err500)?;
    let mode = store.vector_mode();
    let hits = store
        .search_vector(q.q.as_deref().unwrap_or(""), q.limit.unwrap_or(10))
        .map_err(err500)?;
    Ok(Json(serde_json::json!({
        "mode": mode.as_str(),
        "hits": hits,
    })))
}

async fn tools() -> Json<serde_json::Value> {
    let specs = dream_tools::ToolRegistry::specs();
    Json(serde_json::json!({
        "count": specs.len(),
        "tools": specs.iter().map(|s| serde_json::json!({
            "name": s.name,
            "description": s.description,
            "category": format!("{:?}", s.category),
        })).collect::<Vec<_>>(),
    }))
}

async fn skills(
    State(state): State<Arc<ApiState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let registry = dream_skills::SkillRegistry::new(&state.skills_dir()).map_err(err500)?;
    Ok(Json(serde_json::to_value(registry.list()).map_err(err500)?))
}

#[derive(Debug, Deserialize)]
struct SkillRequest {
    name: String,
}

async fn skill_run(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<SkillRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let registry = dream_skills::SkillRegistry::new(&state.skills_dir()).map_err(err500)?;
    let out = registry
        .run(&body.name, &state.workspace_root, &serde_json::json!({}))
        .map_err(err500)?;
    Ok(Json(out))
}

async fn skill_test(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<SkillRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let registry = dream_skills::SkillRegistry::new(&state.skills_dir()).map_err(err500)?;
    // Test in a scratch workspace, as documented — not the real one.
    let scratch = std::env::temp_dir().join(format!(
        "dream-skill-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&scratch).map_err(err500)?;
    let out = registry.test(&body.name, &scratch);
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(Json(out.map_err(err500)?))
}

/// The web dashboard (Phase 6): a single static HTML page, no build
/// step, vanilla JS + fetch. Served open (no auth) so the page loads;
/// every data call behind it still honours the Bearer token when one
/// is configured, and the page shows the 401 honestly.
async fn dashboard() -> impl IntoResponse {
    (
        [("Content-Type", "text/html; charset=utf-8")],
        include_str!("../dashboard.html"),
    )
}

async fn monitor(
    State(state): State<Arc<ApiState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let summary = dream_monitor::summarize(&state.data_dir).map_err(err500)?;
    Ok(Json(serde_json::to_value(summary).map_err(err500)?))
}

/// Project workspace: top-level files of the workspace root (real
/// listing, max 100), the `dream-agent.yaml` config if one exists.
async fn workspace(
    State(state): State<Arc<ApiState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&state.workspace_root) {
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        paths.sort();
        for p in paths.into_iter().take(100) {
            let kind = if p.is_dir() { "dir" } else { "file" };
            let size = if p.is_file() {
                std::fs::metadata(&p).ok().map(|m| m.len())
            } else {
                None
            };
            files.push(serde_json::json!({
                "name": p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                "kind": kind,
                "size": size,
            }));
        }
    }
    let config_path = state.workspace_root.join("dream-agent.yaml");
    let config = std::fs::read_to_string(&config_path).ok();
    Ok(Json(serde_json::json!({
        "workspace_root": state.workspace_root.to_string_lossy(),
        "files": files,
        "config": config,
    })))
}

/// Memory explorer data: knowledge-graph edges, recent decisions
/// (with reasons), and facts — straight from `memory.db`.
async fn memory_graph(
    State(state): State<Arc<ApiState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let store = dream_memory::MemoryStore::open(&state.memory_path()).map_err(err500)?;
    let export = store.export_json().map_err(err500)?;
    let edges = export
        .get("graph_edges")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let facts = export
        .get("facts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let decisions = store.recent_decisions(50).map_err(err500)?;
    Ok(Json(serde_json::json!({
        "edges": edges,
        "facts": facts,
        "decisions": decisions,
    })))
}

/// Resolve a workflow reference: an existing path (relative to the
/// workspace), `workflows/<name>.json` in the workspace, or an
/// example in `workflows/examples/` under the workspace root.
///
/// References are confined to the workspace: absolute paths and
/// `..` components are rejected, and the resolved path (longest
/// existing prefix canonicalised, so symlinks cannot smuggle the
/// resolution out either) must stay under the workspace root.
fn resolve_workflow_path(state: &ApiState, reference: &str) -> Result<PathBuf> {
    let reference_path = Path::new(reference);
    if reference_path.is_absolute() {
        return Err(anyhow!(
            "absolute workflow references are not allowed: '{reference}'"
        ));
    }
    if reference_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(anyhow!(
            "workflow references must not contain '..': '{reference}'"
        ));
    }
    let root = canonicalize_prefix(&state.workspace_root);
    let file_name = reference_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| reference.to_string());
    let candidates = [
        state.workspace_root.join(reference),
        state.workspace_root.join("workflows").join(reference),
        state
            .workspace_root
            .join("workflows")
            .join("examples")
            .join(file_name),
    ];
    for candidate in &candidates {
        if candidate.exists() {
            let resolved = canonicalize_prefix(candidate);
            if !resolved.starts_with(&root) {
                return Err(anyhow!(
                    "workflow reference escapes the workspace: '{reference}'"
                ));
            }
            return Ok(resolved);
        }
    }
    // Nothing exists: return the examples candidate (as before) so
    // Workflow::load fails honestly with "not found" — but only if
    // it stays under the root.
    let fallback = canonicalize_prefix(&candidates[2]);
    if !fallback.starts_with(&root) {
        return Err(anyhow!(
            "workflow reference escapes the workspace: '{reference}'"
        ));
    }
    Ok(candidates[2].clone())
}

/// Canonicalise the longest existing prefix of `path`, re-appending
/// the not-yet-existing tail. A plain `canonicalize` fails on a
/// path that does not exist yet, so walk up until one does.
fn canonicalize_prefix(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match current.canonicalize() {
            Ok(resolved) => {
                let mut out = resolved;
                for component in tail.into_iter().rev() {
                    out.push(component);
                }
                return out;
            }
            Err(_) => match current.file_name() {
                Some(name) => {
                    tail.push(name.to_os_string());
                    current.pop();
                }
                None => return path.to_path_buf(),
            },
        }
    }
}

async fn workflows_list(
    State(state): State<Arc<ApiState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for dir in [
        state.workspace_root.join("workflows").join("examples"),
        state.workspace_root.join("workflows"),
    ] {
        for path in dream_workflows::list_workflows(&dir) {
            let name = path
                .file_stem()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if seen.insert(name.clone()) {
                out.push(serde_json::json!({
                    "name": name,
                    "path": path.strip_prefix(&state.workspace_root)
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|_| path.to_string_lossy().to_string()),
                }));
            }
        }
    }
    Ok(Json(serde_json::json!(out)))
}

#[derive(Debug, Deserialize)]
struct WorkflowPathRequest {
    path: String,
}

async fn workflow_run(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<WorkflowPathRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let path = resolve_workflow_path(&state, &body.path).map_err(err500)?;
    let workflow = dream_workflows::Workflow::load(&path).map_err(err500)?;
    let mode = Mode::parse(&state.mode).unwrap_or(Mode::Supervised);
    let runner = dream_workflows::WorkflowRunner::new(
        state.workspace_root.clone(),
        state.data_dir.clone(),
        mode,
    );
    let report = runner.run(&workflow).await.map_err(err500)?;
    Ok(Json(serde_json::to_value(report).map_err(err500)?))
}

async fn workflow_validate(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<WorkflowPathRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let path = resolve_workflow_path(&state, &body.path).map_err(err500)?;
    let workflow = dream_workflows::Workflow::load(&path).map_err(err500)?;
    let problems = workflow.problems();
    Ok(Json(serde_json::json!({
        "valid": problems.is_empty(),
        "problems": problems,
    })))
}

#[derive(Debug, Deserialize)]
struct WorkflowSaveRequest {
    workflow: dream_workflows::Workflow,
}

async fn workflow_save(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<WorkflowSaveRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    body.workflow.validate().map_err(err500)?;
    let dir = state.workspace_root.join("workflows");
    std::fs::create_dir_all(&dir).map_err(err500)?;
    // A symlinked workflows/ dir must not redirect the write out.
    let root = state
        .workspace_root
        .canonicalize()
        .unwrap_or_else(|_| state.workspace_root.clone());
    let dir = dir.canonicalize().map_err(err500)?;
    if !dir.starts_with(&root) {
        return Err(err500(anyhow!(
            "workflows directory escapes the workspace via a symlink"
        )));
    }
    let safe_name: String = body
        .workflow
        .name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let path = dir.join(format!("{}.json", safe_name));
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&body.workflow).map_err(err500)?,
    )
    .map_err(err500)?;
    Ok(Json(serde_json::json!({
        "path": path.strip_prefix(&state.workspace_root)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| path.to_string_lossy().to_string()),
    })))
}

// ---- Voice, schedules, remotes (Phase 7) ----

/// Transcribe base64 audio posted by the dashboard voice panel.
/// The audio is written to a temp file and transcribed with the
/// detected engine; the honest "no engine" error is returned as
/// a 503 with the check report, never an invented transcript.
#[derive(Debug, Deserialize)]
struct VoiceTranscribeRequest {
    audio_b64: String,
    #[serde(default = "default_audio_format")]
    format: String,
}

fn default_audio_format() -> String {
    "webm".to_string()
}

async fn voice_transcribe(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<VoiceTranscribeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let bytes = base64_decode(&body.audio_b64).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "audio_b64 is not valid base64"})),
        )
    })?;
    let ext = match body.format.as_str() {
        "wav" => "wav",
        "mp3" => "mp3",
        "ogg" => "ogg",
        "m4a" => "m4a",
        _ => "webm",
    };
    // create_new with a pid+nanos name: a pre-planted symlink at a
    // predictable temp path must not redirect the write.
    let tmp = std::env::temp_dir().join(format!(
        "dream-voice-api-{}-{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        ext
    ));
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(err500)?;
        f.write_all(&bytes).map_err(err500)?;
    }
    let result = tokio::task::spawn_blocking(move || {
        let r = dream_voice::transcribe(&tmp);
        let _ = std::fs::remove_file(&tmp);
        r
    })
    .await
    .map_err(err500)?;
    match result {
        Ok(t) => {
            if let Ok(memory) = dream_memory::MemoryStore::open(&state.memory_path()) {
                let _ = memory.record_conversation(
                    "voice",
                    "user",
                    &format!(
                        "[voice transcript via API, engine: {}] {}",
                        t.engine, t.text
                    ),
                );
            }
            Ok(Json(serde_json::json!({
                "text": t.text,
                "engine": t.engine,
            })))
        }
        Err(e) => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut nbits = 0;
    for c in s.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' => 62,
            '/' => 63,
            '=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Some(out)
}

async fn schedules_list(
    State(state): State<Arc<ApiState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let store = dream_cron::ScheduleStore::open(&state.data_dir).map_err(err500)?;
    Ok(Json(serde_json::to_value(store.schedules).map_err(err500)?))
}

#[derive(Debug, Deserialize)]
struct ScheduleAddRequest {
    name: String,
    cron: String,
    kind: String,
    target: String,
}

async fn schedules_add(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<ScheduleAddRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let kind = match body.kind.as_str() {
        "workflow" => dream_cron::ScheduleKind::Workflow,
        "goal" => dream_cron::ScheduleKind::Goal,
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": format!("kind must be 'workflow' or 'goal', got '{}'", other)}),
                ),
            ))
        }
    };
    let schedule =
        dream_cron::Schedule::new(&body.name, &body.cron, kind, &body.target).map_err(err500)?;
    let mut store = dream_cron::ScheduleStore::open(&state.data_dir).map_err(err500)?;
    store.add(schedule.clone()).map_err(err500)?;
    Ok(Json(serde_json::to_value(schedule).map_err(err500)?))
}

/// Background tick for `dream serve`: execute every due schedule
/// once, then record its status and next run. Failures are logged
/// to stderr, never panic the server.
async fn run_due_schedules(state: &Arc<ApiState>) {
    let Ok(mut store) = dream_cron::ScheduleStore::open(&state.data_dir) else {
        return;
    };
    let now = dream_cron::now_unix();
    let due: Vec<dream_cron::Schedule> = store.due(now).iter().map(|s| (*s).clone()).collect();
    for schedule in due {
        let status = match schedule.kind {
            dream_cron::ScheduleKind::Workflow => {
                // Same confinement as /v1/workflows/run: a schedule
                // target must not point outside the workspace.
                let loaded = resolve_workflow_path(state, &schedule.target)
                    .and_then(|path| dream_workflows::Workflow::load(&path));
                match loaded {
                    Ok(wf) => {
                        let mode = Mode::parse(&state.mode).unwrap_or(Mode::Supervised);
                        let runner = dream_workflows::WorkflowRunner::new(
                            state.workspace_root.clone(),
                            state.data_dir.clone(),
                            mode,
                        );
                        match runner.run(&wf).await {
                            Ok(r) if r.success => "ok".to_string(),
                            Ok(_) => "failed".to_string(),
                            Err(e) => format!("failed: {}", e),
                        }
                    }
                    Err(e) => format!("failed: {}", e),
                }
            }
            dream_cron::ScheduleKind::Goal => match state.ensure_runtime().await {
                Ok(mut guard) => match guard.as_mut() {
                    Some(runtime) => match runtime.run(&schedule.target).await {
                        Ok(r) => format!("{:?}", r.status),
                        Err(e) => format!("failed: {}", e),
                    },
                    None => "failed: no runtime".to_string(),
                },
                Err(e) => format!("failed: {}", e),
            },
        };
        eprintln!("[schedule {}] {}", schedule.name, status);
        if let Some(s) = store.get_mut(&schedule.name) {
            s.mark_run(now, &status);
        }
        let _ = store.save();
    }
}

#[derive(Debug, Deserialize)]
struct ScheduleNameRequest {
    name: String,
}

async fn schedules_run_now(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<ScheduleNameRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut store = dream_cron::ScheduleStore::open(&state.data_dir).map_err(err500)?;
    let schedule = store
        .get(&body.name)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": format!("no schedule named '{}'", body.name)})),
            )
        })?
        .clone();
    // The API runs schedules with its own runtime (Demo provider,
    // Autonomous pre-grants, approvals denied) — the same policy
    // as POST /v1/run.
    let status = match schedule.kind {
        dream_cron::ScheduleKind::Workflow => {
            let path = resolve_workflow_path(&state, &schedule.target).map_err(err500)?;
            let wf = dream_workflows::Workflow::load(&path).map_err(err500)?;
            let mode = Mode::parse(&state.mode).unwrap_or(Mode::Supervised);
            let runner = dream_workflows::WorkflowRunner::new(
                state.workspace_root.clone(),
                state.data_dir.clone(),
                mode,
            );
            let report = runner.run(&wf).await.map_err(err500)?;
            if report.success {
                "ok".to_string()
            } else {
                "failed".to_string()
            }
        }
        dream_cron::ScheduleKind::Goal => {
            let mut guard = state.ensure_runtime().await.map_err(err500)?;
            let runtime = guard
                .as_mut()
                .ok_or_else(|| err500(anyhow!("no runtime")))?;
            let report = runtime.run(&schedule.target).await.map_err(err500)?;
            format!("{:?}", report.status)
        }
    };
    let now = dream_cron::now_unix();
    if let Some(s) = store.get_mut(&body.name) {
        s.mark_run(now, &status);
    }
    store.save().map_err(err500)?;
    Ok(Json(
        serde_json::json!({ "name": body.name, "status": status }),
    ))
}

async fn remotes_list(
    State(state): State<Arc<ApiState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let registry = dream_remote::RemoteRegistry::open(&state.data_dir).map_err(err500)?;
    // Never leak tokens over the API: list names + URLs only.
    let out: Vec<serde_json::Value> = registry
        .remotes
        .iter()
        .map(|r| {
            serde_json::json!({
                "name": r.name,
                "url": r.url,
                "token_set": r.token.is_some(),
            })
        })
        .collect();
    Ok(Json(serde_json::json!(out)))
}

#[derive(Debug, Deserialize)]
struct RemoteAddRequest {
    name: String,
    url: String,
    #[serde(default)]
    token: Option<String>,
}

async fn remotes_add(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<RemoteAddRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut registry = dream_remote::RemoteRegistry::open(&state.data_dir).map_err(err500)?;
    registry
        .add(dream_remote::Remote {
            name: body.name.clone(),
            url: body.url,
            token: body.token,
        })
        .map_err(err500)?;
    Ok(Json(
        serde_json::json!({ "name": body.name, "added": true }),
    ))
}

#[derive(Debug, Deserialize)]
struct RemoteRunRequest {
    name: String,
    goal: String,
}

async fn remote_run(
    State(state): State<Arc<ApiState>>,
    Json(body): Json<RemoteRunRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let registry = dream_remote::RemoteRegistry::open(&state.data_dir).map_err(err500)?;
    let remote = registry.get(&body.name).cloned().ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": format!("no remote named '{}'", body.name)})),
        )
    })?;
    let goal = body.goal.clone();
    let report = tokio::task::spawn_blocking(move || {
        let client = dream_remote::RemoteClient::new(&remote);
        client.run_goal(&goal)
    })
    .await
    .map_err(err500)?
    .map_err(err500)?;
    Ok(Json(serde_json::json!({
        "origin": "remote",
        "remote": body.name,
        "report": report,
    })))
}

// ---- MCP over SSE ----

async fn mcp_sse(
    State(state): State<Arc<ApiState>>,
) -> Result<
    Sse<impl tokio_stream::Stream<Item = Result<Event, std::convert::Infallible>>>,
    (StatusCode, Json<serde_json::Value>),
> {
    let session_id = format!(
        "sess_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        state.sessions.fetch_add(1, Ordering::SeqCst)
    );
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    {
        let mut sessions = state.mcp_sessions.lock().await;
        // Bound session growth; dead sessions are pruned on insert.
        sessions.retain(|_, tx| !tx.is_closed());
        if sessions.len() >= 64 {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({"error": "too many MCP sessions"})),
            ));
        }
        sessions.insert(session_id.clone(), tx);
    }
    let endpoint = Event::default()
        .event("endpoint")
        .data(format!("/mcp/messages?session_id={}", session_id));
    let stream = UnboundedReceiverStream::new(rx).map(|msg| {
        Ok::<Event, std::convert::Infallible>(Event::default().event("message").data(msg))
    });
    let stream = tokio_stream::once(Ok(endpoint)).chain(stream);
    Ok(Sse::new(stream))
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    session_id: Option<String>,
}

async fn mcp_messages(
    State(state): State<Arc<ApiState>>,
    Query(q): Query<MessagesQuery>,
    Json(req): Json<JsonRpcRequest>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let Some(session_id) = q.session_id else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "missing session_id query parameter"})),
        ));
    };
    // Validate the session BEFORE executing anything: an unknown
    // session must not cause tool execution whose response is then
    // discarded.
    let tx = {
        let sessions = state.mcp_sessions.lock().await;
        let Some(tx) = sessions.get(&session_id) else {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "unknown MCP session; reconnect to /mcp/sse"})),
            ));
        };
        tx.clone()
    };
    let resp = state.mcp.handle(&req).await;
    let text = serde_json::to_string(&resp).map_err(err500)?;
    tx.send(text)
        .map_err(|_| err500(anyhow!("MCP SSE session closed")))?;
    Ok(StatusCode::ACCEPTED)
}

fn err500<E: std::fmt::Display>(e: E) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({"error": e.to_string()})),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn test_server() -> ApiServer {
        // Unique per server: process id + an atomic counter on top
        // of the clock. Naming the dir from subsec_nanos alone
        // collided when two servers were created in the same
        // nanosecond under parallel load, so both shared one
        // memory.db and the vector-index rebuild hit SQLite
        // "database is locked" (flaky memory_vector test).
        static TEST_DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "dream-api-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos(),
            n
        ));
        ApiServer::new("127.0.0.1:0", "autonomous")
            .with_data_dir(dir)
            .with_workspace(std::env::temp_dir())
    }

    async fn get(router: &Router, path: &str) -> (StatusCode, String) {
        let resp = router
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).to_string())
    }

    #[tokio::test]
    async fn health_and_status_answer() {
        let router = test_server().router();
        let (status, body) = get(&router, "/health").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"status\":\"ok\""));
        let (status, body) = get(&router, "/v1/status").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("autonomous"));
        let (status, _) = get(&router, "/nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn tools_route_lists_the_registry() {
        let router = test_server().router();
        let (status, body) = get(&router, "/v1/tools").await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["count"].as_u64().unwrap() >= 40);
        assert!(v["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "calculator"));
    }

    #[tokio::test]
    async fn memory_vector_route_reports_its_mode() {
        let server = test_server();
        let router = server.router();
        let (status, body) = get(&router, "/v1/memory/vector?q=rust").await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        // No Ollama in this VM: the mode must say tfidf.
        assert_eq!(v["mode"], "tfidf");
        assert!(v["hits"].is_array());
    }

    #[tokio::test]
    async fn plan_route_returns_a_real_plan() {
        let router = test_server().router();
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/plan")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"goal": "write a readme"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v["steps"].is_array());
    }

    #[tokio::test]
    async fn plan_answers_while_a_run_holds_the_runtime_lock() {
        // M2 (API part): /v1/plan must not take the runtime mutex.
        // A supervised run holds that lock for its whole duration
        // (including while it blocks awaiting approval); planning
        // is pure, so it answers anyway.
        let server = test_server();
        let state = server.build_state();
        let held = state.runtime.lock().await;
        let router = server.router_with_state(state.clone());
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            router.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/plan")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"goal": "write a readme"}"#))
                    .unwrap(),
            ),
        )
        .await;
        assert!(
            resp.is_ok(),
            "plan must not wait on the runtime lock held by a run"
        );
        let resp = resp.unwrap().unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        drop(held);
    }

    #[test]
    fn workflow_path_resolution_rejects_escape_attempts() {
        let state = test_server().build_state();
        assert!(resolve_workflow_path(&state, "/etc/passwd").is_err());
        assert!(resolve_workflow_path(&state, "/tmp/evil.json").is_err());
        assert!(resolve_workflow_path(&state, "../secret.json").is_err());
        assert!(resolve_workflow_path(&state, "workflows/../../secret.json").is_err());
        // A plain relative reference still resolves under the root.
        let path = resolve_workflow_path(&state, "workflows/example.json").unwrap();
        assert!(path.starts_with(state.workspace_root.canonicalize().unwrap()));
    }

    #[test]
    fn token_comparison_is_constant_time_and_exact() {
        // Phase 8 (security audit): the bearer-token comparison must
        // not short-circuit on the first differing byte.
        assert!(tokens_equal("Bearer secret", "Bearer secret"));
        assert!(!tokens_equal("Bearer secret", "Bearer secrex"));
        assert!(!tokens_equal("Bearer secret", "Bearer secre"));
        assert!(!tokens_equal("Bearer secret", "Bearer secrets"));
        assert!(!tokens_equal("", "Bearer secret"));
        assert!(tokens_equal("", ""));
    }

    #[tokio::test]
    async fn token_auth_rejects_without_a_bearer_token() {
        let server = ApiServer::new_with_token("127.0.0.1:0", "supervised", Some("secret".into()));
        let router = server.router();
        let (status, _) = get(&router, "/v1/status").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/status")
                    .header("Authorization", "Bearer secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        // /health stays open even with a token.
        let (status, _) = get(&router, "/health").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn live_server_answers_health_over_tcp() {
        let server = test_server();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = server.router();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let body = tokio::task::spawn_blocking(move || {
            let agent = dream_http::agent_for(&format!("http://{}", addr), 5);
            agent
                .get(&format!("http://{}/health", addr))
                .call()
                .unwrap()
                .body_mut()
                .read_to_string()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(body.contains("\"status\":\"ok\""));
    }

    #[tokio::test]
    async fn dashboard_serves_html() {
        let router = test_server().router();
        let (status, body) = get(&router, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Dream Agent"));
        assert!(body.contains("Run a goal"));
        assert!(body.contains("polled every 10"));
    }

    #[tokio::test]
    async fn monitor_route_reports_no_data_yet() {
        let router = test_server().router();
        let (status, body) = get(&router, "/v1/monitor").await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["sessions_total"], 0);
        assert_eq!(v["evaluations"]["runs"], 0);
        assert_eq!(v["tool_usage_source"], "workflow_runs");
    }

    #[tokio::test]
    async fn workspace_route_lists_real_files() {
        let server = test_server();
        let ws = std::env::temp_dir().join(format!(
            "dream-api-ws-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("hello.txt"), "hi").unwrap();
        let server = server.with_workspace(ws.clone());
        let router = server.router();
        let (status, body) = get(&router, "/v1/workspace").await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "hello.txt"));
        assert!(v["config"].is_null());
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn memory_graph_route_returns_edges_and_decisions() {
        let router = test_server().router();
        let (status, body) = get(&router, "/v1/memory/graph").await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["edges"].is_array());
        assert!(v["decisions"].is_array());
        assert!(v["facts"].is_array());
    }

    #[tokio::test]
    async fn voice_transcribe_rejects_bad_base64() {
        let router = test_server().router();
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/voice/transcribe")
                    .header("Content-Type", "application/json")
                    .body(Body::from(
                        r#"{"audio_b64": "!!!not-base64!!!", "format": "wav"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn voice_transcribe_without_engine_is_503_not_a_fake_transcript() {
        let router = test_server().router();
        // "UklGRg==" is a tiny (truncated) WAV header — valid
        // base64, so the handler reaches the engine check.
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/voice/transcribe")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"audio_b64": "UklGRg==", "format": "wav"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        // No whisper.cpp and (normally) no key in this VM: 503 with
        // the honest error. If an engine IS configured, the call
        // still must not invent a transcript from 6 bytes — it
        // errors on the broken audio instead.
        assert!(
            resp.status() == StatusCode::SERVICE_UNAVAILABLE
                || resp.status() == StatusCode::INTERNAL_SERVER_ERROR
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v.get("error").is_some());
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("\"text\""));
    }

    #[tokio::test]
    async fn schedules_add_list_and_run_now_missing() {
        let server = test_server();
        let router = server.router();
        let (status, body) = get(&router, "/v1/schedules").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "[]");
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/schedules")
                    .header("Content-Type", "application/json")
                    .body(Body::from(
                        r#"{"name": "morning", "cron": "0 9 * * *", "kind": "goal", "target": "write a digest"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let (status, body) = get(&router, "/v1/schedules").await;
        assert_eq!(status, StatusCode::OK);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["name"], "morning");
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/schedules/run-now")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"name": "ghost"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn remotes_add_list_never_leaks_tokens() {
        let router = test_server().router();
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/remotes")
                    .header("Content-Type", "application/json")
                    .body(Body::from(
                        r#"{"name": "office", "url": "http://127.0.0.1:8080", "token": "super-secret-token"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let (status, body) = get(&router, "/v1/remotes").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"name\":\"office\""));
        assert!(!body.contains("super-secret-token"));
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v[0]["token_set"], true);
    }

    #[test]
    fn base64_decode_roundtrip() {
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
        assert!(base64_decode("!!!").is_none());
    }

    #[tokio::test]
    async fn workflows_list_and_validate() {
        let server = test_server();
        let ws = std::env::temp_dir().join(format!(
            "dream-api-wflist-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(ws.join("workflows").join("examples")).unwrap();
        std::fs::write(
            ws.join("workflows").join("examples").join("calc.json"),
            r#"{"name":"calc","steps":[{"id":"a","kind":"tool","tool":"calculator","args":{"expression":"1 + 1"}}]}"#,
        )
        .unwrap();
        let server = server.with_workspace(ws.clone());
        let router = server.router();
        let (status, body) = get(&router, "/v1/workflows").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("calc"));
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/workflows/validate")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"path": "workflows/examples/calc.json"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["valid"], true);
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn workflow_run_executes_a_tool_step() {
        let server = test_server();
        let ws = std::env::temp_dir().join(format!(
            "dream-api-wfrun-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(
            ws.join("wf.json"),
            r#"{"name":"calc","steps":[{"id":"a","kind":"tool","tool":"calculator","args":{"expression":"40 + 2"}}]}"#,
        )
        .unwrap();
        let server = server.with_workspace(ws.clone());
        let router = server.router();
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/workflows/run")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"path": "wf.json"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["success"], true);
        assert!(v["steps"][0]["output"].as_str().unwrap().contains("42"));
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[tokio::test]
    async fn workflow_save_rejects_invalid_workflows() {
        let router = test_server().router();
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/workflows/save")
                    .header("Content-Type", "application/json")
                    .body(Body::from(
                        r#"{"workflow": {"name": "bad", "steps": [{"id": "a", "kind": "tool", "tool": "nope"}]}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}

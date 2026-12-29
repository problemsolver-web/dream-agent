//! `dream-runtime` — Layer 4 + Layer 3: the agent execution loop.
//!
//! The loop, for one goal:
//!
//! ```text
//! goal → plan → delegate → for each step:
//!          route model → permission check → act (tool) → observe
//!          → verify with evidence → on failure: record attempt,
//!            replan, retry once → next step
//!       → report (complete only with evidence)
//! ```
//!
//! A task is only marked complete with **proof**: the Reviewer must
//! verify evidence for the final step. A passing model response alone
//! never completes a task. Every step, decision and fallback is written
//! to the event journal and to memory (System 6), so a later session
//! can continue the work.
//!
//! The Agent Intelligence Lab (System 12) lives here too: it records
//! success rate, cost, latency and error class per run. It improves
//! *strategies and configuration* from evidence — it never rewrites
//! core code or safety policies.

use anyhow::Result;
use dream_events::{Event, EventJournal, EventKind};
use dream_memory::{AttemptRecord, MemoryStore};
use dream_orchestrator::{Coordinator, ReviewVerdict, Reviewer};
use dream_permissions::{Mode, PermissionEngine, Policy};
use dream_providers::{chat_with_fallback, ChatMessage, ChatRequest, Provider};
use dream_reasoning::{
    DoomLoopDetector, DoomVerdict, IntelligenceRouter, Planner, RouterConfig, TaskType,
};
use dream_sessions::{new_session, SessionStatus, SessionStore};
use dream_tools::{ToolContext, ToolRegistry, ToolResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepReport {
    pub step_id: String,
    pub description: String,
    pub success: bool,
    pub output: String,
    pub evidence_count: usize,
    pub attempts: u32,
    /// True when the step was skipped because a dependency failed.
    #[serde(default)]
    pub skipped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Completed,
    Failed,
    NeedsApproval,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub session_id: String,
    pub goal: String,
    pub status: RunStatus,
    pub steps: Vec<StepReport>,
    pub estimated_cost_usd: f64,
    pub duration_ms: u64,
    pub evidence_count: usize,
    pub error: Option<String>,
}

pub struct RuntimeConfig {
    pub mode: Mode,
    pub workspace_root: PathBuf,
    pub data_dir: PathBuf,
    pub policy: Policy,
    pub router_config: RouterConfig,
    /// Terminal timeout in seconds (Lab proposals may raise it).
    pub terminal_timeout_secs: u64,
    /// Retry policy for failed steps (Lab proposals may tune it).
    pub retry_policy: dream_reasoning::RetryPolicy,
    /// When a run fails, restore the checkpoint taken at run start.
    /// Default: on in Autonomous mode, off otherwise (in Supervised
    /// mode the user decides; a silent rollback would hide the failure).
    pub auto_rollback: bool,
}

impl RuntimeConfig {
    pub fn new(mode: Mode, workspace_root: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            mode,
            workspace_root,
            data_dir,
            policy: Policy::with_mode(mode),
            router_config: RouterConfig::default(),
            terminal_timeout_secs: 30,
            retry_policy: dream_reasoning::RetryPolicy::default(),
            auto_rollback: mode == Mode::Autonomous,
        }
    }
}

/// Classify an error for the evaluation lab. Cheap and honest: a
/// keyword table, documented as such.
pub fn classify_error(message: &str) -> &'static str {
    let m = message.to_lowercase();
    if m.contains("timed out") || m.contains("timeout") {
        "timeout"
    } else if m.contains("denied") || m.contains("not allowed") || m.contains("approval") {
        "permission"
    } else if m.contains("not found") || m.contains("no such file") {
        "not_found"
    } else if m.contains("rate limit") || m.contains("429") || m.contains("provider") {
        "provider"
    } else if m.contains("verif") {
        "verification"
    } else {
        "other"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationRecord {
    pub task: String,
    pub success: bool,
    pub cost_usd: f64,
    pub latency_ms: u64,
    pub error_class: Option<String>,
    /// How the run recovered, if it failed: `retried`, `replanned`,
    /// `rolled-back`, `asked-user`, or `none`.
    #[serde(default)]
    pub recovery: Option<String>,
    /// Steps attempted in this run.
    #[serde(default)]
    pub steps: u32,
    /// Evidence items produced in this run.
    #[serde(default)]
    pub evidence_count: usize,
}

/// Agent Intelligence Lab (System 12): evidence-based evaluation.
/// It records *outcomes* and reports aggregates. It does not rewrite
/// code, prompts or policies on its own — proposed changes are
/// surfaced to the user as versioned, reversible suggestions.
#[derive(Debug, Default)]
pub struct EvaluationLab {
    records: Vec<EvaluationRecord>,
}

impl EvaluationLab {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, record: EvaluationRecord) {
        self.records.push(record);
    }

    pub fn success_rate(&self) -> f64 {
        if self.records.is_empty() {
            return 0.0;
        }
        self.records.iter().filter(|r| r.success).count() as f64 / self.records.len() as f64
    }

    pub fn avg_cost_usd(&self) -> f64 {
        if self.records.is_empty() {
            return 0.0;
        }
        self.records.iter().map(|r| r.cost_usd).sum::<f64>() / self.records.len() as f64
    }

    pub fn avg_latency_ms(&self) -> f64 {
        if self.records.is_empty() {
            return 0.0;
        }
        self.records
            .iter()
            .map(|r| r.latency_ms as f64)
            .sum::<f64>()
            / self.records.len() as f64
    }

    pub fn errors_by_class(&self) -> HashMap<String, usize> {
        let mut map = HashMap::new();
        for r in &self.records {
            if let Some(c) = &r.error_class {
                *map.entry(c.clone()).or_insert(0) += 1;
            }
        }
        map
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Recovery outcomes across all recorded runs.
    pub fn recovery_outcomes(&self) -> HashMap<String, usize> {
        let mut map = HashMap::new();
        for r in &self.records {
            if let Some(rec) = &r.recovery {
                *map.entry(rec.clone()).or_insert(0) += 1;
            }
        }
        map
    }

    /// The Evaluation Lab v2 report: success, cost, latency, error
    /// classes *and* recovery outcomes — did the agent recover, roll
    /// back, or need a human?
    pub fn report(&self) -> LabReport {
        LabReport {
            runs: self.records.len(),
            success_rate: self.success_rate(),
            avg_cost_usd: self.avg_cost_usd(),
            avg_latency_ms: self.avg_latency_ms(),
            errors_by_class: self.errors_by_class(),
            recovery_outcomes: self.recovery_outcomes(),
            total_evidence: self.records.iter().map(|r| r.evidence_count).sum(),
        }
    }
}

/// Aggregate view of the Evaluation Lab (System 12, v2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabReport {
    pub runs: usize,
    pub success_rate: f64,
    pub avg_cost_usd: f64,
    pub avg_latency_ms: f64,
    pub errors_by_class: HashMap<String, usize>,
    pub recovery_outcomes: HashMap<String, usize>,
    pub total_evidence: usize,
}

// ------------------------------------------------- Phase 3: Lab proposals

/// A config-level change the Lab may propose. Only configuration
/// changes are ever proposed — never code rewrites, never safety
/// policy changes. Every proposal is versioned and reversible.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ConfigChange {
    RouterOverride {
        task_type: String,
        provider: String,
        model: String,
    },
    TerminalTimeoutSecs {
        secs: u64,
    },
    RetryPolicy {
        max_attempts: u32,
        base_backoff_ms: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Proposed,
    Applied,
    RolledBack,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImprovementProposal {
    pub id: String,
    pub title: String,
    pub rationale: String,
    /// The evidence, in plain numbers (e.g. "openai: 4 runs, 25% success").
    pub evidence: String,
    pub change: ConfigChange,
    pub status: ProposalStatus,
    pub version: u32,
    /// Previous value, for rollback (JSON-encoded).
    #[serde(default)]
    pub previous_value_json: Option<String>,
}

fn classify_goal_task_type(goal: &str) -> &'static str {
    let g = goal.to_lowercase();
    if g.contains("research") || g.contains("competitor") || g.contains("compare") {
        "research"
    } else if g.contains("test")
        || g.contains("code")
        || g.contains("build")
        || g.contains("website")
    {
        "coding"
    } else {
        "simple"
    }
}

/// Analyse Evaluation Lab history and propose evidence-based,
/// config-level improvements. Proposals are *suggestions*: the
/// user approves (`dream lab apply`) before anything changes, and
/// every proposal can be rolled back. No proposal ever rewrites
/// core code or safety policies — the Lab cannot do that.
pub fn propose_improvements(rows: &[dream_memory::EvaluationRow]) -> Vec<ImprovementProposal> {
    let mut proposals: Vec<ImprovementProposal> = Vec::new();
    if rows.is_empty() {
        return proposals;
    }
    let mut n = 0usize;
    let mut next_id = move || {
        n += 1;
        format!("lab-{}", n)
    };

    // 1. A provider failing most of the time: switch its most common
    //    task type to the best-performing provider in history.
    let mut by_provider: std::collections::HashMap<String, Vec<&dream_memory::EvaluationRow>> =
        std::collections::HashMap::new();
    for row in rows {
        by_provider
            .entry(
                row.provider
                    .clone()
                    .unwrap_or_else(|| "unknown".to_string()),
            )
            .or_default()
            .push(row);
    }
    let best_provider: Option<String> = by_provider
        .iter()
        .filter(|(_, rs)| rs.len() >= 2)
        .map(|(p, rs)| {
            let ok = rs.iter().filter(|r| r.success).count() as f64 / rs.len() as f64;
            (p.clone(), ok)
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(p, _)| p);
    for (provider, prs) in &by_provider {
        if prs.len() >= 3 {
            let ok = prs.iter().filter(|r| r.success).count() as f64 / prs.len() as f64;
            if ok < 0.5 {
                if let Some(best) = &best_provider {
                    if best != provider && best != "unknown" {
                        let task_type = classify_goal_task_type(&prs[0].task);
                        let model = dream_providers::ProviderKind::from_id(best)
                            .map(|k| k.default_model().to_string())
                            .unwrap_or_else(|| "default".to_string());
                        proposals.push(ImprovementProposal {
                            id: next_id(),
                            title: format!(
                                "Route '{}' tasks away from {} (failing)",
                                task_type, provider
                            ),
                            rationale: format!(
                                "{} succeeded in only {:.0}% of {} recorded runs; {} succeeded more often.",
                                provider, ok * 100.0, prs.len(), best
                            ),
                            evidence: format!(
                                "{}: {} runs, {:.0}% success; {}: best in history",
                                provider, prs.len(), ok * 100.0, best
                            ),
                            change: ConfigChange::RouterOverride {
                                task_type: task_type.to_string(),
                                provider: best.clone(),
                                model,
                            },
                            status: ProposalStatus::Proposed,
                            version: 1,
                            previous_value_json: None,
                        });
                    }
                }
            }
        }
    }

    // 2. Repeated timeouts: raise the terminal timeout.
    let timeouts = rows
        .iter()
        .filter(|r| r.error_class.as_deref() == Some("timeout"))
        .count();
    if timeouts >= 2 {
        proposals.push(ImprovementProposal {
            id: next_id(),
            title: "Raise the terminal timeout to 120s".to_string(),
            rationale: format!(
                "{} recorded run(s) failed with a timeout; a longer timeout may let slow commands finish.",
                timeouts
            ),
            evidence: format!("timeout errors: {}", timeouts),
            change: ConfigChange::TerminalTimeoutSecs { secs: 120 },
            status: ProposalStatus::Proposed,
            version: 1,
            previous_value_json: None,
        });
    }

    // 3. High average cost: route simple tasks to the cheapest model.
    let avg_cost: f64 = rows.iter().map(|r| r.cost_usd).sum::<f64>() / rows.len() as f64;
    if avg_cost > 0.05 {
        proposals.push(ImprovementProposal {
            id: next_id(),
            title: "Route simple tasks to the cheapest model (groq)".to_string(),
            rationale: format!(
                "Average recorded cost is ${:.4} per run; simple tasks do not need a strong model.",
                avg_cost
            ),
            evidence: format!("avg cost ${:.4} over {} runs", avg_cost, rows.len()),
            change: ConfigChange::RouterOverride {
                task_type: "simple".to_string(),
                provider: "groq".to_string(),
                model: "llama-3.3-70b-versatile".to_string(),
            },
            status: ProposalStatus::Proposed,
            version: 1,
            previous_value_json: None,
        });
    }
    proposals
}

/// Something that can ask a human for approval. The CLI implements
/// this by prompting on stdin; headless runs pass `None` and stop
/// with `NeedsApproval` instead of acting.
pub trait Approver: Send + Sync {
    fn approve(&self, category: dream_permissions::Category, action: &str) -> bool;
}

pub struct AgentRuntime {
    config: RuntimeConfig,
    providers: Vec<Box<dyn Provider>>,
    router: IntelligenceRouter,
    journal: EventJournal,
    memory: Box<MemoryStore>,
    sessions: SessionStore,
    lab: EvaluationLab,
    approver: Option<Arc<dyn Approver>>,
    checkpoints: dream_checkpoints::CheckpointStore,
}

impl AgentRuntime {
    pub fn new(config: RuntimeConfig, providers: Vec<Box<dyn Provider>>) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        let journal = EventJournal::new(&config.data_dir)?;
        let memory = Box::new(MemoryStore::open(&config.data_dir.join("memory.db"))?);
        let sessions = SessionStore::open(&config.data_dir.join("sessions.db"))?;
        let checkpoints = dream_checkpoints::CheckpointStore::new(&config.data_dir)?;
        let router = IntelligenceRouter::new(config.router_config.clone());
        Ok(Self {
            config,
            providers,
            router,
            journal,
            memory,
            sessions,
            lab: EvaluationLab::new(),
            approver: None,
            checkpoints,
        })
    }

    pub fn set_approver(&mut self, approver: Arc<dyn Approver>) {
        self.approver = Some(approver);
    }

    pub fn lab(&self) -> &EvaluationLab {
        &self.lab
    }

    pub fn checkpoint_store(&self) -> &dream_checkpoints::CheckpointStore {
        &self.checkpoints
    }

    pub fn memory(&self) -> &MemoryStore {
        &self.memory
    }

    fn task_type_for_tool(tool: &str, description: &str) -> TaskType {
        match tool {
            "web_fetch" | "research_topic" => TaskType::Research,
            "fs_write" | "terminal" => TaskType::Coding,
            _ => {
                if description.to_lowercase().contains("private")
                    || description.to_lowercase().contains("secret")
                    || description.to_lowercase().contains("password")
                {
                    TaskType::Private
                } else {
                    TaskType::Simple
                }
            }
        }
    }

    /// Plan a goal without executing it (`dream plan`).
    pub fn plan_only(&self, goal: &str) -> dream_reasoning::Plan {
        Planner::plan_v2(goal)
    }

    /// Run a goal to completion (or failure) and return the report.
    pub async fn run(&mut self, goal: &str) -> Result<RunReport> {
        let started = Instant::now();
        let mut session = new_session(goal, self.config.mode.as_str());
        // Unique id per run (new_session uses seconds; add a suffix).
        session.id = format!("{}_{}", session.id, dream_events::new_id("run"));
        let session_id = session.id.clone();
        self.sessions.create(&session)?;
        self.journal.append(&Event::new(
            &session_id,
            EventKind::SessionStarted,
            "runtime",
            &format!("goal: {}", goal),
        ))?;
        self.journal.append(&Event::new(
            &session_id,
            EventKind::GoalReceived,
            "runtime",
            goal,
        ))?;
        let _ = self.memory.record_conversation(&session_id, "user", goal);

        // Transactional autonomy (Phase 2): checkpoint the workspace
        // before touching it, so a failed run can be rolled back.
        // A checkpoint failure does not stop the run — it disables
        // auto-rollback and is recorded in the journal.
        let run_checkpoint = self
            .checkpoints
            .create(
                &self.config.workspace_root,
                &format!("run start: {}", goal),
                Some(&session_id),
            )
            .map_err(|e| {
                let _ = self.journal.append(&Event::new(
                    &session_id,
                    EventKind::StepFailed,
                    "checkpoints",
                    &format!("run-start checkpoint failed: {}", e),
                ));
                e
            })
            .ok()
            .map(|c| c.id);
        if run_checkpoint.is_none() {
            let _ = self.journal.append(&Event::new(
                &session_id,
                EventKind::StepFailed,
                "checkpoints",
                "run-start checkpoint unavailable; auto-rollback disabled for this run",
            ));
        }

        let mut plan = Planner::plan_v2(goal);
        // Execute in dependency order; a plan that cannot be ordered
        // is broken — fall back to plan order and record it.
        let ordered_steps = match dream_reasoning::topological_order(&plan) {
            Ok(steps) => steps,
            Err(e) => {
                let _ = self.journal.append(&Event::new(
                    &session_id,
                    EventKind::PlanRevised,
                    "planner",
                    &format!(
                        "plan could not be topologically ordered ({}); using plan order",
                        e
                    ),
                ));
                plan.steps.clone()
            }
        };
        self.journal.append(
            &Event::new(
                &session_id,
                EventKind::PlanCreated,
                "planner",
                &format!("{} steps", plan.steps.len()),
            )
            .with_data(serde_json::json!({"steps": plan.steps.len()})),
        )?;
        let assignments = Coordinator::delegate(&plan);
        debug_assert!(Coordinator::validate(&assignments));

        let mut permissions = PermissionEngine::new(self.config.policy.clone());
        // Grant the categories the loop needs in this mode, within the
        // workspace. The policy still enforces hard boundaries.
        let ctx = ToolContext {
            workspace_root: self.config.workspace_root.clone(),
            terminal_timeout_secs: self.config.terminal_timeout_secs,
            checkpoint_dir: Some(self.config.data_dir.join("checkpoints")),
            history_path: Some(self.config.data_dir.join("terminal-history.jsonl")),
            data_dir: Some(self.config.data_dir.clone()),
        };

        let mut reports: Vec<StepReport> = Vec::new();
        let mut total_cost = 0.0f64;
        let mut failed: Option<String> = None;
        let mut needs_approval = false;
        let mut recovery: Option<String> = None;
        let mut failed_step_ids: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let retry_policy = self.config.retry_policy;
        let mut doom = DoomLoopDetector::new();

        for step in &ordered_steps {
            let step = step.clone();
            if permissions.is_stopped() {
                failed = Some("emergency stop".to_string());
                break;
            }
            // A step whose dependency failed is skipped, not run
            // against a broken state.
            if step.depends_on.iter().any(|d| failed_step_ids.contains(d)) {
                reports.push(StepReport {
                    step_id: step.id.clone(),
                    description: step.description.clone(),
                    success: false,
                    output: "skipped: a dependency failed".to_string(),
                    evidence_count: 0,
                    attempts: 0,
                    skipped: true,
                });
                failed_step_ids.insert(step.id.clone());
                continue;
            }
            // Doom-loop guard: identical tool+args oscillating in
            // the plan burns budget without progress. 4th in a
            // 6-step window fails the step without executing.
            if step.tool != "none"
                && doom.record(&step.tool, &step.args.to_string()) == DoomVerdict::Trip
            {
                reports.push(StepReport {
                    step_id: step.id.clone(),
                    description: step.description.clone(),
                    success: false,
                    output: "doom-loop circuit breaker: identical tool call repeated in window"
                        .to_string(),
                    evidence_count: 0,
                    attempts: 0,
                    skipped: true,
                });
                failed_step_ids.insert(step.id.clone());
                continue;
            }
            self.journal.append(&Event::new(
                &session_id,
                EventKind::StepStarted,
                "runtime",
                &step.description,
            ))?;

            let task_type = Self::task_type_for_tool(&step.tool, &step.description);
            let decision = self.router.route(task_type);
            // m11: cost is counted per model call actually made, and
            // only for paid providers. The old code added the routed
            // estimate for every step — including tool steps that make
            // no model call — so a free Demo run reported $0.0195.
            let mut step_cost = 0.0f64;

            let mut attempts = 0u32;
            let mut step_failed = false;
            let mut result: ToolResult;
            loop {
                attempts += 1;
                if step.tool == "none" {
                    // Reasoning-only step: ask the model (with fallback).
                    let req = ChatRequest {
                        messages: vec![
                            ChatMessage::system(
                                "You are Dream Agent. Think step by step and answer concisely.",
                            ),
                            ChatMessage::user(&format!(
                                "Goal: {}\nStep: {}",
                                goal, step.description
                            )),
                        ],
                        model: decision.route.model.clone(),
                        temperature: 0.3,
                        json_mode: false,
                    };
                    match chat_with_fallback(&self.providers, &req) {
                        Ok((resp, used)) => {
                            if used != decision.route.provider_id {
                                self.journal.append(&Event::new(
                                    &session_id,
                                    EventKind::ModelFallback,
                                    "router",
                                    &format!("{} -> {}", decision.route.provider_id, used),
                                ))?;
                            }
                            // Demo and Ollama are free; only a paid
                            // provider's estimated cost counts.
                            if used != "demo" && used != "ollama" {
                                step_cost += decision.estimated_cost_usd;
                            }
                            // The written response is the evidence for a
                            // reasoning-only step (see dream-tools::Evidence::Reasoning).
                            let summary: String = resp.text.chars().take(200).collect();
                            result = ToolResult::ok(
                                resp.text,
                                vec![dream_tools::Evidence::Reasoning { summary }],
                            );
                        }
                        Err(e) => {
                            result = ToolResult::fail(format!("model call failed: {}", e));
                        }
                    }
                } else {
                    result =
                        ToolRegistry::execute(&step.tool, &step.args, &ctx, &mut permissions).await;
                }

                if result.needs_approval {
                    // Supervised mode: ask the approver (if any). A
                    // normal approval grants the category for this
                    // run; a hard-boundary approval (publish, spend,
                    // secrets) records an explicit one-shot approval
                    // for that exact action instead.
                    let approved = match (&self.approver, result.category) {
                        (Some(a), Some(cat)) => {
                            // Show the actual tool + arguments, not
                            // only the (model-written) description: a
                            // benign description must not smuggle a
                            // different path/command past the user.
                            let args_text: String =
                                dream_tools::redact_secrets(&step.args.to_string())
                                    .chars()
                                    .take(300)
                                    .collect();
                            let action = format!(
                                "{} [tool: {} args: {}]",
                                step.description, step.tool, args_text
                            );
                            let ok = a.approve(cat, &action);
                            if ok {
                                if cat.is_hard_boundary() {
                                    match &result.approval_action {
                                        Some(action) => {
                                            permissions.grant_explicit_approval(action, cat);
                                        }
                                        None => permissions.grant_category(cat),
                                    }
                                } else {
                                    permissions.grant_category(cat);
                                }
                            }
                            ok
                        }
                        _ => false,
                    };
                    if approved {
                        self.journal.append(&Event::new(
                            &session_id,
                            EventKind::ApprovalGranted,
                            "user",
                            &step.description,
                        ))?;
                        continue; // retry the step now that it is granted
                    }
                    needs_approval = true;
                    step_failed = true;
                    recovery = Some("asked-user".to_string());
                    failed = Some(format!("approval needed for step '{}'", step.description));
                    break;
                }

                // Verify with evidence — the Reviewer, not the model.
                // B1: the workspace root is passed so file evidence
                // is checked on disk (a 0-byte deliverable does not
                // verify) instead of trusted on existence alone.
                let evidence = result.evidence.clone();
                let review =
                    Reviewer::review_in(&step, &evidence, Some(&self.config.workspace_root));
                match review.verdict {
                    ReviewVerdict::Verified => {
                        self.journal.append(&Event::new(
                            &session_id,
                            EventKind::VerificationPassed,
                            "reviewer",
                            &review.reason,
                        ))?;
                        break;
                    }
                    ReviewVerdict::Rejected => {
                        self.journal.append(&Event::new(
                            &session_id,
                            EventKind::VerificationFailed,
                            "reviewer",
                            &review.reason,
                        ))?;
                        // M9: the failed step's output can contain
                        // file contents (e.g. a `.env` read), so it
                        // is redacted and truncated before it is
                        // persisted in memory.db.
                        let _ = self.memory.record_attempt(&AttemptRecord {
                            id: 0,
                            session_id: session_id.clone(),
                            task: step.description.clone(),
                            error: dream_tools::redact_secrets(
                                &result.output.chars().take(2000).collect::<String>(),
                            ),
                            attempted_fix: "replan and retry".to_string(),
                            verification: review.reason.clone(),
                            outcome: "failed".to_string(),
                            ts_unix: 0,
                        });
                        let max_attempts = 1 + step.max_retries;
                        if attempts >= max_attempts {
                            step_failed = true;
                            failed = Some(format!(
                                "step '{}' failed verification after {} attempts: {}",
                                step.description, attempts, review.reason
                            ));
                            break;
                        }
                        recovery = Some("replanned".to_string());
                        plan = Planner::replan(plan, &step.id, &review.reason);
                        self.journal.append(&Event::new(
                            &session_id,
                            EventKind::PlanRevised,
                            "planner",
                            &format!("replanned after failure of {}", step.id),
                        ))?;
                        // Back off before retrying, with a different
                        // approach (the replan above). Bounded sleeps
                        // keep tests fast.
                        tokio::time::sleep(std::time::Duration::from_millis(
                            retry_policy.backoff_ms(attempts),
                        ))
                        .await;
                        continue;
                    }
                }
            }

            total_cost += step_cost;
            let success = result.success && !step_failed;
            if !success {
                failed_step_ids.insert(step.id.clone());
            }
            reports.push(StepReport {
                step_id: step.id.clone(),
                description: step.description.clone(),
                success,
                output: result.output.chars().take(500).collect(),
                evidence_count: result.evidence.len(),
                attempts,
                skipped: false,
            });
            self.journal.append(&Event::new(
                &session_id,
                if success {
                    EventKind::StepCompleted
                } else {
                    EventKind::StepFailed
                },
                "runtime",
                &step.description,
            ))?;

            // A failed step does not abort the whole run: steps that
            // do not depend on it still run, and steps that do are
            // skipped at the top of the loop. Approval is the one
            // hard stop — without it, nothing further can run.
            if needs_approval {
                break;
            }
        }

        // Transactional autonomy: a failed run in Autonomous mode
        // rolls the workspace back to the run-start checkpoint, so a
        // half-finished run never leaves a broken project behind.
        // Supervised runs do not roll back silently — the user decides.
        if failed.is_some() && !needs_approval && self.config.auto_rollback {
            if let Some(ckpt_id) = &run_checkpoint {
                match self
                    .checkpoints
                    .restore(&self.config.workspace_root, ckpt_id)
                {
                    Ok(rep) => {
                        recovery = Some("rolled-back".to_string());
                        failed = Some(format!(
                            "{} (rolled back to checkpoint {}: {} file(s) restored, {} removed)",
                            failed.unwrap_or_default(),
                            ckpt_id,
                            rep.files_restored,
                            rep.files_removed
                        ));
                        let _ = self.journal.append(&Event::new(
                            &session_id,
                            EventKind::StepCompleted,
                            "checkpoints",
                            &format!("rolled back to {}", ckpt_id),
                        ));
                    }
                    Err(e) => {
                        failed = Some(format!(
                            "{} (rollback FAILED: {})",
                            failed.unwrap_or_default(),
                            e
                        ));
                    }
                }
            }
        }

        let status = if needs_approval {
            RunStatus::NeedsApproval
        } else if failed.is_some() {
            RunStatus::Failed
        } else {
            RunStatus::Completed
        };
        let evidence_count: usize = reports.iter().map(|r| r.evidence_count).sum();
        let steps_attempted = reports.len() as u32;
        let duration_ms = started.elapsed().as_millis() as u64;
        let report = RunReport {
            session_id: session_id.clone(),
            goal: goal.to_string(),
            status: status.clone(),
            steps: reports,
            estimated_cost_usd: total_cost,
            duration_ms,
            evidence_count,
            error: failed.clone(),
        };
        let report_json = serde_json::to_string(&report).unwrap_or_default();
        let session_status = match status {
            RunStatus::Completed => SessionStatus::Completed,
            RunStatus::Failed | RunStatus::Stopped => SessionStatus::Failed,
            RunStatus::NeedsApproval => SessionStatus::Paused,
        };
        self.sessions
            .set_status(&session_id, session_status, Some(&report_json))?;
        self.journal.append(&Event::new(
            &session_id,
            EventKind::SessionEnded,
            "runtime",
            &format!("status: {:?}", status),
        ))?;
        let _ = self.memory.record_decision(
            &session_id,
            &format!("run finished: {:?}", status),
            &format!(
                "evidence items: {}; estimated cost: ${:.4}",
                evidence_count, total_cost
            ),
        );
        self.lab.record(EvaluationRecord {
            task: goal.to_string(),
            success: status == RunStatus::Completed,
            cost_usd: total_cost,
            latency_ms: duration_ms,
            error_class: failed.as_ref().map(|e| classify_error(e).to_string()),
            recovery: recovery.clone(),
            steps: steps_attempted,
            evidence_count,
        });
        let _ = self.memory.record_evaluation(&dream_memory::EvaluationRow {
            session_id: session_id.clone(),
            task: goal.to_string(),
            provider: self.providers.first().map(|p| p.id().to_string()),
            success: status == RunStatus::Completed,
            cost_usd: total_cost,
            latency_ms: duration_ms as i64,
            error_class: failed.as_ref().map(|e| classify_error(e).to_string()),
            recovery: recovery.clone(),
            steps: steps_attempted as i64,
            evidence_count: evidence_count as i64,
            ts_unix: 0,
        });
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dream_providers::DemoProvider;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Test workspace that deletes its temp dir on drop. (Phase 3
    /// note: runtime tests used to leave every temp dir behind and
    /// fill the 512 MB /tmp tmpfs until tests failed with "database
    /// or disk is full".)
    struct TestWs(PathBuf);

    impl std::ops::Deref for TestWs {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestWs {
        fn drop(&mut self) {
            if let Some(base) = self.0.parent() {
                let _ = std::fs::remove_dir_all(base);
            }
        }
    }

    fn tmp_runtime(mode: Mode) -> (AgentRuntime, TestWs) {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "dream-runtime-test-{}-{}-{}",
            std::process::id(),
            nanos,
            n
        ));
        let ws = base.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let mut cfg = RuntimeConfig::new(mode, ws.clone(), base.join("data"));
        cfg.policy = cfg
            .policy
            .clone()
            .grant(dream_permissions::Category::FilesystemRead)
            .grant(dream_permissions::Category::FilesystemWrite)
            .grant(dream_permissions::Category::Terminal)
            .grant(dream_permissions::Category::Git)
            .grant(dream_permissions::Category::GitWrite)
            .allow_path(ws.to_string_lossy().as_ref())
            .allow_command("cargo")
            .allow_command("ls")
            .allow_command("echo");
        let providers: Vec<Box<dyn Provider>> = vec![Box::new(DemoProvider)];
        (AgentRuntime::new(cfg, providers).unwrap(), TestWs(ws))
    }

    #[test]
    fn error_classification_table() {
        assert_eq!(classify_error("timed out after 30s"), "timeout");
        assert_eq!(classify_error("denied: not allowed"), "permission");
        assert_eq!(classify_error("file not found"), "not_found");
        assert_eq!(classify_error("rate limit 429"), "provider");
        assert_eq!(classify_error("verification failed"), "verification");
        assert_eq!(classify_error("something weird"), "other");
    }

    #[test]
    fn lab_aggregates_success_cost_latency() {
        let mut lab = EvaluationLab::new();
        assert_eq!(lab.success_rate(), 0.0);
        lab.record(EvaluationRecord {
            task: "a".into(),
            success: true,
            cost_usd: 0.01,
            latency_ms: 100,
            error_class: None,
            recovery: None,
            steps: 3,
            evidence_count: 5,
        });
        lab.record(EvaluationRecord {
            task: "b".into(),
            success: false,
            cost_usd: 0.02,
            latency_ms: 200,
            error_class: Some("timeout".into()),
            recovery: Some("rolled-back".into()),
            steps: 2,
            evidence_count: 1,
        });
        assert!((lab.success_rate() - 0.5).abs() < 1e-9);
        assert!((lab.avg_cost_usd() - 0.015).abs() < 1e-9);
        assert!((lab.avg_latency_ms() - 150.0).abs() < 1e-9);
        assert_eq!(lab.errors_by_class().get("timeout"), Some(&1));
        assert_eq!(lab.recovery_outcomes().get("rolled-back"), Some(&1));
        let report = lab.report();
        assert_eq!(report.runs, 2);
        assert_eq!(report.total_evidence, 6);
    }

    #[tokio::test]
    async fn run_completes_a_file_goal_with_evidence() {
        let (mut rt, ws) = tmp_runtime(Mode::Autonomous);
        let report = rt.run("Create a file with a hello message").await.unwrap();
        assert_eq!(report.status, RunStatus::Completed, "{:?}", report.error);
        assert!(report.evidence_count > 0);
        assert!(ws.join("output.md").exists());
        assert_eq!(rt.lab().success_rate(), 1.0);
    }

    #[tokio::test]
    async fn failed_run_rolls_back_the_workspace() {
        // A goal whose test step fails: the run must fail AND the
        // workspace must be restored to the run-start checkpoint.
        let (mut rt, ws) = tmp_runtime(Mode::Autonomous);
        std::fs::write(ws.join("keep.txt"), "keep me").unwrap();
        // A workspace with a Cargo.toml but a failing test suite.
        std::fs::write(
            ws.join("Cargo.toml"),
            "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(
            ws.join("src/lib.rs"),
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn always_fails() { assert_eq!(1, 2); }\n}\n",
        )
        .unwrap();
        let report = rt
            .run("Create a file with a hello message and run the tests")
            .await
            .unwrap();
        assert_eq!(report.status, RunStatus::Failed, "{:?}", report.error);
        assert!(
            report.error.as_ref().unwrap().contains("rolled back"),
            "{:?}",
            report.error
        );
        // The file the agent created during the run is gone again;
        // the pre-existing file is intact.
        assert!(!ws.join("output.md").exists());
        assert_eq!(
            std::fs::read_to_string(ws.join("keep.txt")).unwrap(),
            "keep me"
        );
        // The lab recorded the recovery.
        assert_eq!(rt.lab().recovery_outcomes().get("rolled-back"), Some(&1));
    }

    #[tokio::test]
    async fn failed_step_skips_its_dependents() {
        let (mut rt, _ws) = tmp_runtime(Mode::Autonomous);
        // "Create a file and run the tests" in a workspace with no
        // test runner: the test step fails, the verify step depends
        // on it and must be skipped, not run.
        let report = rt.run("Create a file and run the tests").await.unwrap();
        assert_eq!(report.status, RunStatus::Failed);
        let skipped: Vec<_> = report.steps.iter().filter(|s| s.skipped).collect();
        assert!(!skipped.is_empty(), "steps: {:?}", report.steps);
        assert!(skipped.iter().any(|s| s.description.contains("Verify")));
    }

    #[tokio::test]
    async fn run_records_session_and_journal() {
        let (mut rt, _ws) = tmp_runtime(Mode::Autonomous);
        let report = rt.run("What is 2+2? Calculate it").await.unwrap();
        assert_eq!(report.status, RunStatus::Completed, "{:?}", report.error);
        // The session is persisted and the journal has events.
        let (events, _) = rt.journal.load().unwrap();
        assert!(!events.is_empty());
        assert!(events.iter().any(|e| e.kind == EventKind::SessionStarted));
    }

    #[tokio::test]
    async fn observe_mode_cannot_complete_a_write_goal() {
        let (mut rt, ws) = tmp_runtime(Mode::Observe);
        let report = rt.run("Create a file with a hello message").await.unwrap();
        // Observe mode denies the write; the run must not claim success.
        assert_ne!(report.status, RunStatus::Completed);
        assert!(!ws.join("output.md").exists());
    }

    #[tokio::test]
    async fn plan_only_does_not_execute() {
        let (rt, ws) = tmp_runtime(Mode::Autonomous);
        let plan = rt.plan_only("Create a file");
        assert!(!plan.steps.is_empty());
        assert!(!ws.join("output.md").exists());
    }

    // ---- Phase 3: Lab proposals ----

    fn eval_row(
        task: &str,
        provider: &str,
        success: bool,
        cost: f64,
        err: Option<&str>,
    ) -> dream_memory::EvaluationRow {
        dream_memory::EvaluationRow {
            session_id: "s".into(),
            task: task.into(),
            provider: Some(provider.into()),
            success,
            cost_usd: cost,
            latency_ms: 100,
            error_class: err.map(|e| e.to_string()),
            recovery: None,
            steps: 2,
            evidence_count: 1,
            ts_unix: 0,
        }
    }

    #[test]
    fn lab_proposes_nothing_without_history() {
        assert!(propose_improvements(&[]).is_empty());
    }

    #[test]
    fn lab_proposes_routing_away_from_a_failing_provider() {
        let rows = vec![
            eval_row("research rust", "openai", false, 0.01, Some("provider")),
            eval_row("research rust", "openai", false, 0.01, Some("provider")),
            eval_row("research rust", "openai", true, 0.01, None),
            eval_row("research rust", "ollama", true, 0.0, None),
            eval_row("research rust", "ollama", true, 0.0, None),
        ];
        let proposals = propose_improvements(&rows);
        assert!(
            proposals.iter().any(|p| matches!(
                &p.change,
                ConfigChange::RouterOverride { provider, .. } if provider == "ollama"
            )),
            "{:?}",
            proposals
        );
        // Proposals are suggestions only — none is applied by generation.
        assert!(proposals
            .iter()
            .all(|p| p.status == ProposalStatus::Proposed));
        assert!(proposals.iter().all(|p| p.version == 1));
    }

    #[test]
    fn lab_proposes_timeout_and_cost_changes_from_evidence() {
        let rows = vec![
            eval_row("run the tests", "demo", false, 0.10, Some("timeout")),
            eval_row("run the tests", "demo", false, 0.10, Some("timeout")),
            eval_row("simple question", "demo", true, 0.10, None),
        ];
        let proposals = propose_improvements(&rows);
        assert!(proposals
            .iter()
            .any(|p| matches!(p.change, ConfigChange::TerminalTimeoutSecs { secs: 120 })));
        assert!(proposals.iter().any(|p| matches!(
            &p.change,
            ConfigChange::RouterOverride { task_type, provider, .. }
                if task_type == "simple" && provider == "groq"
        )));
    }

    #[test]
    fn lab_does_not_propose_when_history_is_good() {
        let rows = vec![
            eval_row("simple question", "groq", true, 0.001, None),
            eval_row("simple question", "groq", true, 0.001, None),
            eval_row("simple question", "groq", true, 0.001, None),
        ];
        assert!(propose_improvements(&rows).is_empty());
    }
}

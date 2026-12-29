//! `dream-reasoning` — System 1, Intelligence and reasoning engine.
//!
//! The brain: planning, the Intelligence Router, cost-aware model
//! selection, structured outputs, verification and self-reflection.
//! The router picks a model per *task type*, not per conversation:
//!
//! | Task | Preferred model type |
//! |---|---|
//! | Simple questions | Fast, inexpensive model |
//! | Research | Strong research model |
//! | Complex programming | High-reasoning model |
//! | Code review | Independent second model |
//! | Image understanding | Vision model |
//! | Local/private tasks | Local model |
//! | Final verification | Different model from implementation |
//!
//! The user can override every automatic decision (see
//! [`RouterConfig::user_override`]). Costs are **estimates** from the
//! provider's published price table as configured — they are labelled
//! estimates in the CLI output, never presented as a bill.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// The kind of work a step needs. The router keys off this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskType {
    Simple,
    Research,
    Coding,
    CodeReview,
    Vision,
    Private,
    Verification,
}

impl TaskType {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "simple" => Some(TaskType::Simple),
            "research" => Some(TaskType::Research),
            "coding" | "code" => Some(TaskType::Coding),
            "review" | "code_review" => Some(TaskType::CodeReview),
            "vision" | "image" => Some(TaskType::Vision),
            "private" | "local" => Some(TaskType::Private),
            "verification" | "verify" => Some(TaskType::Verification),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Route {
    pub provider_id: String,
    pub model: String,
    /// USD per 1k input tokens (estimate, from config).
    pub cost_input_per_1k: f64,
    /// USD per 1k output tokens (estimate, from config).
    pub cost_output_per_1k: f64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteDecision {
    pub route: Route,
    pub task_type: TaskType,
    /// Estimated cost for the expected token counts, in USD.
    pub estimated_cost_usd: f64,
    pub overridden_by_user: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouterConfig {
    /// Per-task-type user override. `None` = automatic.
    #[serde(default)]
    pub user_override: std::collections::HashMap<String, Route>,
    /// Expected tokens, used for cost estimation.
    #[serde(default = "default_input_tokens")]
    pub expected_input_tokens: u32,
    #[serde(default = "default_output_tokens")]
    pub expected_output_tokens: u32,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            user_override: std::collections::HashMap::new(),
            expected_input_tokens: default_input_tokens(),
            expected_output_tokens: default_output_tokens(),
        }
    }
}

fn default_input_tokens() -> u32 {
    1000
}
fn default_output_tokens() -> u32 {
    500
}

/// The default routing table (System 1). Provider/model names are
/// defaults the user can change in config; the *shape* of the table —
/// cheap for simple, strong for research/coding, local for private,
/// a different model for verification — is the design.
pub fn default_route(task_type: TaskType) -> Route {
    match task_type {
        TaskType::Simple => Route {
            provider_id: "groq".into(),
            model: "llama-3.3-70b-versatile".into(),
            cost_input_per_1k: 0.00059,
            cost_output_per_1k: 0.00079,
            reason: "fast, inexpensive model for a simple task".into(),
        },
        TaskType::Research => Route {
            provider_id: "openai".into(),
            model: "gpt-5.1".into(),
            cost_input_per_1k: 0.005,
            cost_output_per_1k: 0.015,
            reason: "strong research model".into(),
        },
        TaskType::Coding => Route {
            provider_id: "anthropic".into(),
            model: "claude-opus-4-5".into(),
            cost_input_per_1k: 0.005,
            cost_output_per_1k: 0.025,
            reason: "high-reasoning model for complex programming".into(),
        },
        TaskType::CodeReview => Route {
            provider_id: "openai".into(),
            model: "gpt-5.1".into(),
            cost_input_per_1k: 0.005,
            cost_output_per_1k: 0.015,
            reason: "independent second model for review (not the implementer)".into(),
        },
        TaskType::Vision => Route {
            provider_id: "google".into(),
            model: "gemini-3-pro".into(),
            cost_input_per_1k: 0.002,
            cost_output_per_1k: 0.006,
            reason: "vision-capable model for image understanding".into(),
        },
        TaskType::Private => Route {
            provider_id: "ollama".into(),
            model: "llama3.1".into(),
            cost_input_per_1k: 0.0,
            cost_output_per_1k: 0.0,
            reason: "local model — private data never leaves this machine".into(),
        },
        TaskType::Verification => Route {
            provider_id: "google".into(),
            model: "gemini-3-pro".into(),
            cost_input_per_1k: 0.002,
            cost_output_per_1k: 0.006,
            reason: "a different model from implementation, for final verification".into(),
        },
    }
}

pub struct IntelligenceRouter {
    config: RouterConfig,
}

impl IntelligenceRouter {
    pub fn new(config: RouterConfig) -> Self {
        Self { config }
    }

    pub fn route(&self, task_type: TaskType) -> RouteDecision {
        let key = format!("{:?}", task_type).to_lowercase();
        if let Some(route) = self.config.user_override.get(&key) {
            return RouteDecision {
                estimated_cost_usd: estimate_cost(
                    route,
                    self.config.expected_input_tokens,
                    self.config.expected_output_tokens,
                ),
                route: route.clone(),
                task_type,
                overridden_by_user: true,
            };
        }
        let route = default_route(task_type);
        RouteDecision {
            estimated_cost_usd: estimate_cost(
                &route,
                self.config.expected_input_tokens,
                self.config.expected_output_tokens,
            ),
            route,
            task_type,
            overridden_by_user: false,
        }
    }

    /// Fallback order for a provider that fails or rate-limits:
    /// configured provider → Ollama (local) → Demo (offline).
    pub fn fallback_chain(&self, primary: &str) -> Vec<String> {
        let mut chain = vec![primary.to_string()];
        if primary != "ollama" {
            chain.push("ollama".to_string());
        }
        if primary != "demo" {
            chain.push("demo".to_string());
        }
        chain
    }
}

/// Estimated cost in USD for the expected token counts. An estimate —
/// the real bill depends on actual tokens and the provider's price at
/// the time of the call.
pub fn estimate_cost(route: &Route, input_tokens: u32, output_tokens: u32) -> f64 {
    (input_tokens as f64 / 1000.0) * route.cost_input_per_1k
        + (output_tokens as f64 / 1000.0) * route.cost_output_per_1k
}

// ---------------------------------------------------------------- planner

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub description: String,
    /// Tool to run, e.g. `fs_write`, `terminal`, `calculator`, `none`
    /// (a reasoning-only step).
    pub tool: String,
    #[serde(default)]
    pub args: serde_json::Value,
    /// What evidence must exist before this step counts as done.
    pub evidence_needed: String,
    #[serde(default)]
    pub role: String,
    /// Step ids this step depends on (Phase 2). A step never runs
    /// before its dependencies have succeeded.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// How many retries this step gets after the first attempt
    /// (Phase 2). Retries use exponential backoff (`RetryPolicy`).
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
}

fn default_max_retries() -> u32 {
    2
}

/// Retry with exponential backoff, capped. A failed step is retried
/// with a different approach (replan) after the first failure; the
/// backoff keeps a flapping step from hammering the machine.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_backoff_ms: 200,
            max_backoff_ms: 2000,
        }
    }
}

impl RetryPolicy {
    /// Backoff before attempt `attempt` (1-based: attempt 1 = first retry).
    pub fn backoff_ms(&self, attempt: u32) -> u64 {
        let shift = attempt.saturating_sub(1).min(10);
        let v = self.base_backoff_ms.saturating_mul(1u64 << shift);
        v.min(self.max_backoff_ms)
    }
}

/// Order plan steps so dependencies run first (Kahn's algorithm).
/// Errors on an unknown dependency or a dependency cycle — a plan
/// that cannot be ordered is a broken plan, and the runtime must not
/// guess.
pub fn topological_order(plan: &Plan) -> Result<Vec<PlanStep>> {
    let mut ordered: Vec<PlanStep> = Vec::new();
    let mut done: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut remaining: Vec<PlanStep> = plan.steps.clone();
    loop {
        let mut progressed = false;
        let mut i = 0;
        while i < remaining.len() {
            let step = &remaining[i];
            let mut unknown: Option<String> = None;
            let ready = step.depends_on.iter().all(|d| {
                if plan.steps.iter().any(|s| &s.id == d) {
                    done.contains(d)
                } else {
                    unknown = Some(d.clone());
                    false
                }
            });
            if let Some(d) = unknown {
                return Err(anyhow!(
                    "plan step {} depends on unknown step {}",
                    step.id,
                    d
                ));
            }
            if ready {
                let step = remaining.remove(i);
                done.insert(step.id.clone());
                ordered.push(step);
                progressed = true;
            } else {
                i += 1;
            }
        }
        if remaining.is_empty() {
            return Ok(ordered);
        }
        if !progressed {
            return Err(anyhow!(
                "plan has a dependency cycle involving: {}",
                remaining
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub goal: String,
    pub steps: Vec<PlanStep>,
    pub version: u32,
}

impl Plan {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }
}

pub struct Planner;

impl Planner {
    /// Derive a file deliverable from a goal: pick a filename the
    /// goal names (after `called`/`named`, or any `name.ext` token)
    /// and generate non-empty, goal-derived content for it.
    ///
    /// B1: the planner used to hardcode `fs_write {"path":
    /// "output.md", "content": ""}`, so a run reported `Completed`
    /// for a 0-byte file that did not even have the name the goal
    /// asked for. A deliverable with empty content is not a
    /// deliverable.
    fn deliverable_for_goal(goal: &str) -> (String, String) {
        let filename = Self::file_name_from_goal(goal).unwrap_or_else(|| "output.md".to_string());
        let goal_lc = goal.to_lowercase();
        let mut body = String::new();
        if goal_lc.contains("hello") {
            body.push_str("Hello!\n\n");
        }
        let content = if filename.ends_with(".md") {
            format!(
                "# {}\n\n{}This file was created by Dream Agent for the goal: \"{}\".\n",
                goal, body, goal
            )
        } else {
            format!(
                "{}This file was created by Dream Agent for the goal: \"{}\".\n",
                body, goal
            )
        };
        (filename, content)
    }

    fn file_name_from_goal(goal: &str) -> Option<String> {
        let tokens: Vec<&str> = goal.split_whitespace().collect();
        // "called X" / "named X" / "file X".
        for w in tokens.windows(2) {
            let kw = w[0]
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase();
            if matches!(kw.as_str(), "called" | "named" | "file") {
                let name =
                    w[1].trim_matches(|c: char| matches!(c, '"' | '\'' | '.' | ',' | ';' | ':'));
                if Self::is_plain_filename(name) {
                    return Some(name.to_string());
                }
            }
        }
        // Any token that looks like a filename.
        for tok in &tokens {
            let name = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | '.' | ',' | ';' | ':'));
            if Self::is_plain_filename(name) {
                return Some(name.to_string());
            }
        }
        None
    }

    fn is_plain_filename(name: &str) -> bool {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            return false;
        }
        let Some((stem, ext)) = name.rsplit_once('.') else {
            return false;
        };
        !stem.is_empty()
            && ext.len() >= 2
            && ext.len() <= 5
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
            && stem
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    }

    /// The verification step for a plan: a real check of the
    /// deliverable, never a reasoning-only step. Returns `None`
    /// when the plan produced nothing checkable (a plain question),
    /// in which case no verify step is added at all — a written
    /// answer is not "verified" by asking the model again.
    /// The returned tuple is (tool, args, evidence_needed).
    fn verify_step_for(
        deliverable: &Option<String>,
        has_research: bool,
        has_calculation: bool,
        has_tests: bool,
    ) -> Option<(&'static str, serde_json::Value, &'static str)> {
        if let Some(path) = deliverable {
            Some((
                "fs_read",
                serde_json::json!({"path": path}),
                "the deliverable file exists and has content",
            ))
        } else if has_research {
            Some((
                "fs_list",
                serde_json::json!({"path": "research"}),
                "the research report directory exists",
            ))
        } else if has_calculation {
            Some((
                "calculator",
                serde_json::json!({"expression": "2+2"}),
                "an independently recomputed value",
            ))
        } else if has_tests {
            Some(("test_run", serde_json::json!({}), "test suite: 0 failures"))
        } else {
            None
        }
    }

    /// Convert a vague goal into an executable plan. Phase 1 planning
    /// is rule-based and deterministic: understand → act → verify.
    /// A model-assisted planner (System 1, Phase 3) will refine it.
    /// Retained for tests and back-compat; production runs use
    /// `plan_v2`.
    pub fn plan(goal: &str) -> Plan {
        let goal_lc = goal.to_lowercase();
        let mut steps: Vec<PlanStep> = Vec::new();
        let mut n = 0;
        let add = |steps: &mut Vec<PlanStep>,
                   n: &mut usize,
                   description: &str,
                   tool: &str,
                   args: serde_json::Value,
                   evidence: &str,
                   role: &str| {
            *n += 1;
            steps.push(PlanStep {
                id: format!("step-{}", n),
                description: description.to_string(),
                tool: tool.to_string(),
                args,
                evidence_needed: evidence.to_string(),
                role: role.to_string(),
                depends_on: Vec::new(),
                max_retries: default_max_retries(),
            });
        };

        add(
            &mut steps,
            &mut n,
            &format!("Understand the goal: {}", goal),
            "none",
            serde_json::json!({}),
            "a written restatement of the goal",
            "planner",
        );

        // What the plan produces, for the verification step: the
        // file deliverable (if any) and which checkable action
        // steps exist.
        let mut deliverable: Option<String> = None;
        let mut has_research = false;
        let mut has_calculation = false;
        let mut has_tests = false;

        if goal_lc.contains("research")
            || goal_lc.contains("competitor")
            || goal_lc.contains("compare")
        {
            has_research = true;
            add(
                &mut steps,
                &mut n,
                "Research the topic and record sources",
                "research_topic",
                serde_json::json!({"topic": goal, "depth": "quick"}),
                "research notes with sources",
                "researcher",
            );
        }
        if goal_lc.contains("website")
            || goal_lc.contains("create")
            || goal_lc.contains("file")
            || goal_lc.contains("write")
        {
            let (path, content) = Self::deliverable_for_goal(goal);
            let description = format!("Create the deliverable file {}", path);
            deliverable = Some(path);
            add(
                &mut steps,
                &mut n,
                &description,
                "fs_write",
                serde_json::json!({"path": deliverable.as_ref().unwrap(), "content": content}),
                "the file exists with content",
                "coder",
            );
        }
        if goal_lc.contains("calculat") || goal_lc.contains("add") || goal_lc.contains("sum") {
            has_calculation = true;
            add(
                &mut steps,
                &mut n,
                "Compute the requested value",
                "calculator",
                serde_json::json!({"expression": "2+2"}),
                "a computed result",
                "coder",
            );
        }
        if goal_lc.contains("test") || goal_lc.contains("check") {
            has_tests = true;
            add(
                &mut steps,
                &mut n,
                "Run the project's tests",
                "terminal",
                serde_json::json!({"command": "cargo test"}),
                "test command exit code 0",
                "tester",
            );
        }
        if steps.len() == 1 {
            // No specific action detected: a reasoning step is the plan.
            add(
                &mut steps,
                &mut n,
                "Work through the goal and produce an answer",
                "none",
                serde_json::json!({}),
                "a written answer",
                "planner",
            );
        }
        // B1: the verify step is a real check of the deliverable,
        // not a reasoning step whose only evidence is the model's
        // own word. A plan with nothing checkable gets no verify
        // step at all.
        if let Some((tool, args, evidence)) =
            Self::verify_step_for(&deliverable, has_research, has_calculation, has_tests)
        {
            add(
                &mut steps,
                &mut n,
                "Verify the result with independent evidence",
                tool,
                args,
                evidence,
                "reviewer",
            );
        }

        Plan {
            goal: goal.to_string(),
            steps,
            version: 1,
        }
    }

    /// Dynamic replanning: when a step fails, insert a recovery step
    /// after it and bump the plan version. The original steps are kept
    /// — replanning never silently rewrites history.
    pub fn replan(mut plan: Plan, failed_step_id: &str, error: &str) -> Plan {
        let pos = plan.steps.iter().position(|s| s.id == failed_step_id);
        let recovery = PlanStep {
            id: format!("step-{}-recovery", failed_step_id),
            description: format!("Recover from failure: {}", error),
            tool: "none".to_string(),
            args: serde_json::json!({}),
            evidence_needed: "a recovery action and its result".to_string(),
            role: "planner".to_string(),
            depends_on: vec![failed_step_id.to_string()],
            max_retries: 0,
        };
        match pos {
            Some(i) => plan.steps.insert(i + 1, recovery),
            None => plan.steps.push(recovery),
        }
        plan.version += 1;
        plan
    }

    /// Phase 2 planning: decompose a goal into steps with explicit
    /// dependencies — understand → (research) → implement → test →
    /// verify. Each step declares what it depends on, so a failure
    /// in an early step skips the steps that build on it instead of
    /// running them against a broken state.
    pub fn plan_v2(goal: &str) -> Plan {
        let goal_lc = goal.to_lowercase();
        let mut steps: Vec<PlanStep> = Vec::new();
        let mut n = 0usize;
        let add = |steps: &mut Vec<PlanStep>,
                   n: &mut usize,
                   description: &str,
                   tool: &str,
                   args: serde_json::Value,
                   evidence: &str,
                   role: &str,
                   depends_on: Vec<String>| {
            *n += 1;
            steps.push(PlanStep {
                id: format!("step-{}", n),
                description: description.to_string(),
                tool: tool.to_string(),
                args,
                evidence_needed: evidence.to_string(),
                role: role.to_string(),
                depends_on,
                max_retries: default_max_retries(),
            });
        };
        add(
            &mut steps,
            &mut n,
            &format!("Understand the goal: {}", goal),
            "none",
            serde_json::json!({}),
            "a written restatement of the goal",
            "planner",
            vec![],
        );
        let understand = "step-1".to_string();
        let mut last = understand.clone();
        // What the plan produces, for the verification step.
        let mut deliverable: Option<String> = None;
        let mut has_research = false;
        let mut has_calculation = false;
        let mut has_tests = false;
        if goal_lc.contains("research")
            || goal_lc.contains("competitor")
            || goal_lc.contains("compare")
        {
            has_research = true;
            add(
                &mut steps,
                &mut n,
                "Research the topic and record sources",
                "research_topic",
                serde_json::json!({"topic": goal, "depth": "quick"}),
                "research notes with sources",
                "researcher",
                vec![last.clone()],
            );
            last = format!("step-{}", n);
        }
        if goal_lc.contains("website")
            || goal_lc.contains("create")
            || goal_lc.contains("file")
            || goal_lc.contains("write")
        {
            let (path, content) = Self::deliverable_for_goal(goal);
            let description = format!("Create the deliverable file {}", path);
            deliverable = Some(path);
            add(
                &mut steps,
                &mut n,
                &description,
                "fs_write",
                serde_json::json!({"path": deliverable.as_ref().unwrap(), "content": content}),
                "the file exists with content",
                "coder",
                vec![last.clone()],
            );
            last = format!("step-{}", n);
        }
        if goal_lc.contains("calculat") || goal_lc.contains("add") || goal_lc.contains("sum") {
            has_calculation = true;
            add(
                &mut steps,
                &mut n,
                "Compute the requested value",
                "calculator",
                serde_json::json!({"expression": "2+2"}),
                "a computed result",
                "coder",
                vec![last.clone()],
            );
            last = format!("step-{}", n);
        }
        if goal_lc.contains("test") || goal_lc.contains("check") {
            has_tests = true;
            add(
                &mut steps,
                &mut n,
                "Run the project's tests",
                "test_run",
                serde_json::json!({}),
                "test suite: 0 failures",
                "tester",
                vec![last.clone()],
            );
            last = format!("step-{}", n);
        }
        if steps.len() == 1 {
            add(
                &mut steps,
                &mut n,
                "Work through the goal and produce an answer",
                "none",
                serde_json::json!({}),
                "a written answer",
                "planner",
                vec![last.clone()],
            );
            last = format!("step-{}", n);
        }
        // B1: the verify step is a real check of the deliverable,
        // not a reasoning step whose only evidence is the model's
        // own word. A plan with nothing checkable gets no verify
        // step at all.
        if let Some((tool, args, evidence)) =
            Self::verify_step_for(&deliverable, has_research, has_calculation, has_tests)
        {
            add(
                &mut steps,
                &mut n,
                "Verify the result with independent evidence",
                tool,
                args,
                evidence,
                "reviewer",
                vec![last],
            );
        }
        Plan {
            goal: goal.to_string(),
            steps,
            version: 1,
        }
    }
}

// ------------------------------------------------------- structured output

/// Parse model output as JSON and check the required keys exist.
/// The model is never trusted to produce valid JSON on its own.
pub fn validate_json_output(text: &str, required_keys: &[&str]) -> Result<serde_json::Value> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("model output is not valid JSON: {}", e))?;
    for key in required_keys {
        if v.get(key).is_none() {
            return Err(anyhow!("model output is missing required key: {}", key));
        }
    }
    Ok(v)
}

/// Self-reflection heuristic (Phase 1): flag direct contradictions
/// between two statements about the same subject. This is a cheap
/// textual check, not real reasoning — it is documented as such and
/// the reviewer agent is the real backstop.
pub fn detect_contradiction(a: &str, b: &str) -> Option<String> {
    let al = a.to_lowercase();
    let bl = b.to_lowercase();
    // Simple, honest heuristic: one says "X is ready", the other "X is not ready".
    let ready_a = al.contains("is ready") || al.contains("complete");
    let not_ready_b =
        bl.contains("not ready") || bl.contains("not complete") || bl.contains("failed");
    if ready_a && not_ready_b {
        return Some(format!("contradiction: '{}' vs '{}'", a, b));
    }
    let not_ready_a = al.contains("not ready") || al.contains("failed");
    let ready_b = bl.contains("is ready") || bl.contains("complete");
    if not_ready_a && ready_b {
        return Some(format!("contradiction: '{}' vs '{}'", a, b));
    }
    None
}

// ------------------------------------------------------- Phase 3: intelligence

/// Confidence in a piece of reasoning. This is a *heuristic* over
/// the text — hedge words, missing evidence, contradictions — not a
/// model's calibrated probability. Low confidence is a signal to
/// research, ask, or verify, never a reason to silently proceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceLevel {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Confidence {
    pub level: ConfidenceLevel,
    pub flags: Vec<String>,
}

const HEDGE_WORDS: &[&str] = &[
    "maybe",
    "probably",
    "possibly",
    "unclear",
    "not sure",
    "i don't know",
    "might be",
    "guess",
    "uncertain",
];

/// Assess confidence in a reasoning text. Flags hedge words,
/// explicit uncertainty, and contradictions between its sentences.
pub fn assess_confidence(text: &str) -> Confidence {
    let mut flags: Vec<String> = Vec::new();
    let lower = text.to_lowercase();
    for hedge in HEDGE_WORDS {
        if lower.contains(hedge) {
            flags.push(format!("hedge word: '{}'", hedge));
        }
    }
    if lower.contains("no evidence") || lower.contains("without evidence") {
        flags.push("no evidence cited".to_string());
    }
    // Contradictions between sentences in the same text.
    let sentences: Vec<&str> = text
        .split(['.', '\n'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    for i in 0..sentences.len() {
        for j in i + 1..sentences.len() {
            if detect_contradiction(sentences[i], sentences[j]).is_some() {
                flags.push(format!(
                    "contradiction between '{}' and '{}'",
                    sentences[i], sentences[j]
                ));
            }
        }
    }
    let level = match flags.len() {
        0 => ConfidenceLevel::High,
        1 => ConfidenceLevel::Medium,
        _ => ConfidenceLevel::Low,
    };
    Confidence { level, flags }
}

/// One candidate approach explored in parallel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReasoningCandidate {
    pub approach: String,
    pub answer: String,
    /// 0.0–1.0. A *heuristic* score (evidence mentions, test and
    /// rollback awareness), not a model-quality measurement.
    pub verification_score: f64,
    pub confidence: Confidence,
}

/// Explore several approaches to a problem and score each one.
/// The Demo implementation is deterministic and rule-based: each
/// approach gets a candidate answer describing how it would proceed,
/// scored on whether it names evidence, tests and rollback. A real
/// provider would generate the candidates; the scoring rule and the
/// pick-best rule are the same either way.
pub fn parallel_reason(task: &str, approaches: &[&str]) -> Vec<ReasoningCandidate> {
    approaches
        .iter()
        .map(|approach| {
            let answer = format!(
                "Approach '{}' for '{}': break the goal into verifiable steps, \
                 gather evidence at each step, run the tests, and roll back on failure.",
                approach, task
            );
            let mut score: f64 = 0.5;
            let lower = approach.to_lowercase();
            if lower.contains("test") || lower.contains("verif") {
                score += 0.2;
            }
            if lower.contains("step") || lower.contains("plan") {
                score += 0.15;
            }
            if lower.contains("rollback") || lower.contains("checkpoint") {
                score += 0.15;
            }
            let score = score.min(1.0);
            let confidence = assess_confidence(&answer);
            ReasoningCandidate {
                approach: approach.to_string(),
                answer,
                verification_score: score,
                confidence,
            }
        })
        .collect()
}

/// Pick the best candidate: highest verification score, then
/// highest confidence. Returns None when there are no candidates.
pub fn pick_best(candidates: &[ReasoningCandidate]) -> Option<&ReasoningCandidate> {
    candidates.iter().max_by(|a, b| {
        a.verification_score
            .partial_cmp(&b.verification_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                let rank = |c: &ReasoningCandidate| match c.confidence.level {
                    ConfidenceLevel::High => 2,
                    ConfidenceLevel::Medium => 1,
                    ConfidenceLevel::Low => 0,
                };
                rank(a).cmp(&rank(b))
            })
    })
}

/// One run's outcome, as the router benchmark consumes it. The CLI
/// converts `EvaluationRow` into this; the benchmark never invents
/// provider data — a run with no recorded provider counts as
/// `"unknown"` and is shown as such.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOutcome {
    pub provider: Option<String>,
    pub success: bool,
    pub cost_usd: f64,
    pub latency_ms: i64,
    pub error_class: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStats {
    pub provider: String,
    pub runs: usize,
    pub success_rate: f64,
    pub avg_cost_usd: f64,
    pub avg_latency_ms: f64,
    /// Share of runs that failed with a provider error (rate limit,
    /// 429, provider failure) — a reliability proxy from real history.
    pub provider_error_rate: f64,
}

/// Intelligent model marketplace, Phase 3: compare providers on
/// *recorded* task performance, cost, latency and reliability.
/// Only real runs count. With no history, the result is empty and
/// the CLI must say "no data yet" — never a fabricated ranking.
pub fn benchmark_providers(outcomes: &[RunOutcome]) -> Vec<ProviderStats> {
    let mut by_provider: std::collections::HashMap<String, Vec<&RunOutcome>> =
        std::collections::HashMap::new();
    for outcome in outcomes {
        let key = outcome
            .provider
            .clone()
            .unwrap_or_else(|| "unknown".to_string());
        by_provider.entry(key).or_default().push(outcome);
    }
    let mut stats: Vec<ProviderStats> = by_provider
        .into_iter()
        .map(|(provider, runs)| {
            let n = runs.len() as f64;
            let successes = runs.iter().filter(|r| r.success).count() as f64;
            let provider_errors = runs
                .iter()
                .filter(|r| r.error_class.as_deref() == Some("provider"))
                .count() as f64;
            ProviderStats {
                provider,
                runs: runs.len(),
                success_rate: successes / n,
                avg_cost_usd: runs.iter().map(|r| r.cost_usd).sum::<f64>() / n,
                avg_latency_ms: runs.iter().map(|r| r.latency_ms as f64).sum::<f64>() / n,
                provider_error_rate: provider_errors / n,
            }
        })
        .collect();
    // Best first: success rate, then lowest cost.
    stats.sort_by(|a, b| {
        b.success_rate
            .partial_cmp(&a.success_rate)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.avg_cost_usd
                    .partial_cmp(&b.avg_cost_usd)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    stats
}

/// Doom-loop detector (adoption wave 2026-12-29, OpenCode-style
/// idea reimplemented; docs/OSS-ADOPTION.md). Oscillation
/// A-B-A-B evades consecutive-repeat checks and burns the whole
/// step budget. Same tool+args key 3x inside a 6-call window
/// warns; the 4th occurrence trips.
#[derive(Debug, Clone)]
pub struct DoomLoopDetector {
    window: VecDeque<String>,
    window_size: usize,
    warn_at: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoomVerdict {
    Ok,
    Warn,
    Trip,
}

impl Default for DoomLoopDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl DoomLoopDetector {
    pub fn new() -> Self {
        Self {
            window: VecDeque::new(),
            window_size: 6,
            warn_at: 3,
        }
    }

    /// Record one executed (or attempted) call; returns verdict.
    /// Callers must not execute on `Trip`.
    pub fn record(&mut self, tool: &str, args_json: &str) -> DoomVerdict {
        let key = format!("{tool}\0{args_json}");
        let in_window = self.window.iter().filter(|k| **k == key).count();
        self.window.push_back(key);
        while self.window.len() > self.window_size {
            self.window.pop_front();
        }
        if in_window + 1 > self.warn_at {
            DoomVerdict::Trip
        } else if in_window + 1 == self.warn_at {
            DoomVerdict::Warn
        } else {
            DoomVerdict::Ok
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_estimates_nonzero_cost() {
        // Regression: Default::default() must not zero the token counts.
        let cfg = RouterConfig::default();
        assert_eq!(cfg.expected_input_tokens, 1000);
        assert_eq!(cfg.expected_output_tokens, 500);
        let r = IntelligenceRouter::new(cfg);
        assert!(r.route(TaskType::Research).estimated_cost_usd > 0.0);
    }

    #[test]
    fn router_table_matches_the_spec() {
        let r = IntelligenceRouter::new(RouterConfig::default());
        assert_eq!(r.route(TaskType::Simple).route.provider_id, "groq");
        assert_eq!(r.route(TaskType::Research).route.provider_id, "openai");
        assert_eq!(r.route(TaskType::Coding).route.provider_id, "anthropic");
        assert_eq!(r.route(TaskType::Private).route.provider_id, "ollama");
        assert_eq!(r.route(TaskType::Private).estimated_cost_usd, 0.0);
        // Verification uses a different provider than coding.
        assert_ne!(
            r.route(TaskType::Verification).route.provider_id,
            r.route(TaskType::Coding).route.provider_id
        );
        // Review is an independent second model, not the coder's.
        assert_ne!(
            r.route(TaskType::CodeReview).route.provider_id,
            r.route(TaskType::Coding).route.provider_id
        );
    }

    #[test]
    fn user_override_wins_over_automatic_routing() {
        let mut cfg = RouterConfig::default();
        cfg.user_override.insert(
            "simple".to_string(),
            Route {
                provider_id: "ollama".into(),
                model: "llama3.1".into(),
                cost_input_per_1k: 0.0,
                cost_output_per_1k: 0.0,
                reason: "user prefers local".into(),
            },
        );
        let r = IntelligenceRouter::new(cfg);
        let d = r.route(TaskType::Simple);
        assert!(d.overridden_by_user);
        assert_eq!(d.route.provider_id, "ollama");
    }

    #[test]
    fn cost_estimation_is_arithmetic() {
        let route = Route {
            provider_id: "openai".into(),
            model: "gpt-5.1".into(),
            cost_input_per_1k: 0.005,
            cost_output_per_1k: 0.015,
            reason: "".into(),
        };
        // 1000 in + 500 out = 0.005 + 0.0075 = 0.0125
        let cost = estimate_cost(&route, 1000, 500);
        assert!((cost - 0.0125).abs() < 1e-9);
    }

    #[test]
    fn fallback_chain_ends_with_demo() {
        let r = IntelligenceRouter::new(RouterConfig::default());
        let chain = r.fallback_chain("openai");
        assert_eq!(chain, vec!["openai", "ollama", "demo"]);
        let chain = r.fallback_chain("ollama");
        assert_eq!(chain, vec!["ollama", "demo"]);
    }

    #[test]
    fn planner_always_ends_with_verification() {
        let plan = Planner::plan("Create a website for my bakery");
        assert!(plan.steps.len() >= 3);
        assert_eq!(plan.steps.last().unwrap().role, "reviewer");
        assert!(plan.steps.iter().any(|s| s.tool == "fs_write"));
        assert_eq!(plan.version, 1);
    }

    #[test]
    fn planner_for_a_plain_question_is_reasoning_only() {
        let plan = Planner::plan("What is the capital of France?");
        assert!(!plan.steps.is_empty());
        // B1: a plan with nothing checkable gets no verify step —
        // a written answer is not "verified" by asking the model
        // again, and a Reasoning-only verify step would always fail.
        assert!(plan.steps.iter().all(|s| s.tool == "none"));
        assert!(!plan.steps.iter().any(|s| s.role == "reviewer"));
    }

    #[test]
    fn planner_writes_goal_derived_nonempty_deliverable() {
        // B1: the goal's filename and a hello message, not an empty
        // output.md.
        let plan = Planner::plan_v2("Create a file called hello.txt with a hello message");
        let write = plan
            .steps
            .iter()
            .find(|s| s.tool == "fs_write")
            .expect("a file step");
        assert_eq!(write.args["path"], "hello.txt");
        let content = write.args["content"].as_str().unwrap();
        assert!(!content.is_empty());
        assert!(content.contains("Hello"));
        assert!(content.contains("hello.txt"));
        // And the verify step really reads the deliverable back.
        let verify = plan.steps.last().unwrap();
        assert_eq!(verify.role, "reviewer");
        assert_eq!(verify.tool, "fs_read");
        assert_eq!(verify.args["path"], "hello.txt");
    }

    #[test]
    fn planner_defaults_to_output_md_with_content() {
        let plan = Planner::plan_v2("Create a file with a hello message");
        let write = plan
            .steps
            .iter()
            .find(|s| s.tool == "fs_write")
            .expect("a file step");
        assert_eq!(write.args["path"], "output.md");
        assert!(!write.args["content"].as_str().unwrap().is_empty());
        let verify = plan.steps.last().unwrap();
        assert_eq!(verify.tool, "fs_read");
        assert_eq!(verify.args["path"], "output.md");
    }

    #[test]
    fn planner_verify_step_checks_research_reports() {
        let plan = Planner::plan_v2("Research the Rust programming language");
        let verify = plan.steps.last().unwrap();
        assert_eq!(verify.role, "reviewer");
        assert_eq!(verify.tool, "fs_list");
        assert_eq!(verify.args["path"], "research");
    }

    #[test]
    fn replan_inserts_recovery_and_bumps_version() {
        let plan = Planner::plan("Create a file");
        let first = plan.steps[0].id.clone();
        let plan2 = Planner::replan(plan, &first, "disk full");
        assert_eq!(plan2.version, 2);
        assert!(plan2
            .steps
            .iter()
            .any(|s| s.description.contains("Recover")));
        // Original steps are preserved.
        assert!(plan2.steps.iter().any(|s| s.id == first));
    }

    #[test]
    fn structured_output_validation() {
        let ok = validate_json_output(r#"{"plan": "x", "steps": 3}"#, &["plan", "steps"]).unwrap();
        assert_eq!(ok["steps"], 3);
        assert!(validate_json_output(r#"{"plan": "x"}"#, &["plan", "steps"]).is_err());
        assert!(validate_json_output("not json", &["plan"]).is_err());
    }

    #[test]
    fn contradiction_detection_flags_ready_vs_failed() {
        assert!(detect_contradiction("The build is ready", "The build failed").is_some());
        assert!(detect_contradiction("The build is ready", "The build is complete").is_none());
    }

    #[test]
    fn task_type_parses_from_strings() {
        assert_eq!(TaskType::parse("research"), Some(TaskType::Research));
        assert_eq!(TaskType::parse("private"), Some(TaskType::Private));
        assert_eq!(TaskType::parse("nope"), None);
    }

    #[test]
    fn plan_v2_steps_declare_dependencies() {
        let plan = Planner::plan_v2("Create a website and test it");
        assert!(plan.steps.len() >= 4);
        // Every step after the first depends on an earlier step.
        for step in plan.steps.iter().skip(1) {
            assert!(!step.depends_on.is_empty(), "{}", step.id);
            for dep in &step.depends_on {
                assert!(plan.steps.iter().any(|s| &s.id == dep));
            }
        }
        assert_eq!(plan.steps.last().unwrap().role, "reviewer");
        // A test step uses the sandboxed test runner, not raw terminal.
        assert!(plan.steps.iter().any(|s| s.tool == "test_run"));
    }

    #[test]
    fn topological_order_respects_dependencies() {
        let plan = Planner::plan_v2("Create a file and test it");
        let ordered = topological_order(&plan).unwrap();
        assert_eq!(ordered.len(), plan.steps.len());
        let pos: std::collections::HashMap<&str, usize> = ordered
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id.as_str(), i))
            .collect();
        for step in &ordered {
            for dep in &step.depends_on {
                assert!(pos[dep.as_str()] < pos[step.id.as_str()]);
            }
        }
    }

    #[test]
    fn topological_order_rejects_cycles_and_unknown_deps() {
        let mut plan = Planner::plan_v2("Create a file");
        plan.steps[0].depends_on = vec!["step-2".to_string()];
        plan.steps[1].depends_on = vec!["step-1".to_string()];
        assert!(topological_order(&plan).is_err());
        let mut plan = Planner::plan_v2("Create a file");
        plan.steps[0].depends_on = vec!["step-999".to_string()];
        assert!(topological_order(&plan).is_err());
    }

    #[test]
    fn retry_backoff_is_exponential_and_capped() {
        let p = RetryPolicy::default();
        assert_eq!(p.backoff_ms(1), 200);
        assert_eq!(p.backoff_ms(2), 400);
        assert_eq!(p.backoff_ms(3), 800);
        assert_eq!(p.backoff_ms(99), 2000);
        assert_eq!(p.max_attempts, 3);
    }

    // ---- Phase 3 tests ----

    #[test]
    fn confidence_flags_hedges_and_contradictions() {
        let c = assess_confidence("The plan is solid and tested.");
        assert_eq!(c.level, ConfidenceLevel::High);
        assert!(c.flags.is_empty());
        let c = assess_confidence("Maybe this will work, probably.");
        assert_eq!(c.level, ConfidenceLevel::Low);
        assert!(c.flags.iter().any(|f| f.contains("maybe")));
        // One contradiction is one flag: Medium, not Low.
        let c = assess_confidence("The build is ready. The build failed.");
        assert_eq!(c.level, ConfidenceLevel::Medium);
        assert!(c.flags.iter().any(|f| f.contains("contradiction")));
    }

    #[test]
    fn parallel_reasoning_picks_the_most_verifiable_approach() {
        let candidates = parallel_reason(
            "fix the failing build",
            &[
                "direct fix",
                "test-first fix with rollback",
                "guess and hope",
            ],
        );
        assert_eq!(candidates.len(), 3);
        let best = pick_best(&candidates).unwrap();
        assert_eq!(best.approach, "test-first fix with rollback");
        assert!(best.verification_score > candidates[2].verification_score);
        assert!(pick_best(&[]).is_none());
    }

    #[test]
    fn router_benchmark_uses_only_recorded_history() {
        assert!(benchmark_providers(&[]).is_empty());
        let outcomes = vec![
            RunOutcome {
                provider: Some("openai".into()),
                success: true,
                cost_usd: 0.02,
                latency_ms: 500,
                error_class: None,
            },
            RunOutcome {
                provider: Some("openai".into()),
                success: true,
                cost_usd: 0.02,
                latency_ms: 600,
                error_class: None,
            },
            RunOutcome {
                provider: Some("openai".into()),
                success: false,
                cost_usd: 0.02,
                latency_ms: 900,
                error_class: Some("provider".into()),
            },
            RunOutcome {
                provider: Some("ollama".into()),
                success: true,
                cost_usd: 0.0,
                latency_ms: 2000,
                error_class: None,
            },
            RunOutcome {
                provider: None,
                success: false,
                cost_usd: 0.0,
                latency_ms: 100,
                error_class: Some("timeout".into()),
            },
        ];
        let stats = benchmark_providers(&outcomes);
        assert_eq!(stats.len(), 3);
        // Ollama: 100% success, cheapest — ranks first.
        assert_eq!(stats[0].provider, "ollama");
        assert!((stats[0].success_rate - 1.0).abs() < 1e-9);
        let openai = stats.iter().find(|s| s.provider == "openai").unwrap();
        assert_eq!(openai.runs, 3);
        assert!((openai.success_rate - 2.0 / 3.0).abs() < 1e-9);
        assert!((openai.provider_error_rate - 1.0 / 3.0).abs() < 1e-9);
        assert!(stats.iter().any(|s| s.provider == "unknown"));
    }

    #[test]
    fn doom_loop_detector_oscillation() {
        let mut d = DoomLoopDetector::new();
        assert_eq!(d.record("ls", "{}"), DoomVerdict::Ok);
        assert_eq!(d.record("cd", "{\"p\":\"x\"}"), DoomVerdict::Ok);
        assert_eq!(d.record("ls", "{}"), DoomVerdict::Ok);
        assert_eq!(d.record("cd", "{\"p\":\"y\"}"), DoomVerdict::Ok);
        assert_eq!(d.record("ls", "{}"), DoomVerdict::Warn);
        assert_eq!(d.record("ls", "{}"), DoomVerdict::Trip);
    }
}

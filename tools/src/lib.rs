//! `dream-tools` — Layer 5, Execution: the tool registry.
//!
//! Every tool is registered here with a name, description, permission
//! category and handler. [`ToolRegistry::execute`] is the single entry
//! point: it checks the permission engine **first**, and only then
//! dispatches. No tool can bypass the engine.
//!
//! Phase 1 tools (all local, all allowlisted):
//! `fs_read`, `fs_write`, `fs_list`, `fs_search`, `terminal`,
//! `git_status`, `git_log`, `git_diff`, `calculator`, `web_fetch`.
//! Phase 4 added the browser and computer-control tools
//! (`browser_*`, `computer_*`, `verify_page`) in
//! `tools/browser/` (`dream-browser`) and `tools/computer/`
//! (`dream-computer`). Chromium click/type remain STUBs there —
//! they fail honestly instead of pretending to work.

use anyhow::{anyhow, Result};
use dream_permissions::{Category, Decision, PermissionEngine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command as TokioCommand;

/// Evidence that a step actually happened. Proof-of-completion
/// (differentiator 3) requires evidence, not a model's word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Evidence {
    FileExists {
        path: String,
    },
    FileCreated {
        path: String,
    },
    CommandExit {
        command: String,
        code: i32,
    },
    HttpStatus {
        url: String,
        status: u16,
    },
    TestPassed {
        name: String,
    },
    /// A written model response. Evidence for a *reasoning-only* step
    /// (tool `none`) — never for an action step. The Reviewer only
    /// accepts it when the step's tool is `none`.
    Reasoning {
        summary: String,
    },
    /// A computed value from the calculator (expression + result).
    Computed {
        expression: String,
        value: f64,
    },
    /// A test suite ran to completion: passed/failed counts parsed
    /// from its output. Strong evidence only when `failed == 0`.
    TestSuite {
        passed: u32,
        failed: u32,
    },
    /// A checkpoint was created (id) — evidence a rollback point exists.
    CheckpointCreated {
        id: String,
    },
    /// A checkpoint was restored (id) — evidence the workspace was
    /// rolled back.
    CheckpointRestored {
        id: String,
    },
    /// A screenshot was taken (path) — evidence of what the screen
    /// or a page actually looked like.
    Screenshot {
        path: String,
    },
    /// A browser tab reached a URL with a title — evidence a page
    /// actually loaded.
    BrowserState {
        url: String,
        title: Option<String>,
    },
    /// A window was focused — evidence of computer control.
    WindowFocused {
        title: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub success: bool,
    pub output: String,
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    /// True when the engine said `NeedsApproval` and the tool was not run.
    #[serde(default)]
    pub needs_approval: bool,
    /// The category that needs approval, when `needs_approval` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<Category>,
    /// For hard-boundary approvals: the exact action string the user
    /// must approve (e.g. `git_push`), so the runtime can record an
    /// explicit one-shot approval instead of a category grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_action: Option<String>,
}

impl ToolResult {
    pub fn ok(output: impl Into<String>, evidence: Vec<Evidence>) -> Self {
        Self {
            success: true,
            output: output.into(),
            evidence,
            needs_approval: false,
            category: None,
            approval_action: None,
        }
    }
    pub fn fail(output: impl Into<String>) -> Self {
        Self {
            success: false,
            output: output.into(),
            evidence: vec![],
            needs_approval: false,
            category: None,
            approval_action: None,
        }
    }
    pub fn denied(reason: impl Into<String>) -> Self {
        Self {
            success: false,
            output: format!("denied: {}", reason.into()),
            evidence: vec![],
            needs_approval: false,
            category: None,
            approval_action: None,
        }
    }
    pub fn approval_needed(reason: impl Into<String>, category: Category) -> Self {
        Self {
            success: false,
            output: format!("approval needed: {}", reason.into()),
            evidence: vec![],
            needs_approval: true,
            category: Some(category),
            approval_action: None,
        }
    }
    /// Approval for a hard-boundary action: the runtime records an
    /// explicit one-shot approval for `action` (not a category grant).
    pub fn approval_needed_action(
        reason: impl Into<String>,
        category: Category,
        action: &str,
    ) -> Self {
        Self {
            success: false,
            output: format!("approval needed: {}", reason.into()),
            evidence: vec![],
            needs_approval: true,
            category: Some(category),
            approval_action: Some(action.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub category: Category,
}

pub struct ToolContext {
    /// Workspace root. All filesystem tools are confined to it.
    pub workspace_root: PathBuf,
    /// Terminal timeout in seconds.
    pub terminal_timeout_secs: u64,
    /// Where checkpoints live (data dir). `None` = checkpoint-taking
    /// tools (fs_delete, git_commit) skip the pre-change checkpoint.
    pub checkpoint_dir: Option<PathBuf>,
    /// JSONL file the terminal tool appends every command to
    /// (command + exit code + timestamp). `None` = no history file.
    pub history_path: Option<PathBuf>,
    /// Data directory for browser/computer state: session files,
    /// action history and screenshots. `None` = browser/computer
    /// tools keep state in memory only for this process.
    pub data_dir: Option<PathBuf>,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self {
            workspace_root: PathBuf::from("."),
            terminal_timeout_secs: 30,
            checkpoint_dir: None,
            history_path: None,
            data_dir: None,
        }
    }
}

pub struct ToolRegistry;

impl ToolRegistry {
    pub fn specs() -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "fs_read",
                description: "Read a file inside the workspace",
                category: Category::FilesystemRead,
            },
            ToolSpec {
                name: "fs_write",
                description: "Create or overwrite a file inside the workspace",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "fs_list",
                description: "List files in a workspace folder",
                category: Category::FilesystemRead,
            },
            ToolSpec {
                name: "fs_search",
                description: "Search file names and contents inside the workspace",
                category: Category::FilesystemRead,
            },
            ToolSpec {
                name: "fs_append",
                description: "Append content to a file inside the workspace",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "fs_move",
                description: "Move/rename a file or folder inside the workspace",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "fs_copy",
                description: "Copy a file or folder inside the workspace",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "fs_delete",
                description:
                    "Delete a file: checkpoint first, then move to trash (restorable, never silent)",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "fs_restore",
                description: "Restore a file from the trash by name",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "fs_compare",
                description: "Compare two files line by line and report differences",
                category: Category::FilesystemRead,
            },
            ToolSpec {
                name: "fs_zip_extract",
                description: "Extract a ZIP into the workspace (path-traversal safe)",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "fs_backup",
                description: "Copy a file into .dream-agent/backups with a timestamp",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "terminal",
                description: "Run an allowlisted terminal command (no shell)",
                category: Category::Terminal,
            },
            ToolSpec {
                name: "sandbox_exec",
                description:
                    "Run a command inside the OS sandbox (no network, workspace-only writes)",
                category: Category::Terminal,
            },
            ToolSpec {
                name: "git_status",
                description: "git status (read-only)",
                category: Category::Git,
            },
            ToolSpec {
                name: "git_log",
                description: "git log (read-only)",
                category: Category::Git,
            },
            ToolSpec {
                name: "git_diff",
                description: "git diff --stat (read-only)",
                category: Category::Git,
            },
            ToolSpec {
                name: "git_branch",
                description: "List, create or switch git branches",
                category: Category::GitWrite,
            },
            ToolSpec {
                name: "git_commit",
                description: "Stage and commit with a generated message (checkpoint first)",
                category: Category::GitWrite,
            },
            ToolSpec {
                name: "git_push",
                description: "Push to the remote — explicit approval required (publishing)",
                // Spec stays Git (non-mutating) so the call reaches
                // the handler, where the Category::Publish explicit
                // approval gate runs in every mode. The Publish gate
                // — not this category — is the boundary.
                category: Category::Git,
            },
            ToolSpec {
                name: "git_pull",
                description: "Pull from the remote — explicit approval required",
                // Same as git_push: the handler's Publish gate is the
                // boundary; this category only routes the engine check.
                category: Category::Git,
            },
            ToolSpec {
                name: "git_pr",
                description: "Create a pull request with `gh` (fails clearly when gh is missing)",
                // Same as git_push: the handler's Publish gate is the
                // boundary; this category only routes the engine check.
                category: Category::Git,
            },
            ToolSpec {
                name: "git_conflicts",
                description: "List merge conflicts — reported, never auto-resolved",
                category: Category::Git,
            },
            ToolSpec {
                name: "test_generate",
                description: "Generate a test-file skeleton for a function (Rust/Python/JS)",
                category: Category::FilesystemWrite,
            },
            ToolSpec {
                name: "test_run",
                description:
                    "Run the project's test suite (cargo test / npm test / pytest, sandboxed)",
                category: Category::Terminal,
            },
            ToolSpec {
                name: "test_regression",
                description: "Run the test suite and compare pass/fail counts with a baseline",
                category: Category::Terminal,
            },
            ToolSpec {
                name: "calculator",
                description: "Evaluate an arithmetic expression (real parser, not eval)",
                category: Category::FilesystemRead,
            },
            ToolSpec {
                name: "web_fetch",
                description: "Fetch a URL from an allowlisted domain (off by default)",
                category: Category::Network,
            },
            ToolSpec {
                name: "research_topic",
                description: "Research a topic with several engines and write a sourced report (verified vs assumption)",
                category: Category::Network,
            },
            ToolSpec {
                name: "browser_open",
                description: "Open a URL in a browser tab (Chromium when installed, else HTTP-DOM)",
                category: Category::Browser,
            },
            ToolSpec {
                name: "browser_click",
                description: "Click a link or submit button (HTTP-DOM driver; STUB on Chromium — needs CDP)",
                category: Category::Browser,
            },
            ToolSpec {
                name: "browser_type",
                description: "Type text into a form field (HTTP-DOM driver; STUB on Chromium — needs CDP)",
                category: Category::Browser,
            },
            ToolSpec {
                name: "browser_shot",
                description: "Screenshot the current tab (needs Chromium installed)",
                category: Category::Browser,
            },
            ToolSpec {
                name: "browser_test",
                description: "Test a website: page loads, title present, expected elements present",
                category: Category::Browser,
            },
            ToolSpec {
                name: "browser_tabs",
                description: "List open browser tabs",
                category: Category::Browser,
            },
            ToolSpec {
                name: "browser_login",
                description: "Log in: fill username/password fields from named env vars and submit (values never logged)",
                category: Category::Browser,
            },
            ToolSpec {
                name: "computer_list_windows",
                description: "List windows (wmctrl when a display exists; honest error when headless)",
                category: Category::ComputerControl,
            },
            ToolSpec {
                name: "computer_focus",
                description: "Focus a window by id or title",
                category: Category::ComputerControl,
            },
            ToolSpec {
                name: "computer_launch",
                description: "Launch an allowlisted app (sensitive apps always refused)",
                category: Category::ComputerControl,
            },
            ToolSpec {
                name: "computer_shot",
                description: "Capture the screen and describe it (needs scrot/import; OCR needs tesseract)",
                category: Category::ComputerControl,
            },
            ToolSpec {
                name: "computer_clipboard",
                description: "Read or write the clipboard (needs xclip/xsel)",
                category: Category::ComputerControl,
            },
            ToolSpec {
                name: "verify_page",
                description: "Verify a local HTML page renders: title, expected elements, screenshot when possible",
                category: Category::Browser,
            },
        ]
    }

    pub fn spec(name: &str) -> Option<ToolSpec> {
        Self::specs().into_iter().find(|s| s.name == name)
    }

    /// The single entry point. Permission check first, dispatch second.
    pub async fn execute(
        name: &str,
        args: &Value,
        ctx: &ToolContext,
        permissions: &mut PermissionEngine,
    ) -> ToolResult {
        let Some(spec) = Self::spec(name) else {
            return ToolResult::fail(format!("unknown tool: {}", name));
        };
        let action = format!(
            "{}:{}",
            name,
            args.to_string().chars().take(120).collect::<String>()
        );
        match permissions.check(spec.category, &action) {
            Decision::Deny => {
                return ToolResult::denied(format!(
                    "{:?} is not allowed in the current mode/policy",
                    spec.category
                ))
            }
            Decision::NeedsApproval => {
                return ToolResult::approval_needed(
                    format!("{:?} requires approval in supervised mode", spec.category),
                    spec.category,
                )
            }
            Decision::Allow => {}
        }
        // research_topic also writes a report file: Network approval
        // alone must not grant that write.
        if name == "research_topic" {
            match permissions.check(Category::FilesystemWrite, &action) {
                Decision::Allow => {}
                Decision::NeedsApproval => {
                    return ToolResult::approval_needed(
                        "FilesystemWrite requires approval in supervised mode (research report)"
                            .to_string(),
                        Category::FilesystemWrite,
                    )
                }
                Decision::Deny => {
                    return ToolResult::denied(
                        "FilesystemWrite is not allowed in the current mode/policy".to_string(),
                    )
                }
            }
        }
        match name {
            "fs_read" => Self::fs_read(args, ctx),
            "fs_write" => Self::fs_write(args, ctx),
            "fs_append" => Self::fs_append(args, ctx),
            "fs_move" => Self::fs_move(args, ctx),
            "fs_copy" => Self::fs_copy(args, ctx),
            "fs_delete" => Self::fs_delete(args, ctx),
            "fs_restore" => Self::fs_restore(args, ctx),
            "fs_compare" => Self::fs_compare(args, ctx),
            "fs_zip_extract" => Self::fs_zip_extract(args, ctx),
            "fs_backup" => Self::fs_backup(args, ctx),
            "fs_list" => Self::fs_list(args, ctx),
            "fs_search" => Self::fs_search(args, ctx),
            "terminal" => Self::terminal(args, ctx, permissions).await,
            "sandbox_exec" => Self::sandbox_exec(args, ctx, permissions).await,
            "git_status" => Self::git(args, ctx, &["status", "--short"]).await,
            "git_log" => Self::git(args, ctx, &["log", "--oneline", "-20"]).await,
            "git_diff" => Self::git(args, ctx, &["diff", "--stat"]).await,
            "git_branch" => Self::git_branch(args, ctx).await,
            "git_commit" => Self::git_commit(args, ctx).await,
            "git_push" => Self::git_push_pull(args, ctx, permissions, true).await,
            "git_pull" => Self::git_push_pull(args, ctx, permissions, false).await,
            "git_pr" => Self::git_pr(args, ctx, permissions).await,
            "git_conflicts" => {
                Self::git(args, ctx, &["diff", "--name-only", "--diff-filter=U"]).await
            }
            "test_generate" => Self::test_generate(args, ctx),
            "test_run" => Self::test_run(args, ctx).await,
            "test_regression" => Self::test_regression(args, ctx).await,
            "calculator" => Self::calculator(args),
            "web_fetch" => Self::web_fetch(args, permissions).await,
            "research_topic" => Self::research_topic(args, ctx).await,
            "browser_open" => Self::browser_open(args, ctx),
            "browser_click" => Self::browser_click(args, ctx),
            "browser_type" => Self::browser_type(args, ctx),
            "browser_shot" => Self::browser_shot(args, ctx),
            "browser_test" => Self::browser_test(args, ctx),
            "browser_tabs" => Self::browser_tabs(args, ctx),
            "browser_login" => Self::browser_login(args, ctx),
            "computer_list_windows" => Self::computer_list_windows(args, ctx),
            "computer_focus" => Self::computer_focus(args, ctx),
            "computer_launch" => Self::computer_launch(args, ctx),
            "computer_shot" => Self::computer_shot(args, ctx),
            "computer_clipboard" => Self::computer_clipboard(args, ctx),
            "verify_page" => Self::verify_page(args, ctx),
            _ => ToolResult::fail(format!("tool not implemented: {}", name)),
        }
    }

    /// Where browser/computer artefacts live: screenshots, session
    /// files, action history.
    fn shots_dir(ctx: &ToolContext) -> PathBuf {
        match &ctx.data_dir {
            Some(d) => d.join("shots"),
            None => ctx.workspace_root.join(".dream-agent").join("shots"),
        }
    }

    fn browser_session_path(ctx: &ToolContext) -> Option<PathBuf> {
        ctx.data_dir
            .as_ref()
            .map(|d| d.join("browser").join("session.json"))
    }

    /// Persist the process-wide browser session (URLs + titles) and
    /// its action history, when a data dir is configured.
    fn persist_browser(ctx: &ToolContext) {
        if let Some(path) = Self::browser_session_path(ctx) {
            let session = dream_browser::global_session();
            let session = session.lock().expect("browser session lock");
            let _ = session.save(&path);
            let _ = session.save_history(
                &path
                    .parent()
                    .map(|p| p.join("history.jsonl"))
                    .unwrap_or_else(|| PathBuf::from("browser-history.jsonl")),
            );
        }
    }

    fn browser_open(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(url) = args.get("url").and_then(|v| v.as_str()) else {
            return ToolResult::fail("browser_open requires {\"url\": \"...\"}");
        };
        let mut session = dream_browser::global_session()
            .lock()
            .expect("browser session lock");
        // file:// is allowed only for workspace-confined local pages.
        let opened = if let Some(path) = url.strip_prefix("file://") {
            match Self::resolve(ctx, path) {
                Ok(p) => {
                    let root = ctx
                        .workspace_root
                        .canonicalize()
                        .unwrap_or_else(|_| ctx.workspace_root.clone());
                    session.open_local_file(&p, &root).cloned()
                }
                Err(e) => Err(anyhow::anyhow!(e.to_string())),
            }
        } else {
            session.open(url).cloned()
        };
        match opened {
            Ok(tab) => {
                let out = format!(
                    "opened {} (driver: {}, title: {:?})",
                    url,
                    tab.driver.as_str(),
                    tab.title
                );
                let evidence = vec![Evidence::BrowserState {
                    url: url.to_string(),
                    title: tab.title.clone(),
                }];
                drop(session);
                Self::persist_browser(ctx);
                ToolResult::ok(out, evidence)
            }
            Err(e) => ToolResult::fail(format!("browser_open failed: {}", e)),
        }
    }

    /// Click with one recovery: if the first attempt fails, re-fetch
    /// the current tab with the *other* driver and try once more.
    /// A STUB failure on Chromium is the usual case this recovers.
    fn browser_click(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(selector) = args.get("selector").and_then(|v| v.as_str()) else {
            return ToolResult::fail("browser_click requires {\"selector\": \"...\"}");
        };
        let mut session = dream_browser::global_session()
            .lock()
            .expect("browser session lock");
        match session.click(selector) {
            Ok(out) => {
                drop(session);
                Self::persist_browser(ctx);
                ToolResult::ok(out, vec![])
            }
            Err(first_err) => {
                let other = session.current_tab().map(|t| match t.driver {
                    dream_browser::DriverKind::Chromium => dream_browser::DriverKind::HttpDom,
                    dream_browser::DriverKind::HttpDom => dream_browser::DriverKind::Chromium,
                });
                let recovered = match other {
                    Some(dream_browser::DriverKind::Chromium)
                        if dream_browser::detect_chromium().is_none() =>
                    {
                        None
                    }
                    Some(other_driver) => match session.refetch_with(other_driver) {
                        Ok(()) => session.click(selector).ok(),
                        Err(_) => None,
                    },
                    None => None,
                };
                match recovered {
                    Some(out) => {
                        drop(session);
                        Self::persist_browser(ctx);
                        ToolResult::ok(
                            format!("{} (recovered by switching driver after: {})", out, first_err),
                            vec![],
                        )
                    }
                    None => ToolResult::fail(format!(
                        "browser_click failed: {} (recovery with the other driver also failed or was unavailable)",
                        first_err
                    )),
                }
            }
        }
    }

    fn browser_type(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(selector), Some(text)) = (
            args.get("selector").and_then(|v| v.as_str()),
            args.get("text").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail(
                "browser_type requires {\"selector\": \"...\", \"text\": \"...\"}",
            );
        };
        let mut session = dream_browser::global_session()
            .lock()
            .expect("browser session lock");
        match session.type_text(selector, text) {
            Ok(out) => {
                drop(session);
                Self::persist_browser(ctx);
                ToolResult::ok(out, vec![])
            }
            Err(e) => ToolResult::fail(format!("browser_type failed: {}", e)),
        }
    }

    fn browser_shot(args: &Value, ctx: &ToolContext) -> ToolResult {
        let out = match args.get("out").and_then(|v| v.as_str()) {
            // A caller-supplied output path is confined to the
            // workspace like every other file write; only the
            // default data-dir path may live outside it.
            Some(p) => match Self::resolve(ctx, p) {
                Ok(path) => path,
                Err(e) => return ToolResult::fail(e.to_string()),
            },
            None => Self::shots_dir(ctx).join(format!(
                "browser-{}.png",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            )),
        };
        let mut session = dream_browser::global_session()
            .lock()
            .expect("browser session lock");
        match session.screenshot(&out) {
            Ok(path) => ToolResult::ok(
                format!("screenshot saved to {}", path.display()),
                vec![Evidence::Screenshot {
                    path: path.display().to_string(),
                }],
            ),
            Err(e) => ToolResult::fail(format!("browser_shot failed: {}", e)),
        }
    }

    fn browser_test(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(url) = args.get("url").and_then(|v| v.as_str()) else {
            return ToolResult::fail("browser_test requires {\"url\": \"...\"}");
        };
        let expects: Vec<String> = args
            .get("expects")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let mut session = dream_browser::global_session()
            .lock()
            .expect("browser session lock");
        let tested = if let Some(path) = url.strip_prefix("file://") {
            match Self::resolve(ctx, path) {
                Ok(p) => {
                    let root = ctx
                        .workspace_root
                        .canonicalize()
                        .unwrap_or_else(|_| ctx.workspace_root.clone());
                    session.test_local_file(&p, &root, &expects)
                }
                Err(e) => Err(anyhow::anyhow!(e.to_string())),
            }
        } else {
            session.test_url(url, &expects)
        };
        match tested {
            Ok(test) => {
                let ok = test.passed;
                let summary = test.summary();
                drop(session);
                Self::persist_browser(ctx);
                if ok {
                    ToolResult::ok(summary, vec![])
                } else {
                    ToolResult::fail(summary)
                }
            }
            Err(e) => ToolResult::fail(format!("browser_test failed: {}", e)),
        }
    }

    fn browser_login(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(url), Some(user_field), Some(pass_field), Some(user_env), Some(pass_env)) = (
            args.get("url").and_then(|v| v.as_str()),
            args.get("user_field").and_then(|v| v.as_str()),
            args.get("pass_field").and_then(|v| v.as_str()),
            args.get("user_env").and_then(|v| v.as_str()),
            args.get("pass_env").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail(
                "browser_login requires {\"url\", \"user_field\", \"pass_field\", \"user_env\", \"pass_env\"}",
            );
        };
        let mut session = dream_browser::global_session()
            .lock()
            .expect("browser session lock");
        match session.login(url, user_field, pass_field, user_env, pass_env) {
            Ok(out) => {
                drop(session);
                Self::persist_browser(ctx);
                ToolResult::ok(out, vec![])
            }
            Err(e) => ToolResult::fail(format!("browser_login failed: {}", e)),
        }
    }

    fn browser_tabs(_args: &Value, _ctx: &ToolContext) -> ToolResult {
        let session = dream_browser::global_session()
            .lock()
            .expect("browser session lock");
        if session.tabs.is_empty() {
            return ToolResult::ok("no tabs open".to_string(), vec![]);
        }
        let mut out = String::new();
        for (i, tab) in session.tabs.iter().enumerate() {
            out.push_str(&format!(
                "{} {}{} — {} (driver: {}, title: {:?})\n",
                if i == session.current { "*" } else { " " },
                tab.id,
                if i == session.current {
                    " (current)"
                } else {
                    ""
                },
                tab.url,
                tab.driver.as_str(),
                tab.title
            ));
        }
        ToolResult::ok(out.trim_end().to_string(), vec![])
    }

    fn computer_list_windows(_args: &Value, _ctx: &ToolContext) -> ToolResult {
        let computer = dream_computer::global_computer()
            .lock()
            .expect("computer lock");
        match computer.list_windows() {
            Ok(wins) => {
                if wins.is_empty() {
                    return ToolResult::ok("no windows found".to_string(), vec![]);
                }
                let mut out = String::new();
                for w in wins {
                    out.push_str(&format!("{} — {} [{}]\n", w.id, w.title, w.app));
                }
                ToolResult::ok(out.trim_end().to_string(), vec![])
            }
            Err(e) => ToolResult::fail(format!("computer_list_windows failed: {}", e)),
        }
    }

    fn computer_focus(args: &Value, _ctx: &ToolContext) -> ToolResult {
        let Some(window) = args.get("window").and_then(|v| v.as_str()) else {
            return ToolResult::fail("computer_focus requires {\"window\": \"<id or title>\"}");
        };
        let mut computer = dream_computer::global_computer()
            .lock()
            .expect("computer lock");
        match computer.focus_window(window) {
            Ok(win) => ToolResult::ok(
                format!("focused window '{}' [{}]", win.title, win.id),
                vec![Evidence::WindowFocused {
                    title: win.title.clone(),
                }],
            ),
            Err(e) => ToolResult::fail(format!("computer_focus failed: {}", e)),
        }
    }

    fn computer_launch(args: &Value, _ctx: &ToolContext) -> ToolResult {
        let Some(app) = args.get("app").and_then(|v| v.as_str()) else {
            return ToolResult::fail("computer_launch requires {\"app\": \"...\"}");
        };
        let mut computer = dream_computer::global_computer()
            .lock()
            .expect("computer lock");
        match computer.launch(app) {
            Ok(out) => ToolResult::ok(out, vec![]),
            Err(e) => ToolResult::fail(format!("computer_launch failed: {}", e)),
        }
    }

    fn computer_shot(args: &Value, ctx: &ToolContext) -> ToolResult {
        let out = match args.get("out").and_then(|v| v.as_str()) {
            // A caller-supplied output path is confined to the
            // workspace like every other file write; only the
            // default data-dir path may live outside it.
            Some(p) => match Self::resolve(ctx, p) {
                Ok(path) => path,
                Err(e) => return ToolResult::fail(e.to_string()),
            },
            None => Self::shots_dir(ctx).join(format!(
                "screen-{}.png",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0)
            )),
        };
        let computer = dream_computer::global_computer()
            .lock()
            .expect("computer lock");
        match computer.screenshot(&out) {
            Ok(path) => match dream_computer::describe_image(&path) {
                Ok(desc) => ToolResult::ok(
                    format!("screenshot saved to {}\n{}", path.display(), desc.summary()),
                    vec![Evidence::Screenshot {
                        path: path.display().to_string(),
                    }],
                ),
                Err(e) => ToolResult::fail(format!("screenshot saved but describe failed: {}", e)),
            },
            Err(e) => ToolResult::fail(format!("computer_shot failed: {}", e)),
        }
    }

    fn computer_clipboard(args: &Value, _ctx: &ToolContext) -> ToolResult {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("read");
        match action {
            "read" => {
                let computer = dream_computer::global_computer()
                    .lock()
                    .expect("computer lock");
                match computer.clipboard_read() {
                    Ok(text) => ToolResult::ok(text, vec![]),
                    Err(e) => ToolResult::fail(format!("clipboard read failed: {}", e)),
                }
            }
            "write" => {
                let Some(text) = args.get("text").and_then(|v| v.as_str()) else {
                    return ToolResult::fail(
                        "computer_clipboard write requires {\"text\": \"...\"}",
                    );
                };
                let mut computer = dream_computer::global_computer()
                    .lock()
                    .expect("computer lock");
                match computer.clipboard_write(text) {
                    Ok(out) => ToolResult::ok(out, vec![]),
                    Err(e) => ToolResult::fail(format!("clipboard write failed: {}", e)),
                }
            }
            other => ToolResult::fail(format!(
                "computer_clipboard action must be 'read' or 'write', not '{}'",
                other
            )),
        }
    }

    fn verify_page(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return ToolResult::fail("verify_page requires {\"path\": \"...\"}");
        };
        let expects: Vec<String> = args
            .get("expects")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        match dream_browser::verify_local_page(
            &ctx.workspace_root,
            path,
            &expects,
            &Self::shots_dir(ctx),
        ) {
            Ok(report) => {
                let summary = report.summary();
                let evidence = report
                    .screenshot
                    .as_ref()
                    .map(|p| {
                        vec![Evidence::Screenshot {
                            path: p.display().to_string(),
                        }]
                    })
                    .unwrap_or_default();
                if report.passed {
                    ToolResult::ok(summary, evidence)
                } else {
                    ToolResult::fail(summary)
                }
            }
            Err(e) => ToolResult::fail(format!("verify_page failed: {}", e)),
        }
    }

    fn resolve(ctx: &ToolContext, rel: &str) -> Result<PathBuf> {
        let root = ctx
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_root.clone());
        let candidate = root.join(rel);
        // Reject absolute paths escaping the workspace and `..` escapes.
        let normalised = normalize(&candidate);
        if !normalised.starts_with(&root) {
            return Err(anyhow!("path escapes the workspace: {}", rel));
        }
        // Phase 8 fix (security audit): lexical normalisation alone
        // does not stop a *symlink* inside the workspace pointing
        // outside it (`link -> /etc/passwd`, then `fs_read link`).
        // Resolve the longest existing prefix through the filesystem
        // and re-check the real path against the real root.
        Self::resolve_symlinks(&root, &normalised)
    }

    /// Canonicalise the longest existing prefix of `path` and
    /// re-attach the (not yet existing) remainder, then require the
    /// result to stay under `root`. A symlink component that points
    /// outside the workspace makes this fail.
    fn resolve_symlinks(root: &Path, path: &Path) -> Result<PathBuf> {
        // Nothing on disk under a not-yet-existing root can be a
        // symlink, so there is nothing to resolve; the lexical check
        // in `resolve` already ran.
        if !root.exists() {
            return Ok(path.to_path_buf());
        }
        // Walk the path component by component from the (already
        // canonical) root. Whenever a component is a symlink,
        // resolve it through the filesystem and re-check the real
        // target. A dangling symlink is refused outright: writing
        // through it would create a file at its (outside) target.
        let rel = path.strip_prefix(root).unwrap_or(path);
        let mut resolved = root.to_path_buf();
        for comp in rel.components() {
            resolved.push(comp.as_os_str());
            let is_link = std::fs::symlink_metadata(&resolved)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_link {
                match resolved.canonicalize() {
                    Ok(canon) => {
                        if canon == *root || canon.starts_with(root) {
                            resolved = canon;
                        } else {
                            return Err(anyhow!(
                                "path escapes the workspace via a symlink: {}",
                                path.display()
                            ));
                        }
                    }
                    Err(_) => {
                        return Err(anyhow!(
                            "path goes through a dangling symlink: {}",
                            path.display()
                        ));
                    }
                }
            }
        }
        Ok(normalize(&resolved))
    }

    /// Read a regular file with a hard size cap (huge files must not
    /// OOM the agent; FIFOs/devices must not block it forever).
    fn read_capped(path: &Path, cap: u64) -> std::io::Result<String> {
        use std::io::Read as _;
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        if meta.len() > cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "file is larger than the {} MiB read limit",
                    cap / 1024 / 1024
                ),
            ));
        }
        let mut buf = Vec::new();
        std::fs::File::open(path)?
            .take(cap + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "file grew past the read limit",
            ));
        }
        String::from_utf8(buf).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "file is not valid UTF-8")
        })
    }

    fn is_workspace_root(ctx: &ToolContext, path: &Path) -> bool {
        let root = ctx
            .workspace_root
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_root.clone());
        path.canonicalize().map(|c| c == root).unwrap_or(false)
    }

    fn unique_stamp() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{}-{}", nanos, std::process::id())
    }

    fn fs_read(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return ToolResult::fail("fs_read requires {\"path\": \"...\"}");
        };
        match Self::resolve(ctx, path) {
            Ok(p) => match Self::read_capped(&p, 4 * 1024 * 1024) {
                Ok(content) => ToolResult::ok(
                    content,
                    vec![Evidence::FileExists {
                        path: path.to_string(),
                    }],
                ),
                Err(e) => ToolResult::fail(format!("read failed: {}", e)),
            },
            Err(e) => ToolResult::fail(e.to_string()),
        }
    }

    fn fs_write(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(path), Some(content)) = (
            args.get("path").and_then(|v| v.as_str()),
            args.get("content").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail("fs_write requires {\"path\": \"...\", \"content\": \"...\"}");
        };
        match Self::resolve(ctx, path) {
            Ok(p) => {
                if let Some(parent) = p.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        return ToolResult::fail(format!("mkdir failed: {}", e));
                    }
                }
                match std::fs::write(&p, content) {
                    Ok(()) => {
                        // B1: an empty write is not a deliverable. A
                        // 0-byte file must never count as proof that
                        // work was done, so it carries no FileCreated
                        // evidence and the Reviewer rejects the step.
                        if content.is_empty() {
                            ToolResult::ok(
                                format!(
                                    "wrote 0 bytes to {} (empty file — no creation evidence)",
                                    path
                                ),
                                vec![],
                            )
                        } else {
                            ToolResult::ok(
                                format!("wrote {} bytes to {}", content.len(), path),
                                vec![Evidence::FileCreated {
                                    path: path.to_string(),
                                }],
                            )
                        }
                    }
                    Err(e) => ToolResult::fail(format!("write failed: {}", e)),
                }
            }
            Err(e) => ToolResult::fail(e.to_string()),
        }
    }

    /// Take a checkpoint before a destructive change, when a
    /// checkpoint directory is configured. Best-effort: a failure
    /// here fails the operation rather than proceeding unprotected.
    fn checkpoint_before_change(ctx: &ToolContext, label: &str) -> Result<String, String> {
        let Some(dir) = &ctx.checkpoint_dir else {
            return Ok(String::new());
        };
        let data_dir = dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let store =
            dream_checkpoints::CheckpointStore::new(&data_dir).map_err(|e| e.to_string())?;
        let ckpt = store
            .create(&ctx.workspace_root, label, None)
            .map_err(|e| e.to_string())?;
        Ok(ckpt.id)
    }

    fn trash_dir(ctx: &ToolContext) -> PathBuf {
        ctx.workspace_root.join(".dream-agent").join("trash")
    }

    fn fs_append(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(path), Some(content)) = (
            args.get("path").and_then(|v| v.as_str()),
            args.get("content").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail(
                "fs_append requires {\"path\": \"...\", \"content\": \"...\"}",
            );
        };
        match Self::resolve(ctx, path) {
            Ok(p) => {
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                // Append in place: read+rewrite destroyed existing
                // non-UTF8 content (unwrap_or_default) and raced.
                use std::io::Write as _;
                let appended = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&p)
                    .and_then(|mut f| f.write_all(content.as_bytes()));
                match appended {
                    Ok(()) => ToolResult::ok(
                        format!("appended {} bytes to {}", content.len(), path),
                        vec![Evidence::FileExists {
                            path: path.to_string(),
                        }],
                    ),
                    Err(e) => ToolResult::fail(format!("append failed: {}", e)),
                }
            }
            Err(e) => ToolResult::fail(e.to_string()),
        }
    }

    fn copy_dir_recursive(src: &Path, dest: &Path) -> std::io::Result<()> {
        let root = src.canonicalize().unwrap_or_else(|_| src.to_path_buf());
        Self::copy_dir_recursive_rooted(src, dest, &root)
    }

    /// Copy a directory tree, never following a symlink out of the
    /// source tree (M4). A symlink whose target escapes the source
    /// root is skipped, not copied — copying it would read outside
    /// files into the workspace, a checkpoint, or the trash.
    /// Symlinked directories are skipped even when they point
    /// inside, so a link to an ancestor cannot loop the walk.
    fn copy_dir_recursive_rooted(src: &Path, dest: &Path, root: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dest)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let path = entry.path();
            let d = dest.join(entry.file_name());
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                match path.canonicalize() {
                    Ok(target) if target.starts_with(root) && target.is_file() => {
                        std::fs::copy(&target, &d)?;
                    }
                    // Escaping, dangling, or directory symlink: skip.
                    _ => continue,
                }
            } else if meta.is_dir() {
                Self::copy_dir_recursive_rooted(&path, &d, root)?;
            } else {
                std::fs::copy(&path, &d)?;
            }
        }
        Ok(())
    }

    fn fs_move(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(from), Some(to)) = (
            args.get("from").and_then(|v| v.as_str()),
            args.get("to").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail("fs_move requires {\"from\": \"...\", \"to\": \"...\"}");
        };
        match (Self::resolve(ctx, from), Self::resolve(ctx, to)) {
            (Ok(src), Ok(dst)) => {
                if !src.exists() {
                    return ToolResult::fail(format!("no such file: {}", from));
                }
                if Self::is_workspace_root(ctx, &src) {
                    return ToolResult::fail("refusing to move the workspace root itself");
                }
                if src.canonicalize().ok().as_deref() == dst.canonicalize().ok().as_deref()
                    && dst.exists()
                {
                    return ToolResult::fail("source and destination are the same path");
                }
                if src.is_dir() && dst.starts_with(&src) {
                    return ToolResult::fail("cannot move a directory into itself");
                }
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                match std::fs::rename(&src, &dst) {
                    Ok(()) => ToolResult::ok(
                        format!("moved {} -> {}", from, to),
                        vec![Evidence::FileExists {
                            path: to.to_string(),
                        }],
                    ),
                    Err(e) => ToolResult::fail(format!("move failed: {}", e)),
                }
            }
            (Err(e), _) | (_, Err(e)) => ToolResult::fail(e.to_string()),
        }
    }

    fn fs_copy(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(from), Some(to)) = (
            args.get("from").and_then(|v| v.as_str()),
            args.get("to").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail("fs_copy requires {\"from\": \"...\", \"to\": \"...\"}");
        };
        match (Self::resolve(ctx, from), Self::resolve(ctx, to)) {
            (Ok(src), Ok(dst)) => {
                if !src.exists() {
                    return ToolResult::fail(format!("no such file: {}", from));
                }
                if Self::is_workspace_root(ctx, &src) {
                    return ToolResult::fail("refusing to copy the workspace root itself");
                }
                // Copying a file onto itself truncates it; copying a
                // directory into itself recurses until the disk fills.
                if dst.exists()
                    && src.canonicalize().ok().as_deref() == dst.canonicalize().ok().as_deref()
                {
                    return ToolResult::fail("source and destination are the same path");
                }
                if src.is_dir() && dst.starts_with(&src) {
                    return ToolResult::fail("cannot copy a directory into itself");
                }
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let r = if src.is_dir() {
                    Self::copy_dir_recursive(&src, &dst)
                } else {
                    std::fs::copy(&src, &dst).map(|_| ())
                };
                match r {
                    Ok(()) => ToolResult::ok(
                        format!("copied {} -> {}", from, to),
                        vec![Evidence::FileExists {
                            path: to.to_string(),
                        }],
                    ),
                    Err(e) => ToolResult::fail(format!("copy failed: {}", e)),
                }
            }
            (Err(e), _) | (_, Err(e)) => ToolResult::fail(e.to_string()),
        }
    }

    /// Delete = checkpoint first, then move to trash. Nothing is
    /// ever unlinked silently; the output says where it went and how
    /// to get it back (`fs_restore`).
    fn fs_delete(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return ToolResult::fail("fs_delete requires {\"path\": \"...\"}");
        };
        let Ok(src) = Self::resolve(ctx, path) else {
            return ToolResult::fail(format!("path escapes the workspace: {}", path));
        };
        if !src.exists() {
            return ToolResult::fail(format!("no such file: {}", path));
        }
        if Self::is_workspace_root(ctx, &src) {
            return ToolResult::fail("refusing to delete the workspace root itself");
        }
        let ckpt = match Self::checkpoint_before_change(ctx, &format!("before deleting {}", path)) {
            Ok(id) => id,
            Err(e) => {
                return ToolResult::fail(format!("refusing to delete without a checkpoint: {}", e))
            }
        };
        let trash = Self::trash_dir(ctx);
        if let Err(e) = std::fs::create_dir_all(&trash) {
            return ToolResult::fail(format!("cannot create trash dir: {}", e));
        }
        // Unique name: second-resolution stamps let two same-named
        // files deleted in one second overwrite each other in trash.
        let mut name = format!(
            "{}-{}",
            Self::unique_stamp(),
            src.file_name().unwrap_or_default().to_string_lossy()
        );
        let mut dest = trash.join(&name);
        let mut n = 0;
        while dest.exists() {
            n += 1;
            name = format!("{}-{}", name, n);
            dest = trash.join(&name);
        }
        let moved = if src.is_dir() {
            Self::copy_dir_recursive(&src, &dest).and_then(|_| std::fs::remove_dir_all(&src))
        } else {
            std::fs::rename(&src, &dest)
        };
        match moved {
            Ok(()) => ToolResult::ok(
                format!(
                    "deleted {} -> trash as {} (checkpoint {}; restore with fs_restore {{\"name\": \"{}\"}})",
                    path, name, ckpt, name
                ),
                vec![Evidence::CheckpointCreated { id: ckpt }],
            ),
            Err(e) => ToolResult::fail(format!("delete failed: {}", e)),
        }
    }

    fn fs_restore(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(name), Some(to)) = (
            args.get("name").and_then(|v| v.as_str()),
            args.get("to").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail("fs_restore requires {\"name\": \"...\", \"to\": \"...\"}");
        };
        // The trash name must be a bare file name — no `..` escapes.
        if name.is_empty()
            || name == "."
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
        {
            return ToolResult::fail("trash name must be a bare file name");
        }
        let src = Self::trash_dir(ctx).join(name);
        // A symlink planted in the trash must not let restore read
        // (and copy in) files from outside the workspace.
        if std::fs::symlink_metadata(&src)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return ToolResult::fail("trash entry is a symlink; refusing to restore it");
        }
        if !src.exists() {
            return ToolResult::fail(format!("nothing in trash named {}", name));
        }
        match Self::resolve(ctx, to) {
            Ok(dst) => {
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let r = if src.is_dir() {
                    Self::copy_dir_recursive(&src, &dst)
                } else {
                    std::fs::copy(&src, &dst).map(|_| ())
                };
                match r {
                    Ok(()) => ToolResult::ok(
                        format!("restored {} -> {}", name, to),
                        vec![Evidence::FileExists {
                            path: to.to_string(),
                        }],
                    ),
                    Err(e) => ToolResult::fail(format!("restore failed: {}", e)),
                }
            }
            Err(e) => ToolResult::fail(e.to_string()),
        }
    }

    fn fs_compare(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(a), Some(b)) = (
            args.get("a").and_then(|v| v.as_str()),
            args.get("b").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail("fs_compare requires {\"a\": \"...\", \"b\": \"...\"}");
        };
        match (Self::resolve(ctx, a), Self::resolve(ctx, b)) {
            (Ok(pa), Ok(pb)) => {
                match (std::fs::read_to_string(&pa), std::fs::read_to_string(&pb)) {
                    (Ok(ca), Ok(cb)) => {
                        if ca == cb {
                            return ToolResult::ok(
                                format!("{} and {} are identical", a, b),
                                vec![],
                            );
                        }
                        // similar (Apache-2.0) unified diff with
                        // context — replaces naive same-index line
                        // comparison, which reported every line after
                        // an insertion as changed.
                        let diff = similar::TextDiff::from_lines(&ca, &cb);
                        let changed = diff
                            .iter_all_changes()
                            .filter(|c| c.tag() != similar::ChangeTag::Equal)
                            .count();
                        let mut unified = diff.unified_diff();
                        unified.context_radius(3).header(a, b);
                        let text = unified.to_string();
                        let capped: String = text.chars().take(8000).collect();
                        ToolResult::ok(
                            format!(
                                "{} vs {}: {} changed line(s) ({} vs {} lines)\n{}",
                                a,
                                b,
                                changed,
                                ca.lines().count(),
                                cb.lines().count(),
                                capped
                            ),
                            vec![],
                        )
                    }
                    _ => ToolResult::fail("could not read one of the files (binary or missing?)"),
                }
            }
            _ => ToolResult::fail("path escapes the workspace"),
        }
    }

    /// Extract a ZIP safely: entries are listed first and any entry
    /// with an absolute path or a `..` component is rejected *before*
    /// anything is extracted. Extraction runs `unzip` (system tool).
    fn fs_zip_extract(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(zip), Some(dest)) = (
            args.get("zip").and_then(|v| v.as_str()),
            args.get("dest").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail(
                "fs_zip_extract requires {\"zip\": \"...\", \"dest\": \"...\"}",
            );
        };
        let (Ok(zp), Ok(dp)) = (Self::resolve(ctx, zip), Self::resolve(ctx, dest)) else {
            return ToolResult::fail("path escapes the workspace");
        };
        if !zp.exists() {
            return ToolResult::fail(format!("no such file: {}", zip));
        }
        // List entries first; reject traversal before extracting.
        // M8: `unzip -l` output was parsed with
        // `split_whitespace().last()`, so an entry named
        // `../../evil file.sh` looked like `file.sh` and passed the
        // check while `unzip -o` extracted it outside the workspace.
        // `unzip -Z1` lists exact names, one per line.
        let list = std::process::Command::new("unzip")
            .args(["-Z1", &zp.to_string_lossy()])
            .output();
        let Ok(list) = list else {
            return ToolResult::fail("unzip is not available on this machine");
        };
        if !list.status.success() {
            return ToolResult::fail("cannot list zip entries; refusing to extract blind");
        }
        let listing = String::from_utf8_lossy(&list.stdout);
        for entry in listing.lines() {
            let entry = entry.trim_end_matches(['\r', '\n']);
            if entry.is_empty() {
                continue;
            }
            let p = Path::new(entry);
            if p.is_absolute()
                || p.components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return ToolResult::fail(format!(
                    "zip entry escapes the destination, refusing to extract: {}",
                    entry
                ));
            }
        }
        // Symlink (and socket/fifo/device) entries are refused too:
        // `unzip -o` would recreate them, letting a crafted archive
        // plant a link out of the workspace. The zipinfo listing's
        // first field is the entry type (`l` = symlink).
        let info = std::process::Command::new("unzip")
            .args(["-Z", &zp.to_string_lossy()])
            .output();
        let Ok(info) = info else {
            return ToolResult::fail("cannot inspect zip entries; refusing to extract blind");
        };
        if !info.status.success() {
            return ToolResult::fail("cannot inspect zip entries; refusing to extract blind");
        }
        {
            let detail = String::from_utf8_lossy(&info.stdout);
            for line in detail.lines() {
                let Some(perms) = line.split_whitespace().next() else {
                    continue;
                };
                if let Some(kind) = perms.chars().next() {
                    if matches!(kind, 'l' | 's' | 'p' | 'c' | 'b') {
                        return ToolResult::fail(format!(
                            "zip contains a non-regular entry (type '{}'), refusing to extract: {}",
                            kind,
                            line.trim()
                        ));
                    }
                }
            }
        }
        if let Err(e) = std::fs::create_dir_all(&dp) {
            return ToolResult::fail(format!("cannot create destination: {}", e));
        }
        match std::process::Command::new("unzip")
            .args([
                "-o",
                "-q",
                &zp.to_string_lossy(),
                "-d",
                &dp.to_string_lossy(),
            ])
            .output()
        {
            Ok(out) if out.status.success() => ToolResult::ok(
                format!("extracted {} -> {}", zip, dest),
                vec![Evidence::FileExists {
                    path: dest.to_string(),
                }],
            ),
            Ok(out) => ToolResult::fail(format!(
                "unzip failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )),
            Err(e) => ToolResult::fail(format!("unzip failed to spawn: {}", e)),
        }
    }

    fn fs_backup(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return ToolResult::fail("fs_backup requires {\"path\": \"...\"}");
        };
        let Ok(src) = Self::resolve(ctx, path) else {
            return ToolResult::fail(format!("path escapes the workspace: {}", path));
        };
        if !src.exists() {
            return ToolResult::fail(format!("no such file: {}", path));
        }
        let backups = ctx.workspace_root.join(".dream-agent").join("backups");
        if let Err(e) = std::fs::create_dir_all(&backups) {
            return ToolResult::fail(format!("cannot create backups dir: {}", e));
        }
        let mut name = format!(
            "{}-{}",
            Self::unique_stamp(),
            src.file_name().unwrap_or_default().to_string_lossy()
        );
        let mut n = 0;
        while backups.join(&name).exists() {
            n += 1;
            name = format!("{}-{}", name, n);
        }
        match std::fs::copy(&src, backups.join(&name)) {
            Ok(_) => ToolResult::ok(
                format!("backed up {} -> .dream-agent/backups/{}", path, name),
                vec![Evidence::FileExists {
                    path: format!(".dream-agent/backups/{}", name),
                }],
            ),
            Err(e) => ToolResult::fail(format!("backup failed: {}", e)),
        }
    }

    fn fs_list(args: &Value, ctx: &ToolContext) -> ToolResult {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        match Self::resolve(ctx, path) {
            Ok(p) => match std::fs::read_dir(&p) {
                Ok(entries) => {
                    let mut names: Vec<String> = entries
                        .filter_map(|e| e.ok())
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect();
                    names.sort();
                    // B1: the planner's research verify step is an
                    // fs_list of the `research` directory — it must
                    // carry evidence, or the Reviewer rejects the
                    // evidence-less step and research runs fail at
                    // verify. A listed directory counts as strong
                    // evidence in `Reviewer::review_in`.
                    ToolResult::ok(
                        names.join("\n"),
                        vec![Evidence::FileExists {
                            path: p.to_string_lossy().to_string(),
                        }],
                    )
                }
                Err(e) => ToolResult::fail(format!("list failed: {}", e)),
            },
            Err(e) => ToolResult::fail(e.to_string()),
        }
    }

    fn fs_search(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
            return ToolResult::fail("fs_search requires {\"query\": \"...\"}");
        };
        let root = ctx.workspace_root.clone();
        let canon_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        let mut hits = Vec::new();
        let mut visited = 0usize;
        // ignore crate (ripgrep's walker, MIT OR Unlicense):
        // gitignore-aware, hidden files skipped, symlinks NOT
        // followed by the walker. The canonical-escape guard below
        // stays: a workspace symlink to /etc or ~/.ssh must never
        // be read (regression-tested).
        let walker = ignore::WalkBuilder::new(&root)
            .hidden(true)
            .git_ignore(true)
            .git_global(false)
            .git_exclude(false)
            .require_git(false)
            .follow_links(false)
            .max_depth(Some(12))
            .build();
        for entry in walker.flatten() {
            visited += 1;
            if visited > 10000 || hits.len() >= 50 {
                break;
            }
            let p = entry.path().to_path_buf();
            if p == root {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let mut path = p.clone();
            if let Ok(meta) = std::fs::symlink_metadata(&p) {
                if meta.file_type().is_symlink() {
                    match p.canonicalize() {
                        Ok(target) if target.starts_with(&canon_root) => path = target,
                        _ => continue,
                    }
                }
            }
            if !path.is_file() {
                continue;
            }
            if name.contains(query) {
                hits.push(format!("{} (name)", p.display()));
            } else if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) <= 1_000_000 {
                if let Ok(content) = std::fs::read_to_string(&path) {
                    if content.contains(query) {
                        hits.push(format!("{} (content)", p.display()));
                    }
                }
            }
        }
        ToolResult::ok(hits.join("\n"), vec![])
    }

    /// Commands that are never allowed, even if the allowlist contains
    /// them — destructive, privilege-escalating, or network-exfiltrating.
    /// The program name is its basename, so an absolute path
    /// (`/bin/rm`) cannot dodge the list.
    pub fn is_blocklisted_command(command: &str) -> bool {
        const BLOCKED: &[&str] = &[
            "rm", "sudo", "su", "chmod", "chown", "curl", "wget", "nc", "ncat", "ssh", "scp", "dd",
            "mkfs", "shutdown", "reboot", "kill", "killall", "passwd", "useradd", "iptables",
            "mount", "umount",
        ];
        let first = command.split_whitespace().next().unwrap_or("");
        let base = first
            .rsplit('/')
            .next()
            .unwrap_or(first)
            .trim_end_matches(".exe");
        BLOCKED.contains(&base)
    }

    /// Parse a command the way the terminal tool executes it (split on
    /// whitespace, no shell) and return `(program_basename, subcommand,
    /// argv)`. Global flags that precede the subcommand are stripped,
    /// so `git -C /other/repo push` parses as program `git`,
    /// subcommand `push` — the Phase 8 check matched only the exact
    /// first two whitespace tokens and every one of those flag forms
    /// bypassed the Publish boundary.
    fn parse_command_argv(command: &str) -> (String, Option<String>, Vec<String>) {
        let mut parts = command.split_whitespace();
        let Some(program) = parts.next() else {
            return (String::new(), None, Vec::new());
        };
        let base = program
            .rsplit('/')
            .next()
            .unwrap_or(program)
            .trim_end_matches(".exe")
            .to_string();
        // Global flags that take a separate value (the value is the
        // next token and is skipped along with the flag).
        let flag_takes_value = |flag: &str| -> bool {
            match base.as_str() {
                "git" => matches!(
                    flag,
                    "-C" | "--git-dir" | "-c" | "--work-tree" | "--namespace"
                ),
                "cargo" => matches!(flag, "--color" | "--config" | "--manifest-path" | "-Z"),
                _ => false,
            }
        };
        let mut argv: Vec<String> = Vec::new();
        let mut subcommand: Option<String> = None;
        // Rustup-style toolchain override (`cargo +stable publish`).
        let mut iter = parts.peekable();
        if base == "cargo" {
            if let Some(next) = iter.peek() {
                if next.starts_with('+') {
                    iter.next();
                }
            }
        }
        let mut skip_next = false;
        for part in iter {
            if skip_next {
                skip_next = false;
                continue;
            }
            // Global flags before the subcommand are skipped; the
            // first non-flag token is the subcommand.
            if subcommand.is_none() {
                if part.starts_with('-') {
                    // `--flag=value` carries its value inline.
                    if part.contains('=') {
                        continue;
                    }
                    if flag_takes_value(part) {
                        skip_next = true;
                    }
                    continue;
                }
                subcommand = Some(part.to_string());
            }
            argv.push(part.to_string());
        }
        (base, subcommand, argv)
    }

    /// Phase 8 fix (security audit): the allowlist is first-token
    /// only, so `terminal "git push"` used to bypass the Publish
    /// hard boundary that the `git_push` tool enforces (explicit
    /// per-action approval), and `terminal "cargo publish"` bypassed
    /// it for crates.io. Likewise `terminal "git commit"` skipped
    /// the checkpoint the `git_commit` tool takes first. These
    /// subcommands are refused here and must go through the tool
    /// that enforces the boundary. The check parses argv properly:
    /// program basename, leading global flags stripped, so
    /// `git -C . push`, `git --git-dir=.git push`,
    /// `git -c credential.helper=… push`, `cargo +stable publish`
    /// and `cargo --offline publish` are all refused.
    pub fn blocked_subcommand_reason(command: &str) -> Option<&'static str> {
        let (program, sub, _) = Self::parse_command_argv(command);
        // `git -c alias.p=push p` (or `-c core.fsmonitor=...`) smuggles
        // a blocked subcommand / command execution past the subcommand
        // check. Config overrides have no legitimate terminal use here.
        if program == "git"
            && command
                .split_whitespace()
                .any(|t| t == "-c" || t.starts_with("--config-env") || t == "--exec-path")
        {
            return Some(
                "git -c config overrides must not run in the terminal (alias/config smuggling)",
            );
        }
        let sub = sub.as_deref().unwrap_or("");
        match (program.as_str(), sub) {
            ("git", "push" | "pull" | "fetch" | "clone") => Some(
                "git push/pull/fetch/clone must use the git_push / git_pull tools, which require an explicit approval (publishing is a hard boundary)",
            ),
            ("git", "commit") => Some(
                "git commit must use the git_commit tool, which checkpoints first and rolls back on failure",
            ),
            ("npm" | "pnpm" | "yarn", "publish") => Some(
                "package publishing is a hard boundary and must not run through the terminal tool",
            ),
            ("docker", "push") => Some(
                "docker push publishes an image and must not run through the terminal tool",
            ),
            ("cargo", "publish" | "login" | "owner" | "yank") => Some(
                "cargo publish/login/owner/yank publish to crates.io and must not run through the terminal tool",
            ),
            _ => None,
        }
    }

    /// Spawn a command in its own process group (Unix `setsid`) with
    /// `kill_on_drop`, and wait for it with a timeout.
    ///
    /// B3a fix: `tokio::time::timeout(..., cmd.output())` used to drop
    /// the future on timeout, and Tokio's default `kill_on_drop:
    /// false` left the timed-out command running indefinitely with
    /// full host access/env/network. Now the child is in its own
    /// process group, and on timeout the whole group is SIGKILLed,
    /// so grandchildren die too.
    async fn run_command_with_timeout(
        mut cmd: TokioCommand,
        secs: u64,
    ) -> Result<std::process::Output, String> {
        cmd.kill_on_drop(true);
        #[cfg(unix)]
        unsafe {
            // New session + process group: the child's pid becomes
            // its process-group id, so `kill(-pid)` below kills the
            // whole group, not just the direct child.
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(|e| format!("failed to spawn: {}", e))?;
        let pid = child.id();
        // Drain both pipes with a cap (keep draining past it so the
        // child never blocks): wait_with_output collected unbounded
        // output before the caller's truncation, so a chatty command
        // could OOM the agent.
        async fn drain_capped<R: tokio::io::AsyncRead + Unpin>(mut pipe: R) -> Vec<u8> {
            use tokio::io::AsyncReadExt as _;
            const CAP: usize = 256 * 1024;
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if buf.len() < CAP {
                            let take = (CAP - buf.len()).min(n);
                            buf.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            }
            buf
        }
        let stdout_task = child.stdout.take().map(|p| tokio::spawn(drain_capped(p)));
        let stderr_task = child.stderr.take().map(|p| tokio::spawn(drain_capped(p)));
        match tokio::time::timeout(std::time::Duration::from_secs(secs), child.wait()).await {
            Ok(Ok(status)) => {
                let stdout = match stdout_task {
                    Some(t) => t.await.unwrap_or_default(),
                    None => Vec::new(),
                };
                let stderr = match stderr_task {
                    Some(t) => t.await.unwrap_or_default(),
                    None => Vec::new(),
                };
                Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                })
            }
            Ok(Err(e)) => Err(format!("failed to wait for command: {}", e)),
            Err(_) => {
                #[cfg(unix)]
                if let Some(pid) = pid {
                    unsafe {
                        libc::kill(-(pid as i32), libc::SIGKILL);
                    }
                }
                // Reap the killed child: dropping the wait future
                // left a zombie whose /proc entry (and pid) stayed
                // alive, so "killed" processes looked immortal.
                let _ = child.wait().await;
                if let Some(t) = stdout_task {
                    t.abort();
                }
                if let Some(t) = stderr_task {
                    t.abort();
                }
                Err(format!(
                    "command timed out after {}s (process group killed)",
                    secs
                ))
            }
        }
    }

    async fn terminal(
        args: &Value,
        ctx: &ToolContext,
        permissions: &PermissionEngine,
    ) -> ToolResult {
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return ToolResult::fail("terminal requires {\"command\": \"...\"}");
        };
        if Self::is_blocklisted_command(command) {
            return ToolResult::denied(format!("command is blocklisted: {}", command));
        }
        if let Some(reason) = Self::blocked_subcommand_reason(command) {
            return ToolResult::denied(reason);
        }
        if !permissions.command_allowed(command) {
            return ToolResult::denied(format!(
                "command not in the allowlist: {}",
                command.split_whitespace().next().unwrap_or("")
            ));
        }
        // Working directory is confined to the workspace, like files.
        let cwd = match args.get("cwd").and_then(|v| v.as_str()) {
            Some(rel) => match Self::resolve(ctx, rel) {
                Ok(p) => p,
                Err(e) => return ToolResult::fail(e.to_string()),
            },
            None => ctx.workspace_root.clone(),
        };
        // No shell: split on whitespace, exec directly.
        let mut parts = command.split_whitespace();
        let Some(program) = parts.next() else {
            return ToolResult::fail("empty command");
        };
        let argv: Vec<&str> = parts.collect();
        let mut cmd = TokioCommand::new(program);
        cmd.args(&argv).current_dir(&cwd);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        // m2: scrub the environment. An allowlisted program must not
        // inherit provider API keys or other secrets from the agent
        // process. Only the toolchain basics are passed through.
        cmd.env_clear();
        for key in [
            "PATH",
            "HOME",
            "TERM",
            "TMPDIR",
            "CARGO_HOME",
            "RUSTUP_HOME",
        ] {
            if let Ok(v) = std::env::var(key) {
                cmd.env(key, v);
            }
        }
        if std::env::var("PATH").is_err() {
            cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
        }
        let result = match Self::run_command_with_timeout(cmd, ctx.terminal_timeout_secs).await {
            Ok(out) => {
                let mut text = String::from_utf8_lossy(&out.stdout).to_string();
                if !out.stderr.is_empty() {
                    text.push_str("\n[stderr]\n");
                    text.push_str(&String::from_utf8_lossy(&out.stderr));
                }
                // Cap captured output: a chatty command must not be
                // able to OOM the agent by filling memory.
                const MAX_OUTPUT_CHARS: usize = 64 * 1024;
                if text.chars().count() > MAX_OUTPUT_CHARS {
                    text = text.chars().take(MAX_OUTPUT_CHARS).collect();
                    text.push_str("\n[output truncated at 64 KiB]");
                }
                let code = out.status.code().unwrap_or(-1);
                let evidence = vec![Evidence::CommandExit {
                    command: command.to_string(),
                    code,
                }];
                // Exit 0 is CommandExit evidence only — calling any
                // successful command a passed test was false evidence.
                ToolResult {
                    success: code == 0,
                    output: text,
                    evidence,
                    needs_approval: false,
                    category: None,
                    approval_action: None,
                }
            }
            Err(e) => ToolResult::fail(e),
        };
        // Command history: every terminal invocation is recorded
        // (command + exit code + timestamp) so a later session can
        // see exactly what ran.
        if let Some(history) = &ctx.history_path {
            let code = result
                .evidence
                .iter()
                .find_map(|e| match e {
                    Evidence::CommandExit { code, .. } => Some(*code),
                    _ => None,
                })
                .unwrap_or(-1);
            let line = serde_json::json!({
                "ts_unix": std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs()).unwrap_or(0),
                // M9: redact before persisting — a command can carry
                // a token as an argument.
                "command": redact_secrets(command),
                "cwd": cwd.to_string_lossy(),
                "success": result.success,
                "exit_code": code,
            });
            if let Some(parent) = history.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(history)
            {
                let _ = writeln!(f, "{}", line);
            }
        }
        result
    }

    /// Run a command inside the OS sandbox. Untrusted code never runs
    /// on the host directly — see `dream-sandbox` for what each
    /// backend actually enforces.
    async fn sandbox_exec(
        args: &Value,
        ctx: &ToolContext,
        permissions: &PermissionEngine,
    ) -> ToolResult {
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return ToolResult::fail("sandbox_exec requires {\"command\": \"...\"}");
        };
        if Self::is_blocklisted_command(command) {
            return ToolResult::denied(format!("command is blocklisted: {}", command));
        }
        // Same bypass as the terminal tool (Phase 8 audit): the
        // sandbox has no network under Bubblewrap, but the
        // RestrictedProcess fallback does not isolate the network,
        // so a publish through here must go through the gated tool.
        if let Some(reason) = Self::blocked_subcommand_reason(command) {
            return ToolResult::denied(reason);
        }
        // B2c: the allowlist applies here too. Without it, any
        // command (including ones the policy never granted) could
        // run inside the sandbox.
        if !permissions.command_allowed(command) {
            return ToolResult::denied(format!(
                "command not in the allowlist: {}",
                command.split_whitespace().next().unwrap_or("")
            ));
        }
        let mut parts = command.split_whitespace();
        let Some(program) = parts.next() else {
            return ToolResult::fail("empty command");
        };
        let argv: Vec<String> = parts.map(|s| s.to_string()).collect();
        let mut cfg = dream_sandbox::SandboxConfig::new(ctx.workspace_root.clone());
        cfg.timeout_secs = ctx.terminal_timeout_secs;
        let sandbox = dream_sandbox::Sandbox::new(cfg);
        let backend = sandbox.backend();
        match sandbox.run(program, &argv).await {
            Ok(r) => {
                let evidence = vec![Evidence::CommandExit {
                    command: format!("[{}] {}", backend.name(), command),
                    code: r.exit_code.unwrap_or(-1),
                }];
                // See terminal: exit 0 is not a passed test.
                ToolResult {
                    success: r.success,
                    output: if r.stdout.is_empty() {
                        format!(
                            "[sandbox: {} — {}]{}",
                            backend.name(),
                            r.isolation.join("; "),
                            r.stderr
                        )
                    } else {
                        r.stdout
                    },
                    evidence,
                    needs_approval: false,
                    category: None,
                    approval_action: None,
                }
            }
            Err(e) => ToolResult::fail(e.to_string()),
        }
    }

    async fn git(args: &Value, ctx: &ToolContext, argv: &[&str]) -> ToolResult {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let Ok(dir) = Self::resolve(ctx, path) else {
            return ToolResult::fail("path escapes the workspace");
        };
        let mut cmd = TokioCommand::new("git");
        // A hostile repo's .git/config must not turn a read-only git
        // tool into command execution (fsmonitor, pager, external
        // diff, protocol helpers, hooks). Scrub env like terminal.
        cmd.args([
            "-C",
            &dir.to_string_lossy(),
            "-c",
            "core.fsmonitor=",
            "-c",
            "core.pager=cat",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "diff.external=",
        ]);
        if !matches!(argv.first(), Some(&"push") | Some(&"pull")) {
            cmd.args(["-c", "core.hooksPath=/dev/null"]);
        }
        cmd.args(argv);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.env_clear();
        for key in ["PATH", "HOME", "TERM", "TMPDIR", "SSH_AUTH_SOCK"] {
            if let Ok(v) = std::env::var(key) {
                cmd.env(key, v);
            }
        }
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        match Self::run_command_with_timeout(cmd, 15).await {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                let code = out.status.code().unwrap_or(-1);
                ToolResult {
                    success: code == 0,
                    output: if text.is_empty() {
                        String::from_utf8_lossy(&out.stderr).to_string()
                    } else {
                        text
                    },
                    evidence: vec![Evidence::CommandExit {
                        command: format!("git {}", argv.join(" ")),
                        code,
                    }],
                    needs_approval: false,
                    category: None,
                    approval_action: None,
                }
            }
            Err(e) => ToolResult::fail(format!("git failed: {}", e)),
        }
    }

    async fn git_branch(args: &Value, ctx: &ToolContext) -> ToolResult {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("list");
        // m1: validate the name for every action that takes one, not
        // just `create`. A leading-dash name on `switch` was passed
        // straight to `git checkout` and parsed as a flag.
        fn valid_branch_name(name: &str) -> bool {
            !name.is_empty()
                && !name.starts_with('-')
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_/".contains(c))
        }
        match action {
            "list" => Self::git(args, ctx, &["branch", "-a"]).await,
            "create" => {
                let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                    return ToolResult::fail("git_branch create requires {\"name\": \"...\"}");
                };
                if !valid_branch_name(name) {
                    return ToolResult::fail(format!("invalid branch name: {}", name));
                }
                Self::git(args, ctx, &["checkout", "-b", name]).await
            }
            "switch" => {
                let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
                    return ToolResult::fail("git_branch switch requires {\"name\": \"...\"}");
                };
                if !valid_branch_name(name) {
                    return ToolResult::fail(format!("invalid branch name: {}", name));
                }
                Self::git(args, ctx, &["checkout", name]).await
            }
            other => ToolResult::fail(format!("unknown git_branch action: {}", other)),
        }
    }

    /// Commit: checkpoint first, stage, commit. The message must be
    /// supplied (the agent generates it); empty messages are refused.
    /// Rollback is automatic if the commit itself fails after staging.
    async fn git_commit(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(message) = args.get("message").and_then(|v| v.as_str()) else {
            return ToolResult::fail("git_commit requires {\"message\": \"...\"}");
        };
        if message.trim().is_empty() {
            return ToolResult::fail("commit message must not be empty");
        }
        let ckpt = match Self::checkpoint_before_change(ctx, "before git commit") {
            Ok(id) => id,
            Err(e) => {
                return ToolResult::fail(format!("refusing to commit without a checkpoint: {}", e))
            }
        };
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let Ok(dir) = Self::resolve(ctx, path) else {
            return ToolResult::fail("path escapes the workspace");
        };
        // Nothing to commit?
        let status = Self::git(args, ctx, &["status", "--porcelain"]).await;
        if status.success && status.output.trim().is_empty() {
            return ToolResult::fail("nothing to commit (working tree clean)");
        }
        // `git add -A` would stage secret files too. Refuse and let
        // the user .gitignore / remove them first.
        let secret_paths: Vec<String> = status
            .output
            .lines()
            .filter_map(|l| l.get(3..))
            .map(|p| p.trim().trim_matches('"').to_string())
            .filter(|p| dream_checkpoints::is_secret_file(std::path::Path::new(p)))
            .collect();
        if !secret_paths.is_empty() {
            return ToolResult::fail(format!(
                "refusing to commit: secret-looking files would be staged: {} (add them to .gitignore first)",
                secret_paths.join(", ")
            ));
        }
        let add = Self::git(args, ctx, &["add", "-A"]).await;
        if !add.success {
            return ToolResult::fail(format!("git add failed: {}", add.output));
        }
        let commit = Self::git(args, ctx, &["commit", "-m", message]).await;
        if !commit.success {
            // Roll back only when a checkpoint actually exists, and
            // report honestly whether it worked.
            let note = if ckpt.is_empty() {
                "no checkpoint was configured, so nothing was rolled back".to_string()
            } else {
                match Self::restore_checkpoint(ctx, &ckpt) {
                    Ok(()) => format!("rolled back to checkpoint {ckpt}"),
                    Err(e) => format!("rollback to checkpoint {ckpt} FAILED: {e}"),
                }
            };
            return ToolResult::fail(format!("git commit failed ({note}): {}", commit.output));
        }
        let mut result = commit;
        result
            .evidence
            .push(Evidence::CheckpointCreated { id: ckpt.clone() });
        result.output = format!(
            "{}\n(checkpoint {} taken before commit)",
            result.output, ckpt
        );
        let _ = dir;
        result
    }

    fn restore_checkpoint(ctx: &ToolContext, id: &str) -> Result<(), String> {
        let Some(dir) = &ctx.checkpoint_dir else {
            return Err("no checkpoint directory configured".to_string());
        };
        let data_dir = dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let store =
            dream_checkpoints::CheckpointStore::new(&data_dir).map_err(|e| e.to_string())?;
        store
            .restore(&ctx.workspace_root, id)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Push/pull are publishing operations: they need an explicit
    /// approval for that exact action, in every mode. In Supervised
    /// mode the runtime asks the user and records the explicit
    /// approval; in Autonomous mode without one, this is denied.
    async fn git_push_pull(
        args: &Value,
        ctx: &ToolContext,
        permissions: &mut PermissionEngine,
        push: bool,
    ) -> ToolResult {
        let action = if push { "git_push" } else { "git_pull" };
        if !permissions.peek_explicit_approval(action, Category::Publish) {
            return match permissions.policy().mode {
                dream_permissions::Mode::Supervised => ToolResult::approval_needed_action(
                    format!(
                        "{} publishes to / pulls from a remote — approve this exact action",
                        action
                    ),
                    Category::Publish,
                    action,
                ),
                _ => ToolResult::denied(format!(
                    "{} requires an explicit approval (publishing is a hard boundary)",
                    action
                )),
            };
        }
        // Validate + checkpoint BEFORE consuming the one-shot
        // approval, and fail if the checkpoint cannot be taken.
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        if Self::resolve(ctx, path).is_err() {
            return ToolResult::fail("path escapes the workspace");
        }
        if let Err(e) = Self::checkpoint_before_change(ctx, &format!("before {}", action)) {
            return ToolResult::fail(format!(
                "refusing to {} without a checkpoint: {}",
                action, e
            ));
        }
        if !permissions.has_explicit_approval(action, Category::Publish) {
            return ToolResult::denied(format!("{} approval was consumed", action));
        }
        if push {
            Self::git(args, ctx, &["push"]).await
        } else {
            Self::git(args, ctx, &["pull", "--ff-only"]).await
        }
    }

    /// Create a pull request. Publishing is a hard boundary, so —
    /// like `git_push` — this needs an explicit approval for the
    /// exact action in every mode. (B2a: `git_pr` used to publish
    /// with no approval at all, in any mode including Observe.)
    async fn git_pr(
        args: &Value,
        ctx: &ToolContext,
        permissions: &mut PermissionEngine,
    ) -> ToolResult {
        let action = "git_pr";
        if !permissions.peek_explicit_approval(action, Category::Publish) {
            return match permissions.policy().mode {
                dream_permissions::Mode::Supervised => ToolResult::approval_needed_action(
                    format!(
                        "{} publishes to a remote — approve this exact action",
                        action
                    ),
                    Category::Publish,
                    action,
                ),
                _ => ToolResult::denied(format!(
                    "{} requires an explicit approval (publishing is a hard boundary)",
                    action
                )),
            };
        }
        let Some(title) = args.get("title").and_then(|v| v.as_str()) else {
            return ToolResult::fail("git_pr requires {\"title\": \"...\"}");
        };
        // `gh` must be installed and authenticated; if it is not,
        // say so plainly instead of faking a PR.
        let have_gh = std::process::Command::new("gh")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !have_gh {
            return ToolResult::fail(
                "cannot create a PR: `gh` (GitHub CLI) is not installed or not on PATH. Install it and run `gh auth login`, then retry.",
            );
        }
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let Ok(dir) = Self::resolve(ctx, path) else {
            return ToolResult::fail("path escapes the workspace");
        };
        let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if !permissions.has_explicit_approval(action, Category::Publish) {
            return ToolResult::denied(format!("{} approval was consumed", action));
        }
        let mut cmd = TokioCommand::new("gh");
        cmd.args(["pr", "create", "--title", title, "--body", body]);
        cmd.current_dir(&dir);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        match Self::run_command_with_timeout(cmd, 60).await {
            Ok(out) => {
                let code = out.status.code().unwrap_or(-1);
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                ToolResult {
                    success: code == 0,
                    output: if text.is_empty() {
                        String::from_utf8_lossy(&out.stderr).to_string()
                    } else {
                        text
                    },
                    evidence: vec![Evidence::CommandExit {
                        command: "gh pr create".to_string(),
                        code,
                    }],
                    needs_approval: false,
                    category: None,
                    approval_action: None,
                }
            }
            Err(e) => ToolResult::fail(format!("gh pr create failed: {}", e)),
        }
    }

    fn which(prog: &str) -> Option<PathBuf> {
        let found = std::process::Command::new("which")
            .arg(prog)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
        if found.is_some() {
            return found;
        }
        // Phase 8 fix: rustup installs into $HOME/.cargo/bin, which
        // is not on PATH in non-interactive shells (desktop launch,
        // cron, a clean env). The sandbox needs the real binary path
        // — `which` failing must not mean "cargo is not installed".
        if let Ok(home) = std::env::var("HOME") {
            let candidate = PathBuf::from(home).join(".cargo").join("bin").join(prog);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn rust_sysroot() -> Option<PathBuf> {
        // `rustc --print sysroot` reports the toolchain dir that the
        // sandbox binds in read-only so `cargo test` can run inside
        // it. Try PATH first, then rustup's bin dir (see `which`).
        let via_path = std::process::Command::new("rustc")
            .args(["--print", "sysroot"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
        if via_path.is_some() {
            return via_path;
        }
        if let Ok(home) = std::env::var("HOME") {
            let rustc = PathBuf::from(home).join(".cargo").join("bin").join("rustc");
            if rustc.is_file() {
                return std::process::Command::new(rustc)
                    .args(["--print", "sysroot"])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
            }
        }
        None
    }

    /// Detect which test runner a project uses, by its files.
    /// Returns (program, args). `cargo test` needs a Rust toolchain
    /// inside the sandbox — handled by `test_run`.
    pub fn detect_test_runner(dir: &Path) -> Option<(&'static str, Vec<String>)> {
        if dir.join("Cargo.toml").exists() {
            return Some(("cargo", vec!["test".to_string()]));
        }
        if dir.join("package.json").exists() {
            return Some(("npm", vec!["test".to_string()]));
        }
        if dir.join("pytest.ini").exists()
            || dir.join("conftest.py").exists()
            || dir.join("pyproject.toml").exists()
            || dir.join("tests").is_dir()
        {
            return Some(("python3", vec!["-m".to_string(), "pytest".to_string()]));
        }
        None
    }

    /// Parse "N passed, M failed" counts out of test output.
    /// Returns (passed, failed); (0, 0) when nothing parseable was found.
    pub fn parse_test_counts(output: &str) -> (u32, u32) {
        let mut passed = 0u32;
        let mut failed = 0u32;
        for line in output.lines() {
            let lower = line.to_lowercase();
            if !(lower.contains("passed") || lower.contains("failed")) {
                continue;
            }
            let tokens: Vec<&str> = lower.split_whitespace().collect();
            for w in tokens.windows(2) {
                if let Ok(n) = w[0]
                    .trim_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u32>()
                {
                    if w[1].starts_with("passed") {
                        passed += n;
                    } else if w[1].starts_with("failed") {
                        failed += n;
                    }
                }
            }
        }
        (passed, failed)
    }

    /// Generate a test-file skeleton for a function. This is a
    /// starting point the agent or user edits — it is labelled as
    /// generated, and the function signature is not verified.
    fn test_generate(args: &Value, ctx: &ToolContext) -> ToolResult {
        let (Some(file), Some(function)) = (
            args.get("file").and_then(|v| v.as_str()),
            args.get("function").and_then(|v| v.as_str()),
        ) else {
            return ToolResult::fail(
                "test_generate requires {\"file\": \"...\", \"function\": \"...\"}",
            );
        };
        // The function name is interpolated into generated code.
        let ident_ok = !function.is_empty()
            && function
                .chars()
                .next()
                .map(|c| c.is_ascii_alphabetic() || c == '_')
                .unwrap_or(false)
            && function
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !ident_ok {
            return ToolResult::fail(format!("invalid function name: {}", function));
        }
        let Ok(src) = Self::resolve(ctx, file) else {
            return ToolResult::fail(format!("path escapes the workspace: {}", file));
        };
        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "module".to_string());
        let (out_rel, content) = match ext {
            "rs" => (
                format!("tests/{}_generated.rs", stem),
                format!(
                    "// Generated by Dream Agent (test_generate) — edit before trusting it.\n// The function `{}` is called with placeholder arguments;\n// fill in real inputs and assertions.\n#[test]\nfn {}_works() {{\n    // TODO: call {}() with real arguments and assert the result.\n    assert!(true, \"generated test skeleton — fill me in\");\n}}\n",
                    function, function, function
                ),
            ),
            "py" => (
                format!("test_{}_generated.py", stem),
                format!(
                    "# Generated by Dream Agent (test_generate) — edit before trusting it.\nfrom {} import {}\n\n\ndef test_{}_works():\n    # TODO: call {}() with real arguments and assert the result.\n    assert True  # generated test skeleton — fill me in\n",
                    stem, function, function, function
                ),
            ),
            "js" | "ts" => (
                format!("{}.test.{}", stem, ext),
                format!(
                    "// Generated by Dream Agent (test_generate) — edit before trusting it.\n// TODO: import {} from './{}' and assert its behaviour.\ntest('{} works', () => {{\n  expect(true).toBe(true); // generated test skeleton — fill me in\n}});\n",
                    function, stem, function
                ),
            ),
            _ => {
                return ToolResult::fail(format!(
                    "test_generate does not know the language of .{} files (supported: .rs, .py, .js, .ts)",
                    ext
                ))
            }
        };
        let Ok(dest) = Self::resolve(ctx, &out_rel) else {
            return ToolResult::fail("generated path escapes the workspace");
        };
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Never silently overwrite an existing test file.
        let written = {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
                .and_then(|mut f| f.write_all(content.as_bytes()))
        };
        match written {
            Ok(()) => ToolResult::ok(
                format!("generated test skeleton: {}", out_rel),
                vec![Evidence::FileCreated { path: out_rel }],
            ),
            Err(e) => ToolResult::fail(format!("write failed: {}", e)),
        }
    }

    /// Run a project's test suite inside the sandbox. `cargo test`
    /// gets its Rust toolchain bound in read-only (the toolchain lives
    /// outside the workspace); npm/pytest use the system binaries.
    /// The output states which backend ran it and what it enforced.
    async fn test_run(args: &Value, ctx: &ToolContext) -> ToolResult {
        let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let Ok(dir) = Self::resolve(ctx, path) else {
            return ToolResult::fail("path escapes the workspace");
        };
        let Some((prog, pargs)) = Self::detect_test_runner(&dir) else {
            return ToolResult::fail(
                "no test runner detected here (looked for Cargo.toml, package.json, pytest config). This project has no recognised test setup.",
            );
        };
        let mut cfg = dream_sandbox::SandboxConfig::new(dir.clone());
        cfg.timeout_secs = 180;
        // rustc's virtual address space is large; 2 GiB is not enough
        // under prlimit --as. 4 GiB is the documented best-effort cap.
        cfg.memory_mb = 4096;
        cfg.cpu_secs = 300;
        let backend = dream_sandbox::SandboxBackend::detect();
        let mut program = prog.to_string();
        if prog == "cargo" && backend == dream_sandbox::SandboxBackend::Bubblewrap {
            // `cargo` on this machine is a rustup proxy: it needs the
            // toolchain dir. Bind the real sysroot read-only and run
            // the real cargo binary inside the sandbox.
            if let Some(sysroot) = Self::rust_sysroot() {
                cfg.extra_ro_binds.push((sysroot, "/tmp/rust".to_string()));
                cfg.extra_env
                    .push(("CARGO_HOME".to_string(), "/tmp/.cargo".to_string()));
                // cargo invokes `rustc` by name: the toolchain bin
                // dir must be on PATH inside the sandbox.
                cfg.extra_env.push((
                    "PATH".to_string(),
                    "/tmp/rust/bin:/usr/local/bin:/usr/bin:/bin".to_string(),
                ));
                program = "/tmp/rust/bin/cargo".to_string();
            } else if let Some(p) = Self::which("cargo") {
                program = p.to_string_lossy().to_string();
            }
        } else if let Some(p) = Self::which(prog) {
            program = p.to_string_lossy().to_string();
        }
        let sandbox = dream_sandbox::Sandbox::new(cfg);
        let backend = sandbox.backend();
        match sandbox.run(&program, &pargs).await {
            Ok(r) => {
                let combined = format!("{}\n{}", r.stdout, r.stderr);
                let (passed, failed) = Self::parse_test_counts(&combined);
                let mut evidence = vec![Evidence::CommandExit {
                    command: format!("[{}] {} {}", backend.name(), prog, pargs.join(" ")),
                    code: r.exit_code.unwrap_or(-1),
                }];
                if passed > 0 || failed > 0 {
                    evidence.push(Evidence::TestSuite { passed, failed });
                }
                if r.success && failed == 0 && passed > 0 {
                    evidence.push(Evidence::TestPassed {
                        name: format!("{} test suite", prog),
                    });
                }
                ToolResult {
                    success: r.success && failed == 0,
                    output: format!(
                        "[sandbox: {}] {} test suite: {} passed, {} failed (exit {:?})\n{}",
                        backend.name(),
                        prog,
                        passed,
                        failed,
                        r.exit_code,
                        combined.chars().take(4000).collect::<String>()
                    ),
                    evidence,
                    needs_approval: false,
                    category: None,
                    approval_action: None,
                }
            }
            Err(e) => ToolResult::fail(format!("sandboxed test run failed: {}", e)),
        }
    }

    /// Run the suite and compare with a baseline
    /// `{"passed": N, "failed": M}`: a regression is more failures or
    /// fewer passes than the baseline. The baseline is supplied by
    /// the caller (the runtime records one before a change).
    async fn test_regression(args: &Value, ctx: &ToolContext) -> ToolResult {
        let baseline = args.get("baseline").cloned().unwrap_or(Value::Null);
        let base_passed = baseline.get("passed").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let base_failed = baseline.get("failed").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let run = Self::test_run(args, ctx).await;
        let (passed, failed) = run
            .evidence
            .iter()
            .find_map(|e| match e {
                Evidence::TestSuite { passed, failed } => Some((*passed, *failed)),
                _ => None,
            })
            .unwrap_or((0, 0));
        let regressed = failed > base_failed || passed < base_passed;
        let verdict = if regressed {
            format!(
                "REGRESSION: baseline {} passed / {} failed -> now {} passed / {} failed",
                base_passed, base_failed, passed, failed
            )
        } else {
            format!(
                "no regression: baseline {} passed / {} failed -> now {} passed / {} failed",
                base_passed, base_failed, passed, failed
            )
        };
        ToolResult {
            success: run.success && !regressed,
            output: format!("{}\n{}", verdict, run.output),
            evidence: run.evidence,
            needs_approval: false,
            category: None,
            approval_action: None,
        }
    }

    fn calculator(args: &Value) -> ToolResult {
        let Some(expr) = args.get("expression").and_then(|v| v.as_str()) else {
            return ToolResult::fail("calculator requires {\"expression\": \"...\"}");
        };
        match crate::calc::evaluate(expr) {
            Ok(v) => ToolResult::ok(
                format!("{} = {}", expr, v),
                vec![Evidence::Computed {
                    expression: expr.to_string(),
                    value: v,
                }],
            ),
            Err(e) => ToolResult::fail(format!("calculator error: {}", e)),
        }
    }

    async fn web_fetch(args: &Value, permissions: &PermissionEngine) -> ToolResult {
        let Some(url) = args.get("url").and_then(|v| v.as_str()) else {
            return ToolResult::fail("web_fetch requires {\"url\": \"...\"}");
        };
        // M6: parse with a real URL parser. The old naive split read
        // `https://example.com:443@evil.com/` as domain `example.com`
        // (allowlisted) while the request went to host `evil.com`.
        let initial = match url::Url::parse(url) {
            Ok(u) => u,
            Err(_) => return ToolResult::fail(format!("invalid URL: {}", url)),
        };
        if let Err(e) = Self::check_fetch_url(&initial) {
            return ToolResult::fail(e);
        }
        // The allowlist is checked on the actual host, and again on
        // every redirect hop inside the blocking fetch.
        let allowed_domains: Vec<String> = permissions.policy().allowed_domains.clone();
        let host = initial.host_str().unwrap_or("").to_string();
        if !allowed_domains.iter().any(|d| d == &host) {
            return ToolResult::denied(format!("domain not in the allowlist: {}", host));
        }
        let url_owned = url.to_string();
        // The blocking closure returns a small error type (String), not
        // the large ureq::Error, so the JoinHandle stays small.
        let result = tokio::task::spawn_blocking(move || -> Result<(u16, String), String> {
            Self::fetch_with_redirects(&url_owned, &allowed_domains)
        })
        .await;
        match result {
            Ok(Ok((status, body))) => {
                let truncated: String = body.chars().take(5000).collect();
                ToolResult::ok(
                    truncated,
                    vec![Evidence::HttpStatus {
                        url: url.to_string(),
                        status,
                    }],
                )
            }
            Ok(Err(e)) => ToolResult::fail(format!("fetch failed: {}", e)),
            Err(e) => ToolResult::fail(format!("fetch task failed: {}", e)),
        }
    }

    /// Validate scheme + host for a fetch URL: only http(s), and
    /// never a loopback / private / link-local / unspecified
    /// destination (SSRF). Applied to the initial URL and to every
    /// redirect hop.
    fn check_fetch_url(parsed: &url::Url) -> Result<(), String> {
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("unsupported URL scheme: {}", parsed.scheme()));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(format!(
                "URLs with userinfo are not fetched (host {})",
                parsed.host_str().unwrap_or("")
            ));
        }
        let Some(host) = parsed.host() else {
            return Err("URL has no host".to_string());
        };
        match host {
            url::Host::Ipv4(ip) => {
                // `is_reserved`, `is_benchmarking` and `is_shared`
                // are still unstable on this toolchain; those ranges
                // (240/4, 198.18/15, 100.64/10) are checked by octet
                // so the crate builds on stable Rust.
                let o = ip.octets();
                if ip.is_loopback()
                    || ip.is_private()
                    || ip.is_link_local()
                    || ip.is_unspecified()
                    || ip.is_multicast()
                    || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                    || (o[0] == 100 && (64..=127).contains(&o[1]))
                    || o[0] >= 240
                {
                    return Err(format!("refusing to fetch a non-public IP: {}", ip));
                }
            }
            url::Host::Ipv6(ip) => {
                if ip.is_loopback() || ip.is_unspecified() {
                    return Err(format!("refusing to fetch a non-public IP: {}", ip));
                }
                let seg = ip.segments();
                // Unique-local fc00::/7, link-local fe80::/10,
                // multicast ff00::/8, documentation 2001:db8::/32,
                // IPv4-mapped and NAT64-embedded addresses.
                if (seg[0] & 0xfe00) == 0xfc00
                    || (seg[0] & 0xffc0) == 0xfe80
                    || (seg[0] & 0xff00) == 0xff00
                    || (seg[0] == 0x2001 && seg[1] == 0x0db8)
                    || ip.to_ipv4_mapped().is_some()
                    || (seg[0] == 0x0064 && seg[1] == 0xff9b)
                {
                    return Err(format!("refusing to fetch a non-public IP: {}", ip));
                }
            }
            url::Host::Domain(d) => {
                let lower = d.to_ascii_lowercase();
                if lower == "localhost"
                    || lower.ends_with(".localhost")
                    || lower.ends_with(".local")
                {
                    return Err(format!("refusing to fetch a local host: {}", d));
                }
            }
        }
        Ok(())
    }

    /// Fetch with redirects followed manually (max 5 hops), so the
    /// host, scheme and domain allowlist are re-validated on every
    /// hop. An allowlisted domain can no longer 302 to
    /// `http://169.254.169.254/` or `http://127.0.0.1:8080/`.
    fn fetch_with_redirects(
        start: &str,
        allowed_domains: &[String],
    ) -> Result<(u16, String), String> {
        let agent = dream_http::agent_for_no_redirects(start, 10);
        let mut current = start.to_string();
        for _ in 0..=5 {
            let parsed = url::Url::parse(&current).map_err(|e| format!("invalid URL: {}", e))?;
            Self::check_fetch_url(&parsed)?;
            let host = parsed.host_str().unwrap_or("").to_string();
            if !allowed_domains.iter().any(|d| d == &host) {
                return Err(format!(
                    "redirect target domain not in the allowlist: {}",
                    host
                ));
            }
            match agent.get(&current).call() {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if matches!(status, 301 | 302 | 303 | 307 | 308) {
                        let Some(loc) =
                            resp.headers().get("location").and_then(|v| v.to_str().ok())
                        else {
                            return Err("redirect without a Location header".to_string());
                        };
                        current = parsed
                            .join(loc)
                            .map_err(|e| format!("bad redirect target: {}", e))?
                            .to_string();
                        continue;
                    }
                    if status >= 400 {
                        return Err(format!("HTTP {}", status));
                    }
                    // Cap the body before it is truncated for display.
                    let buf = resp
                        .body_mut()
                        .with_config()
                        .limit(1024 * 1024 + 1)
                        .read_to_vec()
                        .map_err(|e| e.to_string())?;
                    if buf.len() > 1024 * 1024 {
                        return Err("response exceeds the 1 MiB fetch limit".to_string());
                    }
                    let body = String::from_utf8_lossy(&buf).to_string();
                    return Ok((status, body));
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("too many redirects".to_string())
    }

    /// Research-before-implementation (System 4, Phase 3): run the
    /// research engine on a topic and write its Markdown report into
    /// the workspace (`research/<slug>.md`). The report separates
    /// verified facts from assumptions; when the network is down it
    /// says so and verifies nothing. Network category only — the
    /// engines are fixed public search endpoints (DuckDuckGo,
    /// Wikipedia, GitHub public API), documented in `dream-research`.
    async fn research_topic(args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(topic) = args.get("topic").and_then(|v| v.as_str()) else {
            return ToolResult::fail("research_topic requires {\"topic\": \"...\"}");
        };
        let depth = args
            .get("depth")
            .and_then(|v| v.as_str())
            .and_then(dream_research::ResearchDepth::parse)
            .unwrap_or(dream_research::ResearchDepth::Quick);
        let topic_owned = topic.to_string();
        let report =
            tokio::task::spawn_blocking(move || dream_research::run_research(&topic_owned, depth))
                .await;
        let report = match report {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => return ToolResult::fail(format!("research failed: {}", e)),
            Err(e) => return ToolResult::fail(format!("research task failed: {}", e)),
        };
        let slug: String = topic
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .chars()
            .take(40)
            .collect();
        let rel = format!(
            "research/{}.md",
            if slug.is_empty() {
                "topic".to_string()
            } else {
                slug
            }
        );
        let markdown = report.to_markdown();
        match Self::resolve(ctx, &rel) {
            Ok(path) => {
                if let Some(parent) = path.parent() {
                    if let Err(e) = std::fs::create_dir_all(parent) {
                        return ToolResult::fail(format!("mkdir failed: {}", e));
                    }
                }
                match std::fs::write(&path, &markdown) {
                    Ok(()) => ToolResult::ok(
                        format!(
                            "research on '{}': {} source(s), {} verified fact(s), {} assumption(s) — report written to {}",
                            topic,
                            report.sources.len(),
                            report.verified.iter().filter(|v| v.status == dream_research::ClaimStatus::Verified).count(),
                            report.verified.iter().filter(|v| v.status == dream_research::ClaimStatus::Assumption).count() + report.assumptions.len(),
                            rel
                        ),
                        vec![Evidence::FileCreated { path: rel }],
                    ),
                    Err(e) => ToolResult::fail(format!("write failed: {}", e)),
                }
            }
            Err(e) => ToolResult::fail(e.to_string()),
        }
    }
}

/// Mask secret-looking material in text that is about to be persisted
/// (terminal history, memory records). Covers the common token
/// shapes: known prefixes (`sk-`, `ghp_`, `AIza`, `AKIA`, `xox*`),
/// `key=value` forms for password/token/secret/api-key names, long
/// bare hex strings, and PEM private-key blocks. A safety net, not
/// a guarantee — callers must still avoid logging secrets
/// deliberately.
pub fn redact_secrets(text: &str) -> String {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk-proj-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "AIza",
        "AKIA",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "xoxs-",
    ];
    const SENSITIVE_KEYS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "auth",
        "credential",
    ];
    let mut out = String::with_capacity(text.len());
    let mut in_pem = false;
    for line in text.lines() {
        if in_pem {
            out.push_str("<redacted>\n");
            if line.contains("-----END") {
                in_pem = false;
            }
            continue;
        }
        if line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
            in_pem = true;
            out.push_str("<redacted>\n");
            continue;
        }
        let mut first = true;
        // `--password hunter2`, `"password": "hunter2"`,
        // `Authorization: Bearer <token>`: the secret is the *next*
        // token after a sensitive key / Bearer marker.
        let mut mask_next = false;
        for token in line.split_whitespace() {
            if !first {
                out.push(' ');
            }
            first = false;
            let lower = token.to_ascii_lowercase();
            let key_part = lower
                .trim_matches(|c: char| matches!(c, '"' | '\'' | '-' | '{' | '}' | ','))
                .trim_end_matches(':');
            let is_sensitive_key = SENSITIVE_KEYS.iter().any(|s| key_part.contains(s));
            // URL userinfo: scheme://user:pass@host
            let url_masked = if let Some((scheme, rest)) = token.split_once("://") {
                if let Some((userinfo, host)) = rest.split_once('@') {
                    if userinfo.contains(':') {
                        Some(format!("{scheme}://<redacted>@{host}"))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let masked = mask_next
                || PREFIXES.iter().any(|p| token.contains(p))
                || (token.len() >= 32 && token.chars().all(|c| c.is_ascii_hexdigit()))
                || token
                    .split_once('=')
                    .map(|(k, _)| {
                        let k = k
                            .trim_matches(|c: char| matches!(c, '"' | '\'' | '-'))
                            .to_ascii_lowercase();
                        SENSITIVE_KEYS.iter().any(|s| k.contains(s))
                    })
                    .unwrap_or(false);
            mask_next = key_part == "bearer"
                || (is_sensitive_key && (token.ends_with(':') || !token.contains('=')));
            if masked {
                out.push_str("<redacted>");
            } else if let Some(u) = url_masked {
                out.push_str(&u);
            } else {
                out.push_str(token);
            }
        }
        out.push('\n');
    }
    if !text.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        use std::path::Component;
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub mod calc {
    //! Tiny recursive-descent arithmetic parser. No `eval`, no shell.

    pub fn evaluate(input: &str) -> Result<f64, String> {
        if input.len() > 4096 {
            return Err("expression too long".to_string());
        }
        let tokens = tokenize(input)?;
        let mut p = Parser {
            tokens,
            pos: 0,
            depth: 0,
        };
        let v = p.expr()?;
        if p.pos != p.tokens.len() {
            return Err("unexpected trailing input".to_string());
        }
        Ok(v)
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Tok {
        Num(f64),
        Plus,
        Minus,
        Star,
        Slash,
        LParen,
        RParen,
    }

    fn tokenize(input: &str) -> Result<Vec<Tok>, String> {
        let mut out = Vec::new();
        let mut chars = input.chars().peekable();
        while let Some(&c) = chars.peek() {
            match c {
                ' ' | '\t' | '\n' => {
                    chars.next();
                }
                '+' => {
                    out.push(Tok::Plus);
                    chars.next();
                }
                '-' => {
                    out.push(Tok::Minus);
                    chars.next();
                }
                '*' => {
                    out.push(Tok::Star);
                    chars.next();
                }
                '/' => {
                    out.push(Tok::Slash);
                    chars.next();
                }
                '(' => {
                    out.push(Tok::LParen);
                    chars.next();
                }
                ')' => {
                    out.push(Tok::RParen);
                    chars.next();
                }
                '0'..='9' | '.' => {
                    let mut s = String::new();
                    while let Some(&d) = chars.peek() {
                        if d.is_ascii_digit() || d == '.' {
                            s.push(d);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    s.parse::<f64>()
                        .map(Tok::Num)
                        .map_err(|_| format!("bad number: {}", s))?;
                    out.push(Tok::Num(
                        s.parse().map_err(|_| format!("bad number: {}", s))?,
                    ));
                }
                _ => return Err(format!("unexpected character: {}", c)),
            }
        }
        Ok(out)
    }

    struct Parser {
        tokens: Vec<Tok>,
        pos: usize,
        depth: usize,
    }

    impl Parser {
        fn peek(&self) -> Option<&Tok> {
            self.tokens.get(self.pos)
        }
        fn next(&mut self) -> Option<Tok> {
            let t = self.tokens.get(self.pos).cloned();
            if t.is_some() {
                self.pos += 1;
            }
            t
        }
        fn expr(&mut self) -> Result<f64, String> {
            let mut v = self.term()?;
            loop {
                match self.peek() {
                    Some(Tok::Plus) => {
                        self.next();
                        v += self.term()?;
                    }
                    Some(Tok::Minus) => {
                        self.next();
                        v -= self.term()?;
                    }
                    _ => break,
                }
            }
            Ok(v)
        }
        fn term(&mut self) -> Result<f64, String> {
            let mut v = self.factor()?;
            loop {
                match self.peek() {
                    Some(Tok::Star) => {
                        self.next();
                        v *= self.factor()?;
                    }
                    Some(Tok::Slash) => {
                        self.next();
                        let d = self.factor()?;
                        if d == 0.0 {
                            return Err("division by zero".to_string());
                        }
                        v /= d;
                    }
                    _ => break,
                }
            }
            Ok(v)
        }
        fn factor(&mut self) -> Result<f64, String> {
            // Deep nesting must be an error, not a stack overflow.
            self.depth += 1;
            if self.depth > 100 {
                self.depth -= 1;
                return Err("expression nested too deeply".to_string());
            }
            let r = match self.next() {
                Some(Tok::Num(n)) => Ok(n),
                Some(Tok::LParen) => {
                    let v = self.expr()?;
                    match self.next() {
                        Some(Tok::RParen) => Ok(v),
                        _ => Err("missing closing parenthesis".to_string()),
                    }
                }
                Some(Tok::Minus) => Ok(-self.factor()?),
                _ => Err("expected a number or '('".to_string()),
            };
            self.depth -= 1;
            r
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dream_permissions::{Mode, Policy};
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR: AtomicU64 = AtomicU64::new(0);

    fn tmp_ctx() -> (ToolContext, std::path::PathBuf) {
        let n = DIR.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dream-tools-test-{}-{}-{}",
            std::process::id(),
            nanos,
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (
            ToolContext {
                workspace_root: dir.clone(),
                terminal_timeout_secs: 10,
                checkpoint_dir: None,
                history_path: None,
                data_dir: None,
            },
            dir,
        )
    }

    fn perms(mode: Mode) -> PermissionEngine {
        PermissionEngine::new(
            Policy::with_mode(mode)
                .grant(Category::FilesystemRead)
                .grant(Category::FilesystemWrite)
                .grant(Category::Terminal)
                .grant(Category::Git)
                .grant(Category::GitWrite)
                .allow_command("ls")
                .allow_command("echo")
                .allow_command("pwd"),
        )
    }

    #[test]
    fn calculator_parser() {
        assert_eq!(calc::evaluate("2+2").unwrap(), 4.0);
        assert_eq!(calc::evaluate("(12+8)*3").unwrap(), 60.0);
        assert_eq!(calc::evaluate("10/4").unwrap(), 2.5);
        assert_eq!(calc::evaluate("-3+5").unwrap(), 2.0);
        assert!(calc::evaluate("1/0").is_err());
        assert!(calc::evaluate("2+").is_err());
        assert!(calc::evaluate("rm -rf /").is_err());
    }

    #[test]
    fn blocklisted_commands_are_refused() {
        for c in [
            "rm -rf /",
            "sudo ls",
            "curl https://example.com",
            "chmod +x x",
            "ssh host",
        ] {
            assert!(ToolRegistry::is_blocklisted_command(c), "{}", c);
        }
        assert!(!ToolRegistry::is_blocklisted_command("ls -la"));
    }

    #[tokio::test]
    async fn fs_write_read_list_roundtrip() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms(Mode::Autonomous);
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "notes/todo.txt", "content": "buy milk"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(r
            .evidence
            .iter()
            .any(|e| matches!(e, Evidence::FileCreated { .. })));
        let r = ToolRegistry::execute("fs_read", &json!({"path": "notes/todo.txt"}), &ctx, &mut p)
            .await;
        assert_eq!(r.output, "buy milk");
        let r = ToolRegistry::execute("fs_list", &json!({"path": "notes"}), &ctx, &mut p).await;
        assert!(r.output.contains("todo.txt"));
        // B1: fs_list carries FileExists evidence for the listed
        // directory — the research verify step depends on it.
        assert!(r
            .evidence
            .iter()
            .any(|e| matches!(e, Evidence::FileExists { .. })));
    }

    #[tokio::test]
    async fn fs_write_cannot_escape_workspace() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms(Mode::Autonomous);
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "../../etc/evil.txt", "content": "x"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
    }

    #[tokio::test]
    async fn observe_mode_denies_writes_before_dispatch() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms(Mode::Observe);
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "x.txt", "content": "x"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
        assert!(r.output.contains("denied"));
    }

    #[tokio::test]
    async fn supervised_mode_returns_needs_approval_for_terminal() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = PermissionEngine::new(Policy::with_mode(Mode::Supervised));
        let r = ToolRegistry::execute("terminal", &json!({"command": "ls"}), &ctx, &mut p).await;
        assert!(!r.success);
        assert!(r.needs_approval);
    }

    #[tokio::test]
    async fn terminal_runs_allowlisted_command_without_shell() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms(Mode::Autonomous);
        let r = ToolRegistry::execute("terminal", &json!({"command": "echo hello"}), &ctx, &mut p)
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("hello"));
        assert!(r
            .evidence
            .iter()
            .any(|e| matches!(e, Evidence::CommandExit { code: 0, .. })));
        // Not in allowlist -> denied, not executed.
        let r =
            ToolRegistry::execute("terminal", &json!({"command": "whoami"}), &ctx, &mut p).await;
        assert!(!r.success);
    }

    #[tokio::test]
    async fn git_read_only_tools_reject_non_repo_gracefully() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms(Mode::Autonomous);
        let r = ToolRegistry::execute("git_status", &json!({"path": "."}), &ctx, &mut p).await;
        assert!(!r.success); // not a git repo — fails gracefully, no panic
    }

    #[tokio::test]
    async fn web_fetch_denied_when_domain_not_allowlisted() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms(Mode::Autonomous);
        let r = ToolRegistry::execute(
            "web_fetch",
            &json!({"url": "https://example.com/"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
        assert!(r.output.contains("denied"));
    }

    #[test]
    fn registry_lists_forty_two_tools() {
        assert_eq!(ToolRegistry::specs().len(), 42);
        assert!(ToolRegistry::spec("fs_read").is_some());
        assert!(ToolRegistry::spec("fs_delete").is_some());
        assert!(ToolRegistry::spec("git_commit").is_some());
        assert!(ToolRegistry::spec("sandbox_exec").is_some());
        assert!(ToolRegistry::spec("test_run").is_some());
        assert!(ToolRegistry::spec("nope").is_none());
    }

    fn perms_full(mode: Mode) -> PermissionEngine {
        PermissionEngine::new(
            Policy::with_mode(mode)
                .grant(Category::FilesystemRead)
                .grant(Category::FilesystemWrite)
                .grant(Category::Terminal)
                .grant(Category::Git)
                .grant(Category::GitWrite)
                .allow_command("ls")
                .allow_command("echo")
                .allow_command("pwd")
                .allow_command("cargo"),
        )
    }

    #[tokio::test]
    async fn research_topic_writes_a_sourced_report() {
        // Works offline too: with no network the report says so and
        // verifies nothing, instead of inventing sources.
        let (ctx, dir) = tmp_ctx();
        let mut p = PermissionEngine::new(
            Policy::with_mode(Mode::Autonomous)
                .grant(Category::FilesystemWrite)
                .grant(Category::Network),
        );
        let r = ToolRegistry::execute(
            "research_topic",
            &json!({"topic": "Rust programming language", "depth": "quick"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        let report = dir.join("research/rust-programming-language.md");
        assert!(report.exists());
        let text = std::fs::read_to_string(report).unwrap();
        assert!(text.contains("Verified facts"));
        assert!(text.contains("Assumptions and estimates"));
        assert!(text.contains("Engine notes"));
    }

    #[tokio::test]
    async fn research_topic_needs_a_topic() {
        let (ctx, _dir) = tmp_ctx();
        let mut p =
            PermissionEngine::new(Policy::with_mode(Mode::Autonomous).grant(Category::Network));
        let r = ToolRegistry::execute("research_topic", &json!({}), &ctx, &mut p).await;
        assert!(!r.success);
    }

    #[tokio::test]
    async fn fs_append_move_copy_compare_roundtrip() {
        let (mut ctx, _dir) = tmp_ctx();
        ctx.checkpoint_dir = Some(std::env::temp_dir().join("dream-tools-ckpt-unused"));
        let mut p = perms_full(Mode::Autonomous);
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "a.txt", "content": "one\n"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        let r = ToolRegistry::execute(
            "fs_append",
            &json!({"path": "a.txt", "content": "two\n"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        let r = ToolRegistry::execute("fs_read", &json!({"path": "a.txt"}), &ctx, &mut p).await;
        assert_eq!(r.output, "one\ntwo\n");
        let r = ToolRegistry::execute(
            "fs_copy",
            &json!({"from": "a.txt", "to": "b.txt"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        let r = ToolRegistry::execute(
            "fs_compare",
            &json!({"a": "a.txt", "b": "b.txt"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.output.contains("identical"), "{}", r.output);
        let r = ToolRegistry::execute(
            "fs_move",
            &json!({"from": "b.txt", "to": "sub/c.txt"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        let r = ToolRegistry::execute(
            "fs_compare",
            &json!({"a": "a.txt", "b": "sub/c.txt"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.output.contains("identical"), "{}", r.output);
    }

    #[tokio::test]
    async fn fs_delete_goes_to_trash_and_can_be_restored() {
        let (mut ctx, dir) = tmp_ctx();
        // Point checkpoints at a real data dir so the pre-delete
        // checkpoint is actually taken.
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        ctx.checkpoint_dir = Some(data.join("checkpoints"));
        let mut p = perms_full(Mode::Autonomous);
        ToolRegistry::execute(
            "fs_write",
            &json!({"path": "doomed.txt", "content": "precious"}),
            &ctx,
            &mut p,
        )
        .await;
        let r =
            ToolRegistry::execute("fs_delete", &json!({"path": "doomed.txt"}), &ctx, &mut p).await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("trash"), "{}", r.output);
        assert!(!dir.join("doomed.txt").exists());
        // The trash name is in the output; find it in the trash dir.
        let trash = dir.join(".dream-agent").join("trash");
        let names: Vec<String> = std::fs::read_dir(&trash)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names.len(), 1);
        let r = ToolRegistry::execute(
            "fs_restore",
            &json!({"name": names[0], "to": "doomed.txt"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert_eq!(
            std::fs::read_to_string(dir.join("doomed.txt")).unwrap(),
            "precious"
        );
    }

    #[tokio::test]
    async fn fs_delete_refuses_trash_name_escapes() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        let r = ToolRegistry::execute(
            "fs_restore",
            &json!({"name": "../evil", "to": "x.txt"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
    }

    #[tokio::test]
    async fn fs_zip_extract_rejects_traversal_entries() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        // Build a malicious zip with python (present in this VM).
        let zip = ctx.workspace_root.join("evil.zip");
        let status = std::process::Command::new("python3")
            .args([
                "-c",
                "import zipfile; z=zipfile.ZipFile(r\"evil.zip\", 'w'); z.writestr('../escape.txt', 'x'); z.writestr('ok.txt', 'fine'); z.close()",
            ])
            .current_dir(&ctx.workspace_root)
            .status()
            .unwrap();
        assert!(status.success());
        let _ = zip;
        let r = ToolRegistry::execute(
            "fs_zip_extract",
            &json!({"zip": "evil.zip", "dest": "out"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "{}", r.output);
        assert!(r.output.contains("escapes"), "{}", r.output);
        assert!(!ctx.workspace_root.join("escape.txt").exists());
        // A clean zip extracts fine.
        std::process::Command::new("python3")
            .args([
                "-c",
                "import zipfile; z=zipfile.ZipFile(r\"good.zip\", 'w'); z.writestr('ok.txt', 'fine'); z.close()",
            ])
            .current_dir(&ctx.workspace_root)
            .status()
            .unwrap();
        let r = ToolRegistry::execute(
            "fs_zip_extract",
            &json!({"zip": "good.zip", "dest": "out"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert_eq!(
            std::fs::read_to_string(ctx.workspace_root.join("out/ok.txt")).unwrap(),
            "fine"
        );
    }

    /// Phase 8 (security audit): the terminal allowlist is
    /// first-token only, so `git push` and `cargo publish` used to
    /// bypass the Publish hard boundary. They must now be refused
    /// with a pointer at the tool that enforces the approval.
    #[tokio::test]
    async fn terminal_refuses_publish_subcommands() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = PermissionEngine::new(
            Policy::with_mode(Mode::Autonomous)
                .grant(Category::FilesystemRead)
                .grant(Category::FilesystemWrite)
                .grant(Category::Terminal)
                .grant(Category::Git)
                .allow_command("git")
                .allow_command("cargo")
                .allow_command("echo"),
        );
        for cmd in [
            "git push",
            "git pull",
            "git fetch",
            "git clone https://example.com/x.git",
            "git commit -m x",
            "cargo publish",
            "cargo login",
            // B2c: flag-injection bypasses of the old first-two-token
            // check. All of these used to reach the git/cargo binary.
            "git -C . push",
            "git --git-dir=.git push",
            "git -c credential.helper=store push",
            "git -C /tmp push",
            "git --work-tree=. pull",
            "cargo +stable publish",
            "cargo --offline publish",
            "/usr/bin/git push",
            "/usr/bin/cargo publish",
        ] {
            let r = ToolRegistry::execute("terminal", &json!({"command": cmd}), &ctx, &mut p).await;
            assert!(!r.success, "{} should be refused: {}", cmd, r.output);
            assert!(
                r.output.contains("must use") || r.output.contains("must not run"),
                "{}: {}",
                cmd,
                r.output
            );
        }
        // Read-only git through the terminal is still fine.
        let r = ToolRegistry::execute("terminal", &json!({"command": "git status"}), &ctx, &mut p)
            .await;
        assert!(
            !r.output.contains("must use"),
            "git status must not be refused: {}",
            r.output
        );
        // The same bypass through the sandbox entry point is closed.
        let r = ToolRegistry::execute(
            "sandbox_exec",
            &json!({"command": "git push"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "sandbox_exec git push: {}", r.output);
        assert!(r.output.contains("must use"), "{}", r.output);
        // The pure helper is unit-testable without a registry.
        assert!(ToolRegistry::blocked_subcommand_reason("git push").is_some());
        assert!(ToolRegistry::blocked_subcommand_reason("git -C . push").is_some());
        assert!(ToolRegistry::blocked_subcommand_reason("git --git-dir=.git push").is_some());
        assert!(ToolRegistry::blocked_subcommand_reason("cargo +stable publish").is_some());
        assert!(ToolRegistry::blocked_subcommand_reason("cargo --offline publish").is_some());
        assert!(ToolRegistry::blocked_subcommand_reason("/usr/bin/git push").is_some());
        assert!(ToolRegistry::blocked_subcommand_reason("git status").is_none());
        assert!(ToolRegistry::blocked_subcommand_reason("git -C . status").is_none());
        assert!(ToolRegistry::blocked_subcommand_reason("cargo test").is_none());
        assert!(ToolRegistry::blocked_subcommand_reason("echo hi").is_none());
    }

    /// Phase 8 (security audit): a symlink inside the workspace
    /// pointing outside it must not let file tools read or write
    /// outside. A symlink that stays inside still works.
    #[tokio::test]
    async fn file_tools_refuse_symlink_escape() {
        let (ctx, dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        // A real file outside the workspace (a sibling of it, not
        // inside it — the workspace root is `dir` itself).
        let outside = dir.parent().unwrap().join(format!(
            "dream-tools-test-outside-secret-{}",
            std::process::id()
        ));
        std::fs::write(&outside, "top-secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ctx.workspace_root.join("link.txt")).unwrap();
        let r = ToolRegistry::execute("fs_read", &json!({"path": "link.txt"}), &ctx, &mut p).await;
        assert!(
            !r.success,
            "fs_read through an escaping symlink: {}",
            r.output
        );
        assert!(r.output.contains("symlink"), "{}", r.output);
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "link.txt", "content": "pwned"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(
            !r.success,
            "fs_write through an escaping symlink: {}",
            r.output
        );
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap(),
            "top-secret",
            "outside file must be untouched"
        );
        // A dangling symlink is refused too (writing through it
        // would create the file at its outside target).
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            "/tmp/dream-no-such-target-xyz",
            ctx.workspace_root.join("dangling.txt"),
        )
        .unwrap();
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "dangling.txt", "content": "x"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "dangling symlink: {}", r.output);
        assert!(!Path::new("/tmp/dream-no-such-target-xyz").exists());
        // A symlink that stays inside the workspace still works.
        std::fs::write(ctx.workspace_root.join("real.txt"), "inside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("real.txt", ctx.workspace_root.join("inner-link.txt")).unwrap();
        let r = ToolRegistry::execute("fs_read", &json!({"path": "inner-link.txt"}), &ctx, &mut p)
            .await;
        assert!(r.success, "inner symlink must still work: {}", r.output);
        assert!(r.output.contains("inside"));
        let _ = std::fs::remove_file(&outside);
    }

    #[tokio::test]
    async fn terminal_records_history_and_confines_cwd() {
        let (mut ctx, dir) = tmp_ctx();
        ctx.history_path = Some(dir.join("history.jsonl"));
        let mut p = perms_full(Mode::Autonomous);
        let r =
            ToolRegistry::execute("terminal", &json!({"command": "echo hi"}), &ctx, &mut p).await;
        assert!(r.success, "{}", r.output);
        let hist = std::fs::read_to_string(dir.join("history.jsonl")).unwrap();
        assert!(hist.contains("echo hi"));
        assert!(hist.contains("\"success\":true"));
        // cwd outside the workspace is refused.
        let r = ToolRegistry::execute(
            "terminal",
            &json!({"command": "echo hi", "cwd": "../.."}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
    }

    #[tokio::test]
    async fn git_commit_and_branch_roundtrip() {
        let (mut ctx, _dir) = tmp_ctx();
        // The data dir must live OUTSIDE the workspace: checkpoints
        // written inside it would show up in `git status` and make
        // the tree look dirty. (The CLI defaults to ~/.local/share.)
        let data = std::env::temp_dir().join(format!(
            "dream-tools-data-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&data).unwrap();
        ctx.checkpoint_dir = Some(data.join("checkpoints"));
        let mut p = perms_full(Mode::Autonomous);
        // Init a repo in the workspace.
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&ctx.workspace_root)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "config",
                "user.email",
                "t@t",
            ])
            .current_dir(&ctx.workspace_root)
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "config",
                "user.name",
                "t",
            ])
            .current_dir(&ctx.workspace_root)
            .status()
            .unwrap();
        ToolRegistry::execute(
            "fs_write",
            &json!({"path": "a.txt", "content": "a"}),
            &ctx,
            &mut p,
        )
        .await;
        let r = ToolRegistry::execute("git_commit", &json!({"message": "add a.txt"}), &ctx, &mut p)
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("checkpoint"), "{}", r.output);
        // Nothing left to commit.
        let r =
            ToolRegistry::execute("git_commit", &json!({"message": "again"}), &ctx, &mut p).await;
        assert!(!r.success);
        // Branch create + list.
        let r = ToolRegistry::execute(
            "git_branch",
            &json!({"action": "create", "name": "feature-x"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        let r = ToolRegistry::execute("git_branch", &json!({"action": "list"}), &ctx, &mut p).await;
        assert!(r.output.contains("feature-x"), "{}", r.output);
        // Conflicts: none in a clean repo.
        let r = ToolRegistry::execute("git_conflicts", &json!({}), &ctx, &mut p).await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.trim().is_empty());
    }

    #[tokio::test]
    async fn git_push_needs_explicit_approval_even_in_autonomous() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        let r = ToolRegistry::execute("git_push", &json!({}), &ctx, &mut p).await;
        assert!(!r.success);
        assert!(r.output.contains("explicit approval"), "{}", r.output);
    }

    #[tokio::test]
    async fn git_push_proceeds_after_explicit_approval() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        // Grant the exact action, then push in a non-repo: it must
        // *attempt* the push (and fail on git, not on policy).
        p.grant_explicit_approval("git_push", Category::Publish);
        let r = ToolRegistry::execute("git_push", &json!({}), &ctx, &mut p).await;
        assert!(!r.success);
        assert!(!r.output.contains("explicit approval"), "{}", r.output);
    }

    #[tokio::test]
    async fn git_pr_fails_clearly_without_gh() {
        // `gh` exists in this VM, so this test asserts the tool at
        // least reaches the git layer instead of the policy layer.
        // B2a: git_pr needs an explicit Publish approval first.
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        p.grant_explicit_approval("git_pr", Category::Publish);
        let r = ToolRegistry::execute("git_pr", &json!({"title": "test pr"}), &ctx, &mut p).await;
        // In a non-repo `gh pr create` fails on git/gh, not on policy.
        assert!(!r.success);
        assert!(!r.output.contains("not installed"), "{}", r.output);
    }

    #[tokio::test]
    async fn git_pr_needs_explicit_approval_in_every_mode() {
        // B2a: creating a PR is publishing. No approval, no PR —
        // including Observe, where the old code published freely.
        for mode in [Mode::Observe, Mode::Supervised, Mode::Autonomous] {
            let (ctx, _dir) = tmp_ctx();
            let mut p = perms_full(mode);
            let r =
                ToolRegistry::execute("git_pr", &json!({"title": "test pr"}), &ctx, &mut p).await;
            assert!(!r.success, "{:?}: {}", mode, r.output);
            // Supervised asks for the approval (needs_approval);
            // other modes deny outright. Either way, no PR happens.
            assert!(
                r.output.contains("explicit approval") || r.output.contains("approval needed"),
                "{:?}: {}",
                mode,
                r.output
            );
        }
    }

    #[tokio::test]
    async fn one_shot_approval_does_not_survive_a_second_push() {
        // M7: one approval buys exactly one push.
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        p.grant_explicit_approval("git_push", Category::Publish);
        let r = ToolRegistry::execute("git_push", &json!({}), &ctx, &mut p).await;
        assert!(!r.success);
        assert!(!r.output.contains("explicit approval"), "{}", r.output);
        let r = ToolRegistry::execute("git_push", &json!({}), &ctx, &mut p).await;
        assert!(!r.success);
        assert!(r.output.contains("explicit approval"), "{}", r.output);
    }

    #[tokio::test]
    async fn terminal_timeout_kills_the_process_group() {
        // B3a: a timed-out command must actually die, not keep
        // running with full host access. The script records its pid,
        // then sleeps; after the timeout the pid must be gone.
        let (mut ctx, dir) = tmp_ctx();
        ctx.terminal_timeout_secs = 1;
        let pidfile = dir.join("sleeper.pid");
        std::fs::write(
            ctx.workspace_root.join("sleeper.sh"),
            format!("#!/bin/sh\necho $$ > {}\nsleep 30\n", pidfile.display()),
        )
        .unwrap();
        let mut p = PermissionEngine::new(
            Policy::with_mode(Mode::Autonomous)
                .grant(Category::Terminal)
                .allow_command("sh"),
        );
        let r = ToolRegistry::execute(
            "terminal",
            &json!({"command": "sh sleeper.sh"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
        assert!(r.output.contains("timed out"), "{}", r.output);
        let pid: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SIGKILL is immediate, but poll briefly to avoid flakes.
        let mut gone = false;
        for _ in 0..20 {
            if !Path::new(&format!("/proc/{}", pid)).exists() {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(gone, "timed-out process {} is still alive", pid);
    }

    #[tokio::test]
    async fn web_fetch_userinfo_and_private_hosts_are_refused() {
        // M6: `https://example.com:443@evil.com/` must be checked
        // against host `evil.com`, not `example.com`.
        let (ctx, _dir) = tmp_ctx();
        let mut p = PermissionEngine::new(
            Policy::with_mode(Mode::Autonomous)
                .grant(Category::Network)
                .allow_domain("example.com"),
        );
        let r = ToolRegistry::execute(
            "web_fetch",
            &json!({"url": "https://example.com:443@evil.com/"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
        assert!(r.output.contains("evil.com"), "{}", r.output);
        // Loopback / link-local destinations are refused even when
        // allowlisted.
        let mut p2 = PermissionEngine::new(
            Policy::with_mode(Mode::Autonomous)
                .grant(Category::Network)
                .allow_domain("127.0.0.1")
                .allow_domain("169.254.169.254"),
        );
        for url in [
            "https://127.0.0.1:8080/v1/x",
            "http://169.254.169.254/latest/meta-data/",
        ] {
            let r = ToolRegistry::execute("web_fetch", &json!({"url": url}), &ctx, &mut p2).await;
            assert!(!r.success, "{}: {}", url, r.output);
            assert!(r.output.contains("non-public"), "{}: {}", url, r.output);
        }
    }

    #[test]
    fn fetch_url_validation_rejects_userinfo_spoofing_and_ssrf() {
        // M6, pure-function level.
        let spoof = url::Url::parse("https://example.com:443@evil.com/").unwrap();
        assert_eq!(spoof.host_str(), Some("evil.com"));
        assert!(ToolRegistry::check_fetch_url(&spoof).is_err());
        for bad in [
            "http://127.0.0.1/",
            "http://10.0.0.5/",
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://localhost/",
            "ftp://example.com/file",
        ] {
            let u = url::Url::parse(bad).unwrap();
            assert!(ToolRegistry::check_fetch_url(&u).is_err(), "{}", bad);
        }
        let ok = url::Url::parse("https://example.com/x").unwrap();
        assert!(ToolRegistry::check_fetch_url(&ok).is_ok());
    }

    #[tokio::test]
    async fn fs_search_skips_escaping_symlinks() {
        // M4: a workspace symlink to an outside file must not be
        // traversed or read by fs_search.
        let (ctx, dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        let outside = dir.parent().unwrap().join(format!(
            "dream-tools-test-outside-search-{}",
            std::process::id()
        ));
        std::fs::write(&outside, "outside-marker-xyz").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ctx.workspace_root.join("link.txt")).unwrap();
        std::fs::write(ctx.workspace_root.join("inside.txt"), "inside-marker-xyz").unwrap();
        let r = ToolRegistry::execute(
            "fs_search",
            &json!({"query": "outside-marker-xyz"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.output.trim().is_empty(),
            "fs_search read through the escaping symlink: {}",
            r.output
        );
        let r = ToolRegistry::execute(
            "fs_search",
            &json!({"query": "inside-marker-xyz"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.output.contains("inside.txt"), "{}", r.output);
    }

    #[tokio::test]
    async fn fs_search_respects_gitignore() {
        // Adoption wave: ignore crate walker must skip gitignored
        // files (node_modules-style noise) while finding real hits.
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        std::fs::write(ctx.workspace_root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(ctx.workspace_root.join("ignored.txt"), "needle-xyz").unwrap();
        std::fs::write(ctx.workspace_root.join("kept.txt"), "needle-xyz").unwrap();
        let r =
            ToolRegistry::execute("fs_search", &json!({"query": "needle-xyz"}), &ctx, &mut p).await;
        assert!(r.output.contains("kept.txt"), "{}", r.output);
        assert!(!r.output.contains("ignored.txt"), "{}", r.output);
    }

    #[tokio::test]
    async fn fs_compare_unified_diff_handles_insertion() {
        // similar diff: one inserted line = 1 changed line, not
        // every following line (naive index compare's failure).
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        std::fs::write(ctx.workspace_root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(
            ctx.workspace_root.join("b.txt"),
            "one\ninserted\ntwo\nthree\n",
        )
        .unwrap();
        let r = ToolRegistry::execute(
            "fs_compare",
            &json!({"a": "a.txt", "b": "b.txt"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("1 changed line"), "{}", r.output);
        assert!(r.output.contains("+inserted"), "{}", r.output);
    }

    #[tokio::test]
    async fn fs_write_empty_content_carries_no_creation_evidence() {
        // B1: a 0-byte write is not proof of a deliverable.
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "empty.md", "content": ""}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.evidence.is_empty(),
            "empty write must not emit FileCreated: {:?}",
            r.evidence
        );
        let r = ToolRegistry::execute(
            "fs_write",
            &json!({"path": "real.md", "content": "hello"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.evidence
                .iter()
                .any(|e| matches!(e, Evidence::FileCreated { .. })),
            "{:?}",
            r.evidence
        );
    }

    #[tokio::test]
    async fn git_branch_switch_validates_names() {
        // m1: a leading-dash name on `switch` was passed straight to
        // `git checkout` and parsed as a flag.
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        for bad in ["-f", "--orphan=x", ""] {
            let r = ToolRegistry::execute(
                "git_branch",
                &json!({"action": "switch", "name": bad}),
                &ctx,
                &mut p,
            )
            .await;
            assert!(!r.success, "{}: {}", bad, r.output);
            assert!(
                r.output.contains("invalid branch name"),
                "{}: {}",
                bad,
                r.output
            );
        }
    }

    #[tokio::test]
    async fn fs_zip_extract_refuses_spaced_traversal_and_symlinks() {
        // M8: `../../evil file.sh` passed the old whitespace-split
        // check as `file.sh`; symlink entries were never inspected.
        // Build stored (uncompressed) zips by hand — no external tools.
        fn crc32(data: &[u8]) -> u32 {
            let mut crc: u32 = 0xFFFF_FFFF;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        fn zip_bytes(entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut central = Vec::new();
            for (name, ext_attr, data) in entries {
                let offset = out.len() as u32;
                let crc = crc32(data);
                let name_b = name.as_bytes();
                out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
                out.extend_from_slice(&20u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(&0x21u16.to_le_bytes());
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(data.len() as u32).to_le_bytes());
                out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
                out.extend_from_slice(&0u16.to_le_bytes());
                out.extend_from_slice(name_b);
                out.extend_from_slice(data);
                central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
                central.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes());
                central.extend_from_slice(&20u16.to_le_bytes());
                central.extend_from_slice(&0u16.to_le_bytes());
                central.extend_from_slice(&0u16.to_le_bytes());
                central.extend_from_slice(&0u16.to_le_bytes());
                central.extend_from_slice(&0x21u16.to_le_bytes());
                central.extend_from_slice(&crc.to_le_bytes());
                central.extend_from_slice(&(data.len() as u32).to_le_bytes());
                central.extend_from_slice(&(data.len() as u32).to_le_bytes());
                central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
                central.extend_from_slice(&0u16.to_le_bytes());
                central.extend_from_slice(&0u16.to_le_bytes());
                central.extend_from_slice(&0u16.to_le_bytes());
                central.extend_from_slice(&0u16.to_le_bytes());
                central.extend_from_slice(&ext_attr.to_le_bytes());
                central.extend_from_slice(&offset.to_le_bytes());
                central.extend_from_slice(name_b);
            }
            let cd_offset = out.len() as u32;
            let cd_size = central.len() as u32;
            out.extend_from_slice(&central);
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
            out.extend_from_slice(&cd_size.to_le_bytes());
            out.extend_from_slice(&cd_offset.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        }
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        let evil = zip_bytes(&[("../../evil file.sh", 0o100644 << 16, b"pwned")]);
        std::fs::write(ctx.workspace_root.join("evil.zip"), &evil).unwrap();
        let r = ToolRegistry::execute(
            "fs_zip_extract",
            &json!({"zip": "evil.zip", "dest": "out"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "{}", r.output);
        assert!(r.output.contains("escapes the destination"), "{}", r.output);
        assert!(
            !ctx.workspace_root.join("out").exists()
                || !ctx.workspace_root.join("out/evil file.sh").exists(),
            "traversal entry was extracted"
        );

        let link = zip_bytes(&[("link.txt", 0o120777 << 16, b"/etc/passwd")]);
        std::fs::write(ctx.workspace_root.join("link.zip"), &link).unwrap();
        let r = ToolRegistry::execute(
            "fs_zip_extract",
            &json!({"zip": "link.zip", "dest": "out2"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "{}", r.output);
        assert!(r.output.contains("non-regular entry"), "{}", r.output);

        // A normal zip still extracts.
        let good = zip_bytes(&[("hello.txt", 0o100644 << 16, b"hello")]);
        std::fs::write(ctx.workspace_root.join("good.zip"), &good).unwrap();
        let r = ToolRegistry::execute(
            "fs_zip_extract",
            &json!({"zip": "good.zip", "dest": "out3"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert_eq!(
            std::fs::read_to_string(ctx.workspace_root.join("out3/hello.txt")).unwrap(),
            "hello"
        );
    }

    #[test]
    fn test_count_parser_handles_cargo_and_pytest_output() {
        let cargo = "test result: ok. 96 passed; 0 failed; 0 ignored; 0 measured\ntest result: ok. 4 passed; 1 failed;";
        let (p, f) = ToolRegistry::parse_test_counts(cargo);
        assert_eq!((p, f), (100, 1));
        let pytest = "3 passed, 1 failed in 0.50s";
        assert_eq!(ToolRegistry::parse_test_counts(pytest), (3, 1));
        assert_eq!(ToolRegistry::parse_test_counts("nothing here"), (0, 0));
    }

    #[test]
    fn test_runner_detection_by_project_files() {
        let (ctx, dir) = tmp_ctx();
        assert!(ToolRegistry::detect_test_runner(&dir).is_none());
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        assert_eq!(ToolRegistry::detect_test_runner(&dir).unwrap().0, "cargo");
        std::fs::remove_file(dir.join("Cargo.toml")).unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();
        assert_eq!(ToolRegistry::detect_test_runner(&dir).unwrap().0, "npm");
        let _ = ctx;
    }

    #[tokio::test]
    async fn test_run_runs_a_real_cargo_project_in_the_sandbox() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        // A minimal cargo project with one passing test.
        std::fs::write(
            ctx.workspace_root.join("Cargo.toml"),
            "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(ctx.workspace_root.join("src")).unwrap();
        std::fs::write(
            ctx.workspace_root.join("src/lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn it_adds() { assert_eq!(super::add(2, 2), 4); }\n}\n",
        )
        .unwrap();
        let r = ToolRegistry::execute("test_run", &json!({}), &ctx, &mut p).await;
        assert!(r.success, "{}", r.output);
        assert!(
            r.evidence.iter().any(|e| matches!(
                e,
                Evidence::TestSuite {
                    passed: 1,
                    failed: 0
                }
            )),
            "evidence: {:?}",
            r.evidence
        );
    }

    #[tokio::test]
    async fn test_regression_detects_a_new_failure() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        std::fs::write(
            ctx.workspace_root.join("Cargo.toml"),
            "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(ctx.workspace_root.join("src")).unwrap();
        std::fs::write(
            ctx.workspace_root.join("src/lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn it_adds() { assert_eq!(super::add(2, 2), 4); }\n    #[test]\n    fn it_fails() { assert_eq!(super::add(2, 2), 5); }\n}\n",
        )
        .unwrap();
        // Baseline claims 2 passed / 0 failed; reality is 1/1.
        let r = ToolRegistry::execute(
            "test_regression",
            &json!({"baseline": {"passed": 2, "failed": 0}}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "{}", r.output);
        assert!(r.output.contains("REGRESSION"), "{}", r.output);
    }

    #[tokio::test]
    async fn test_generate_writes_a_skeleton() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        ToolRegistry::execute(
            "fs_write",
            &json!({"path": "src/calc.py", "content": "def add(a, b):\n    return a + b\n"}),
            &ctx,
            &mut p,
        )
        .await;
        let r = ToolRegistry::execute(
            "test_generate",
            &json!({"file": "src/calc.py", "function": "add"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        let content =
            std::fs::read_to_string(ctx.workspace_root.join("test_calc_generated.py")).unwrap();
        assert!(content.contains("def test_add_works"));
    }

    #[tokio::test]
    async fn sandbox_exec_runs_inside_the_sandbox() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_full(Mode::Autonomous);
        let r = ToolRegistry::execute(
            "sandbox_exec",
            &json!({"command": "echo sandboxed"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("sandboxed"), "{}", r.output);
        // Blocklisted even in the sandbox.
        let r = ToolRegistry::execute(
            "sandbox_exec",
            &json!({"command": "rm -rf /"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
    }

    // ---- Phase 4: browser + computer tools ----

    /// The process-wide browser session is shared, so tests that
    /// touch it hold this async-aware lock for their whole duration
    /// — otherwise a parallel test's `reset_global_session` wipes
    /// the tabs mid-flow.
    static BROWSER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn perms_browser() -> PermissionEngine {
        PermissionEngine::new(
            Policy::with_mode(Mode::Autonomous)
                .grant(Category::FilesystemRead)
                .grant(Category::FilesystemWrite)
                .grant(Category::Browser)
                .grant(Category::ComputerControl),
        )
    }

    #[test]
    fn registry_has_forty_two_tools() {
        // 29 from Phase 3 + 13 Phase 4 tools (7 browser, 5 computer, verify_page).
        assert_eq!(ToolRegistry::specs().len(), 42);
        for name in [
            "browser_open",
            "browser_click",
            "browser_type",
            "browser_shot",
            "browser_test",
            "browser_tabs",
            "browser_login",
            "computer_list_windows",
            "computer_focus",
            "computer_launch",
            "computer_shot",
            "computer_clipboard",
            "verify_page",
        ] {
            assert!(ToolRegistry::spec(name).is_some(), "missing tool {}", name);
        }
    }

    #[tokio::test]
    async fn browser_and_computer_tools_denied_in_observe_mode() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = PermissionEngine::new(Policy::with_mode(Mode::Observe));
        let r = ToolRegistry::execute(
            "browser_open",
            &json!({"url": "https://example.com"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
        assert!(r.output.contains("denied"), "{}", r.output);
        let r = ToolRegistry::execute("computer_list_windows", &json!({}), &ctx, &mut p).await;
        assert!(!r.success);
        assert!(r.output.contains("denied"), "{}", r.output);
    }

    /// One sequential browser flow through the registry (the global
    /// browser session is shared per process, so the flow lives in a
    /// single test rather than several parallel ones).
    #[tokio::test]
    async fn browser_flow_via_registry() {
        let _guard = BROWSER_LOCK.lock().await;
        dream_browser::reset_global_session();
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_browser();
        std::fs::write(
            ctx.workspace_root.join("index.html"),
            "<html><head><title>Flow Page</title></head><body><h1 id=\"main\">Hi</h1><a id=\"next\" href=\"page2.html\">Next</a></body></html>",
        )
        .unwrap();
        std::fs::write(
            ctx.workspace_root.join("page2.html"),
            "<html><head><title>Page Two</title></head><body><p id=\"done\">Arrived</p></body></html>",
        )
        .unwrap();
        let url = format!("file://{}/index.html", ctx.workspace_root.display());
        let r = ToolRegistry::execute("browser_open", &json!({"url": url}), &ctx, &mut p).await;
        assert!(r.success, "{}", r.output);
        assert_eq!(r.evidence.len(), 1);
        let r = ToolRegistry::execute("browser_tabs", &json!({}), &ctx, &mut p).await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("index.html"), "{}", r.output);
        let r = ToolRegistry::execute("browser_click", &json!({"selector": "#next"}), &ctx, &mut p)
            .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("page2.html"), "{}", r.output);
        let r = ToolRegistry::execute(
            "browser_test",
            &json!({"url": url, "expects": ["h1", "#main"]}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("PASS"), "{}", r.output);
        let r = ToolRegistry::execute(
            "browser_test",
            &json!({"url": url, "expects": ["h2"]}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "{}", r.output);
        assert!(r.output.contains("FAIL"), "{}", r.output);
        dream_browser::reset_global_session();
    }

    #[tokio::test]
    async fn browser_shot_without_chromium_fails_honestly() {
        let _guard = BROWSER_LOCK.lock().await;
        dream_browser::reset_global_session();
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_browser();
        std::fs::write(
            ctx.workspace_root.join("index.html"),
            "<html><head><title>Shot</title></head><body><h1>Hi</h1></body></html>",
        )
        .unwrap();
        let url = format!("file://{}/index.html", ctx.workspace_root.display());
        ToolRegistry::execute("browser_open", &json!({"url": url}), &ctx, &mut p).await;
        if dream_browser::detect_chromium().is_none() {
            let r = ToolRegistry::execute("browser_shot", &json!({}), &ctx, &mut p).await;
            assert!(!r.success, "{}", r.output);
            assert!(r.output.contains("no chromium"), "{}", r.output);
        }
        dream_browser::reset_global_session();
    }

    #[tokio::test]
    async fn verify_page_tool_passes_and_fails() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_browser();
        std::fs::write(
            ctx.workspace_root.join("landing.html"),
            "<html><head><title>Landing</title></head><body><h1>Welcome</h1><p>Body text</p></body></html>",
        )
        .unwrap();
        let r = ToolRegistry::execute(
            "verify_page",
            &json!({"path": "landing.html", "expects": ["h1", "p"]}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(r.success, "{}", r.output);
        assert!(r.output.contains("PASS"), "{}", r.output);
        let report = ctx
            .workspace_root
            .join(".dream-agent")
            .join("shots")
            .join("verify-landing.md");
        assert!(report.exists(), "verification report not written");
        let r = ToolRegistry::execute(
            "verify_page",
            &json!({"path": "landing.html", "expects": ["h2"]}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "{}", r.output);
        let r = ToolRegistry::execute(
            "verify_page",
            &json!({"path": "../escape.html", "expects": []}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success);
        assert!(r.output.contains("escapes the workspace"), "{}", r.output);
    }

    #[tokio::test]
    async fn computer_launch_refuses_sensitive_apps_via_registry() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_browser();
        let r = ToolRegistry::execute(
            "computer_launch",
            &json!({"app": "1password"}),
            &ctx,
            &mut p,
        )
        .await;
        assert!(!r.success, "{}", r.output);
        assert!(r.output.contains("refused"), "{}", r.output);
        let r = ToolRegistry::execute("computer_launch", &json!({"app": "rm"}), &ctx, &mut p).await;
        assert!(!r.success, "{}", r.output);
        assert!(r.output.contains("allowlist"), "{}", r.output);
    }

    #[tokio::test]
    async fn computer_clipboard_headless_is_honest() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_browser();
        let r = ToolRegistry::execute(
            "computer_clipboard",
            &json!({"action": "write", "text": "hello"}),
            &ctx,
            &mut p,
        )
        .await;
        // Either the machine has xclip/xsel (success) or it does not
        // (failure naming the missing tool) — never a fake success.
        if !r.success {
            assert!(
                r.output.contains("xclip") || r.output.contains("xsel"),
                "{}",
                r.output
            );
        }
    }

    #[tokio::test]
    async fn computer_list_windows_headless_is_honest() {
        let (ctx, _dir) = tmp_ctx();
        let mut p = perms_browser();
        let r = ToolRegistry::execute("computer_list_windows", &json!({}), &ctx, &mut p).await;
        // Either a display with wmctrl exists (windows listed) or the
        // failure names the missing tooling — never invented windows.
        if !r.success {
            assert!(
                r.output.contains("wmctrl") || r.output.contains("display"),
                "{}",
                r.output
            );
        }
    }
}

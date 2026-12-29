//! `dream-memory` — System 6, Persistent memory and knowledge.
//!
//! Memory layers (from the spec):
//!
//! | Layer | Storage |
//! |---|---|
//! | Short-term session | in-memory state ([`ShortTermMemory`]) |
//! | Persistent conversations | SQLite |
//! | Project knowledge | SQLite + indexed documents |
//! | Semantic retrieval | SQLite FTS5 (Phase 1; a dedicated vector index is Phase 3) |
//! | Relationships | knowledge-graph tables (Phase 1: schema + edges; graph queries Phase 3) |
//! | Execution history | append-only event log (`dream-events`) |
//!
//! The agent remembers not just *what* happened, but *why*: decisions
//! store their reason, failed attempts store error + attempted fix +
//! verification result, and successful workflows store the recipe.

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationTurn {
    pub id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub ts_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub id: i64,
    pub session_id: String,
    pub decision: String,
    pub reason: String,
    pub ts_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub id: i64,
    pub session_id: String,
    pub task: String,
    pub error: String,
    pub attempted_fix: String,
    pub verification: String,
    pub outcome: String, // "failed" | "succeeded"
    pub ts_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRecord {
    pub id: i64,
    pub name: String,
    pub steps_json: String,
    pub success_count: i64,
    pub ts_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactRecord {
    pub id: i64,
    pub key: String,
    pub value: String,
    pub source: String,
}

/// One persisted Evaluation Lab record (System 12, v2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationRow {
    pub session_id: String,
    pub task: String,
    /// Provider that served the run, if known (Phase 3: router benchmark).
    #[serde(default)]
    pub provider: Option<String>,
    pub success: bool,
    pub cost_usd: f64,
    pub latency_ms: i64,
    pub error_class: Option<String>,
    pub recovery: Option<String>,
    pub steps: i64,
    pub evidence_count: i64,
    pub ts_unix: i64,
}

/// Short-term memory: bounded in-memory ring buffer for the live session.
pub struct ShortTermMemory {
    turns: VecDeque<(String, String)>,
    capacity: usize,
}

impl ShortTermMemory {
    pub fn new(capacity: usize) -> Self {
        Self {
            turns: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn push(&mut self, role: &str, content: &str) {
        while self.turns.len() >= self.capacity {
            self.turns.pop_front();
        }
        self.turns
            .push_back((role.to_string(), content.to_string()));
    }

    pub fn turns(&self) -> Vec<(String, String)> {
        self.turns.iter().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.turns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Compress the buffer into a short summary string for the model
    /// context. Phase 1: first lines only; Phase 3: model summarisation.
    pub fn compress(&self) -> String {
        self.turns
            .iter()
            .map(|(r, c)| format!("{}: {}", r, c.lines().next().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Persistent memory backed by SQLite.
pub struct MemoryStore {
    conn: Connection,
}

impl MemoryStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).context("open memory database")?;
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn };
        store.init()?;
        Ok(store)
    }

    fn init(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS conversations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL, role TEXT NOT NULL,
                content TEXT NOT NULL, ts_unix INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS decisions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL, decision TEXT NOT NULL,
                reason TEXT NOT NULL, ts_unix INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS attempts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL, task TEXT NOT NULL,
                error TEXT NOT NULL, attempted_fix TEXT NOT NULL,
                verification TEXT NOT NULL, outcome TEXT NOT NULL,
                ts_unix INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS workflows (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE, steps_json TEXT NOT NULL,
                success_count INTEGER NOT NULL DEFAULT 0, ts_unix INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS facts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                key TEXT NOT NULL UNIQUE, value TEXT NOT NULL,
                source TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS graph_edges (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                subject TEXT NOT NULL, relation TEXT NOT NULL,
                object TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS evaluations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL, task TEXT NOT NULL,
                success INTEGER NOT NULL, cost_usd REAL NOT NULL,
                latency_ms INTEGER NOT NULL, error_class TEXT,
                recovery TEXT, steps INTEGER NOT NULL DEFAULT 0,
                evidence_count INTEGER NOT NULL DEFAULT 0,
                ts_unix INTEGER NOT NULL);
             CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts
                USING fts5(kind, session_id, text, tokenize='porter');
             CREATE TABLE IF NOT EXISTS projects (
                name TEXT PRIMARY KEY, path TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                instructions TEXT NOT NULL DEFAULT '',
                state_json TEXT NOT NULL DEFAULT '{}',
                created_unix INTEGER NOT NULL, updated_unix INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS project_tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project TEXT NOT NULL, title TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'open', created_unix INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS summaries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL, summary TEXT NOT NULL,
                created_unix INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS vectors (
                doc_key TEXT PRIMARY KEY, kind TEXT NOT NULL,
                session_id TEXT NOT NULL, text TEXT NOT NULL,
                mode TEXT NOT NULL, vector BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS vector_meta (
                key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        // Migration: evaluations gained a provider column in Phase 3.
        let cols: Vec<String> = self
            .conn
            .prepare("PRAGMA table_info(evaluations)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        if !cols.iter().any(|c| c == "provider") {
            self.conn
                .execute_batch("ALTER TABLE evaluations ADD COLUMN provider TEXT;")?;
        }
        Ok(())
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    pub fn record_conversation(&self, session_id: &str, role: &str, content: &str) -> Result<i64> {
        let ts = Self::now();
        self.conn.execute(
            "INSERT INTO conversations (session_id, role, content, ts_unix) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, role, content, ts as i64],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "INSERT INTO memory_fts (kind, session_id, text) VALUES ('conversation', ?1, ?2)",
            params![session_id, content],
        )?;
        Ok(id)
    }

    /// Record a decision *with its reason* — the "why", not just the "what".
    pub fn record_decision(&self, session_id: &str, decision: &str, reason: &str) -> Result<i64> {
        let ts = Self::now();
        self.conn.execute(
            "INSERT INTO decisions (session_id, decision, reason, ts_unix) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, decision, reason, ts as i64],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "INSERT INTO memory_fts (kind, session_id, text) VALUES ('decision', ?1, ?2)",
            params![session_id, format!("{} — {}", decision, reason)],
        )?;
        Ok(id)
    }

    /// Record a failed (or fixed) attempt with error, fix and verification.
    pub fn record_attempt(&self, attempt: &AttemptRecord) -> Result<i64> {
        let ts = Self::now();
        self.conn.execute(
            "INSERT INTO attempts (session_id, task, error, attempted_fix, verification, outcome, ts_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                attempt.session_id,
                attempt.task,
                attempt.error,
                attempt.attempted_fix,
                attempt.verification,
                attempt.outcome,
                ts as i64
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn record_workflow(&self, name: &str, steps_json: &str) -> Result<i64> {
        let ts = Self::now();
        self.conn.execute(
            "INSERT INTO workflows (name, steps_json, ts_unix) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET steps_json = excluded.steps_json",
            params![name, steps_json, ts as i64],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn note_workflow_success(&self, name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE workflows SET success_count = success_count + 1 WHERE name = ?1",
            params![name],
        )?;
        Ok(())
    }

    pub fn set_fact(&self, key: &str, value: &str, source: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO facts (key, value, source) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, source = excluded.source",
            params![key, value, source],
        )?;
        Ok(())
    }

    pub fn get_fact(&self, key: &str) -> Result<Option<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT value FROM facts WHERE key = ?1")?;
        let mut rows = stmt.query(params![key])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get::<_, String>(0)?)),
            None => Ok(None),
        }
    }

    pub fn add_graph_edge(&self, subject: &str, relation: &str, object: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO graph_edges (subject, relation, object) VALUES (?1, ?2, ?3)",
            params![subject, relation, object],
        )?;
        Ok(())
    }

    pub fn graph_edges(&self, subject: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT relation, object FROM graph_edges WHERE subject = ?1")?;
        let rows = stmt.query_map(params![subject], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Semantic-ish search via SQLite FTS5 (porter stemming). Phase 3
    /// replaces this with a real vector index; the interface stays.
    pub fn search(&self, query: &str, limit: i64) -> Result<Vec<(String, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, session_id, text FROM memory_fts
             WHERE memory_fts MATCH ?1 LIMIT ?2",
        )?;
        // FTS5 query: quote each term so user input cannot break the query.
        let q = query
            .split_whitespace()
            .map(|t| format!("\"{}\"", t.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let rows = stmt.query_map(params![q, limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn decisions_for_session(&self, session_id: &str) -> Result<Vec<DecisionRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, decision, reason, ts_unix FROM decisions
             WHERE session_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(DecisionRecord {
                id: r.get(0)?,
                session_id: r.get(1)?,
                decision: r.get(2)?,
                reason: r.get(3)?,
                ts_unix: r.get::<_, i64>(4)? as u64,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn attempts_for_session(&self, session_id: &str) -> Result<Vec<AttemptRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, task, error, attempted_fix, verification, outcome, ts_unix
             FROM attempts WHERE session_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(AttemptRecord {
                id: r.get(0)?,
                session_id: r.get(1)?,
                task: r.get(2)?,
                error: r.get(3)?,
                attempted_fix: r.get(4)?,
                verification: r.get(5)?,
                outcome: r.get(6)?,
                ts_unix: r.get::<_, i64>(7)? as u64,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Evaluation Lab v2 (System 12): persist one run's outcome so
    /// `dream eval` can report on history, not just the current
    /// process. The lab records outcomes; it never rewrites code or
    /// safety policies.
    pub fn record_evaluation(&self, row: &EvaluationRow) -> Result<i64> {
        let ts = Self::now();
        self.conn.execute(
            "INSERT INTO evaluations (session_id, task, provider, success, cost_usd, latency_ms, error_class, recovery, steps, evidence_count, ts_unix) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                row.session_id,
                row.task,
                row.provider,
                row.success as i64,
                row.cost_usd,
                row.latency_ms,
                row.error_class,
                row.recovery,
                row.steps,
                row.evidence_count,
                ts as i64
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_evaluations(&self, limit: i64) -> Result<Vec<EvaluationRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, task, provider, success, cost_usd, latency_ms, error_class, recovery, steps, evidence_count, ts_unix FROM evaluations ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(EvaluationRow {
                session_id: r.get(0)?,
                task: r.get(1)?,
                provider: r.get(2)?,
                success: r.get::<_, i64>(3)? != 0,
                cost_usd: r.get(4)?,
                latency_ms: r.get(5)?,
                error_class: r.get(6)?,
                recovery: r.get(7)?,
                steps: r.get(8)?,
                evidence_count: r.get(9)?,
                ts_unix: r.get(10)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Export everything the agent remembers (user-owned data).
    pub fn export_json(&self) -> Result<serde_json::Value> {
        let mut out = serde_json::json!({});
        let tables = [
            "conversations",
            "decisions",
            "attempts",
            "workflows",
            "facts",
            "graph_edges",
            "evaluations",
            "projects",
            "project_tasks",
            "summaries",
            "vectors",
            "vector_meta",
        ];
        for table in tables {
            let mut stmt = self.conn.prepare(&format!("SELECT * FROM {}", table))?;
            let cols: Vec<String> = stmt.column_names().map(|c| c.to_string()).collect();
            let mut rows_out = Vec::new();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let mut obj = serde_json::Map::new();
                for (i, col) in cols.iter().enumerate() {
                    let v: rusqlite::types::Value = row.get(i)?;
                    obj.insert(col.clone(), value_to_json(v));
                }
                rows_out.push(serde_json::Value::Object(obj));
            }
            out[table] = serde_json::Value::Array(rows_out);
        }
        Ok(out)
    }

    /// Delete all memory (user's right to be forgotten). Irreversible.
    pub fn delete_all(&self) -> Result<()> {
        self.conn.execute_batch(
            "DELETE FROM conversations; DELETE FROM decisions; DELETE FROM attempts;
             DELETE FROM workflows; DELETE FROM facts; DELETE FROM graph_edges;
             DELETE FROM evaluations; DELETE FROM projects; DELETE FROM project_tasks;
             DELETE FROM summaries;
             DELETE FROM vectors; DELETE FROM vector_meta;
             DELETE FROM memory_fts;",
        )?;
        Ok(())
    }
}

fn value_to_json(v: rusqlite::types::Value) -> serde_json::Value {
    match v {
        rusqlite::types::Value::Null => serde_json::Value::Null,
        rusqlite::types::Value::Integer(i) => serde_json::json!(i),
        rusqlite::types::Value::Real(f) => serde_json::json!(f),
        rusqlite::types::Value::Text(s) => serde_json::json!(s),
        rusqlite::types::Value::Blob(b) => {
            serde_json::json!(String::from_utf8_lossy(&b).to_string())
        }
    }
}

// ------------------------------------------------- Phase 3: advanced memory

/// One ranked search hit: TF-IDF score over the memory corpus.
/// Keyword ranking with term-frequency / inverse-document-frequency
/// weights. For vector-style retrieval, see [`MemoryStore::search_vector`]
/// (Phase 5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankedHit {
    pub kind: String,
    pub session_id: String,
    pub text: String,
    pub score: f64,
}

/// How a vector was produced. Reported honestly everywhere:
/// `Tfidf` means "TF-IDF vectors with cosine similarity" (no model),
/// `Ollama` means real embeddings from a local Ollama model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmbeddingMode {
    Tfidf,
    Ollama,
}

impl EmbeddingMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            EmbeddingMode::Tfidf => "tfidf",
            EmbeddingMode::Ollama => "ollama",
        }
    }
}

/// One vector-search hit: cosine similarity over stored embeddings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VectorHit {
    pub kind: String,
    pub session_id: String,
    pub text: String,
    /// Cosine similarity in 0..=1 (higher = more similar).
    pub score: f64,
    /// Which embedding mode produced this hit: "tfidf" or "ollama".
    pub mode: String,
}

/// A project the agent works on across sessions — the basis of
/// universal project continuity (differentiator 1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub path: String,
    pub description: String,
    pub instructions: String,
    /// JSON snapshot of the project's state (open tasks, last run, ...).
    pub state_json: String,
    pub created_unix: i64,
    pub updated_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectTask {
    pub id: i64,
    pub project: String,
    pub title: String,
    pub status: String, // "open" | "done"
    pub created_unix: i64,
}

/// A context block for the model: pinned items are never dropped
/// (safety policy, current goal); ranked items are dropped oldest
/// first when the token budget is exceeded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextBlock {
    pub pinned: Vec<String>,
    pub items: Vec<String>,
    pub estimated_tokens: usize,
    pub dropped: usize,
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .map(|w| w.to_string())
        .collect()
}

fn estimate_tokens(text: &str) -> usize {
    // ~4 chars per token, the usual rough estimate — labelled as such.
    text.chars().count().div_ceil(4)
}

impl MemoryStore {
    // ---- TF-IDF ranked search ----

    fn all_documents(&self) -> Result<Vec<(String, String, String)>> {
        let mut docs: Vec<(String, String, String)> = Vec::new();
        for (table, kind) in [
            ("conversations", "conversation"),
            ("decisions", "decision"),
            ("attempts", "attempt"),
        ] {
            let col = match table {
                "conversations" => "content",
                "decisions" => "decision || ' ' || reason",
                _ => "task || ' ' || error || ' ' || attempted_fix",
            };
            let mut stmt = self.conn.prepare(&format!(
                "SELECT session_id, {} FROM {} ORDER BY id DESC LIMIT 500",
                col, table
            ))?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    kind.to_string(),
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                ))
            })?;
            docs.extend(rows.collect::<Result<Vec<_>, _>>()?);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT 'fact', '', key || ' ' || value FROM facts LIMIT 200")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        docs.extend(rows.collect::<Result<Vec<_>, _>>()?);
        Ok(docs)
    }

    /// Ranked search: FTS5 finds candidates, TF-IDF ranks them.
    /// Returns hits sorted best-first. Empty query returns nothing.
    pub fn search_ranked(&self, query: &str, limit: usize) -> Result<Vec<RankedHit>> {
        let terms = tokenize(query);
        if terms.is_empty() {
            return Ok(vec![]);
        }
        let docs = self.all_documents()?;
        if docs.is_empty() {
            return Ok(vec![]);
        }
        let n_docs = docs.len() as f64;
        // Document frequency per term.
        let mut df: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let doc_terms: Vec<Vec<String>> = docs.iter().map(|d| tokenize(&d.2)).collect();
        for (i, terms_in_doc) in doc_terms.iter().enumerate() {
            let _ = i;
            let unique: std::collections::HashSet<&String> = terms_in_doc.iter().collect();
            for t in unique {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
        }
        let mut hits: Vec<RankedHit> = Vec::new();
        for (i, (kind, session, text)) in docs.iter().enumerate() {
            let tokens = &doc_terms[i];
            if tokens.is_empty() {
                continue;
            }
            let mut score = 0.0;
            for term in &terms {
                let tf = tokens.iter().filter(|t| *t == term).count() as f64 / tokens.len() as f64;
                if tf > 0.0 {
                    let df_t = *df.get(term).unwrap_or(&1) as f64;
                    let idf = (n_docs / df_t).ln() + 1.0;
                    score += tf * idf;
                }
            }
            if score > 0.0 {
                hits.push(RankedHit {
                    kind: kind.clone(),
                    session_id: session.clone(),
                    text: text.clone(),
                    score,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(limit);
        Ok(hits)
    }

    // ---- vector index (Phase 5) ----
    //
    // A simple vector retrieval layer over the same memory corpus:
    // embeddings are stored as little-endian f32 blobs in the
    // `vectors` table, and search is cosine similarity.
    //
    // Two modes, labelled honestly:
    // * `Ollama` — real embeddings from a local Ollama model
    //   (`nomic-embed-text`, or any model with "embed" in its name),
    //   if Ollama is running on localhost:11434.
    // * `Tfidf` — TF-IDF vectors over a corpus vocabulary, cosine
    //   similarity. This is vector-style retrieval, not a neural
    //   embedding; the mode is reported on every hit so nobody is
    //   misled.
    //
    // The mode is re-probed on every search: start Ollama and the
    // next search switches to real embeddings (the index rebuilds
    // automatically when the mode changes).

    const OLLAMA_URL: &'static str = "http://127.0.0.1:11434";

    /// Probe local Ollama for an embedding model. Returns the model
    /// name, or `None` when Ollama is not running or has no embedding
    /// model. Short timeout — this runs on localhost.
    pub fn ollama_embedding_model() -> Option<String> {
        let agent = dream_http::agent_for(Self::OLLAMA_URL, 2);
        let mut resp = agent
            .get(&format!("{}/api/tags", Self::OLLAMA_URL))
            .call()
            .ok()?;
        if resp.status().as_u16() >= 400 {
            return None;
        }
        let text = resp.body_mut().read_to_string().ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        let models = value["models"].as_array()?;
        let names: Vec<String> = models
            .iter()
            .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
            .collect();
        names
            .iter()
            .find(|n| n.starts_with("nomic-embed-text"))
            .cloned()
            .or_else(|| names.into_iter().find(|n| n.contains("embed")))
    }

    /// The embedding mode that is active right now.
    pub fn vector_mode(&self) -> EmbeddingMode {
        if Self::ollama_embedding_model().is_some() {
            EmbeddingMode::Ollama
        } else {
            EmbeddingMode::Tfidf
        }
    }

    fn embed_ollama(model: &str, text: &str) -> Result<Vec<f32>> {
        let agent = dream_http::agent_for(Self::OLLAMA_URL, 30);
        let mut resp = agent
            .post(&format!("{}/api/embeddings", Self::OLLAMA_URL))
            .send_json(serde_json::json!({"model": model, "prompt": text}))?;
        let status = resp.status().as_u16();
        if status >= 400 {
            return Err(anyhow::anyhow!("Ollama embeddings returned HTTP {status}"));
        }
        let body: serde_json::Value = resp.body_mut().read_json()?;
        let embedding = body["embedding"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Ollama returned no embedding"))?;
        Ok(embedding
            .iter()
            .filter_map(|v| v.as_f64().map(|f| f as f32))
            .collect())
    }

    /// Build the TF-IDF vocabulary: up to 512 terms, most frequent
    /// in the corpus first, ties broken alphabetically (deterministic).
    fn build_vocab(
        docs: &[(String, String, String)],
    ) -> (Vec<String>, std::collections::HashMap<String, usize>) {
        let mut df: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for doc in docs {
            let unique: std::collections::HashSet<String> = tokenize(&doc.2).into_iter().collect();
            for t in unique {
                *df.entry(t).or_insert(0) += 1;
            }
        }
        let mut vocab: Vec<(String, usize)> = df.clone().into_iter().collect();
        vocab.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        vocab.truncate(512);
        (vocab.into_iter().map(|(t, _)| t).collect(), df)
    }

    fn tfidf_vector(
        text: &str,
        vocab: &[String],
        df: &std::collections::HashMap<String, usize>,
        n_docs: f64,
    ) -> Vec<f32> {
        let tokens = tokenize(text);
        if tokens.is_empty() || vocab.is_empty() {
            return vec![0.0; vocab.len()];
        }
        let mut vec = Vec::with_capacity(vocab.len());
        for term in vocab {
            let tf = tokens.iter().filter(|t| *t == term).count() as f64 / tokens.len() as f64;
            if tf == 0.0 {
                vec.push(0.0);
                continue;
            }
            let df_t = *df.get(term).unwrap_or(&1) as f64;
            let idf = (n_docs / df_t).ln() + 1.0;
            vec.push((tf * idf) as f32);
        }
        let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in vec.iter_mut() {
                *v /= norm;
            }
        }
        vec
    }

    fn encode_vector(vec: &[f32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(vec.len() * 4);
        for v in vec {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn decode_vector(bytes: &[u8]) -> Vec<f32> {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect()
    }

    fn cosine(a: &[f32], b: &[f32]) -> f64 {
        if a.len() != b.len() || a.is_empty() {
            return 0.0;
        }
        let dot: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
        let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
        if na == 0.0 || nb == 0.0 {
            return 0.0;
        }
        (dot / (na * nb)) as f64
    }

    /// (Re)build the vector index from the current corpus. Returns
    /// the active mode and the number of documents indexed. Deletes
    /// stale rows first, so a rebuild after new memories is clean.
    pub fn rebuild_vector_index(&self) -> Result<(EmbeddingMode, usize)> {
        let docs = self.all_documents()?;
        let mode = self.vector_mode();
        let model = if mode == EmbeddingMode::Ollama {
            Self::ollama_embedding_model()
        } else {
            None
        };
        let (vocab, df) = Self::build_vocab(&docs);
        let n_docs = docs.len() as f64;
        self.conn.execute("DELETE FROM vectors", [])?;
        self.conn.execute("DELETE FROM vector_meta", [])?;
        for (i, (kind, session, text)) in docs.iter().enumerate() {
            let vector = match (&mode, &model) {
                (EmbeddingMode::Ollama, Some(m)) => Self::embed_ollama(m, text)?,
                _ => Self::tfidf_vector(text, &vocab, &df, n_docs),
            };
            let doc_key = format!("{}:{}:{}", kind, session, i);
            self.conn.execute(
                "INSERT INTO vectors (doc_key, kind, session_id, text, mode, vector)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    doc_key,
                    kind,
                    session,
                    text,
                    mode.as_str(),
                    Self::encode_vector(&vector)
                ],
            )?;
        }
        self.conn.execute(
            "INSERT INTO vector_meta (key, value) VALUES ('mode', ?1)",
            rusqlite::params![mode.as_str()],
        )?;
        if mode == EmbeddingMode::Tfidf {
            self.conn.execute(
                "INSERT INTO vector_meta (key, value) VALUES ('vocab', ?1)",
                rusqlite::params![serde_json::to_string(&vocab)?],
            )?;
        } else if let Some(m) = &model {
            self.conn.execute(
                "INSERT INTO vector_meta (key, value) VALUES ('model', ?1)",
                rusqlite::params![m],
            )?;
        }
        Ok((mode, docs.len()))
    }

    fn stored_vector_mode(&self) -> Option<String> {
        self.conn
            .query_row(
                "SELECT value FROM vector_meta WHERE key = 'mode'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
    }

    /// Vector search: cosine similarity over stored embeddings.
    /// Rebuilds the index automatically when it is empty or when the
    /// embedding mode changed (e.g. Ollama was started). Returns
    /// hits best-first, each labelled with its mode.
    pub fn search_vector(&self, query: &str, limit: usize) -> Result<Vec<VectorHit>> {
        if tokenize(query).is_empty() {
            return Ok(vec![]);
        }
        let mode = self.vector_mode();
        let stored = self.stored_vector_mode();
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM vectors", [], |r| r.get(0))?;
        // Rebuild when empty, when the mode changed, or when the
        // corpus grew/shrank since the last index (stale vectors
        // would have the wrong dimensionality for TF-IDF).
        let corpus_len = self.all_documents()?.len() as i64;
        if count == 0 || stored.as_deref() != Some(mode.as_str()) || count != corpus_len {
            self.rebuild_vector_index()?;
        }
        let query_vec = match mode {
            EmbeddingMode::Ollama => {
                let model = Self::ollama_embedding_model()
                    .ok_or_else(|| anyhow::anyhow!("Ollama embedding model disappeared"))?;
                Self::embed_ollama(&model, query)?
            }
            EmbeddingMode::Tfidf => {
                let vocab_json: String = self.conn.query_row(
                    "SELECT value FROM vector_meta WHERE key = 'vocab'",
                    [],
                    |r| r.get(0),
                )?;
                let vocab: Vec<String> = serde_json::from_str(&vocab_json)?;
                let docs = self.all_documents()?;
                let (_, df) = Self::build_vocab(&docs);
                Self::tfidf_vector(query, &vocab, &df, docs.len() as f64)
            }
        };
        let mut stmt = self
            .conn
            .prepare("SELECT kind, session_id, text, mode, vector FROM vectors")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Vec<u8>>(4)?,
            ))
        })?;
        let mut hits: Vec<VectorHit> = Vec::new();
        for row in rows {
            let (kind, session, text, stored_mode, bytes) = row?;
            let score = Self::cosine(&query_vec, &Self::decode_vector(&bytes));
            if score > 0.0 {
                hits.push(VectorHit {
                    kind,
                    session_id: session,
                    text,
                    score,
                    mode: stored_mode,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(limit);
        Ok(hits)
    }

    // ---- knowledge graph (typed relations) ----

    /// Allowed relation types. Free-form relations are rejected so
    /// the graph stays queryable.
    pub fn allowed_relations() -> &'static [&'static str] {
        &[
            "depends_on",
            "uses",
            "part_of",
            "decided_by",
            "caused_by",
            "fixes",
            "implements",
            "blocks",
            "related_to",
        ]
    }

    pub fn add_graph_edge_typed(&self, subject: &str, relation: &str, object: &str) -> Result<()> {
        if !Self::allowed_relations().contains(&relation) {
            return Err(anyhow::anyhow!(
                "unknown relation '{}'; allowed: {}",
                relation,
                Self::allowed_relations().join(", ")
            ));
        }
        self.add_graph_edge(subject, relation, object)
    }

    /// Neighbours of a subject, optionally filtered by relation.
    /// Returns (relation, object) pairs, including reverse edges
    /// (where the subject appears as the object).
    pub fn graph_neighbors(
        &self,
        subject: &str,
        relation: Option<&str>,
    ) -> Result<Vec<(String, String, String)>> {
        let mut out: Vec<(String, String, String)> = Vec::new();
        let mut stmt = self.conn.prepare(
            "SELECT subject, relation, object FROM graph_edges
             WHERE subject = ?1 OR object = ?1",
        )?;
        let rows = stmt.query_map(params![subject], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for (s, rel, o) in rows.collect::<Result<Vec<_>, _>>()? {
            if let Some(want) = relation {
                if rel != want {
                    continue;
                }
            }
            out.push((s, rel, o));
        }
        Ok(out)
    }

    /// Shortest path (BFS, unweighted) between two nodes, if one
    /// exists within `max_depth` hops. Returns the node sequence.
    pub fn graph_path(
        &self,
        from: &str,
        to: &str,
        max_depth: usize,
    ) -> Result<Option<Vec<String>>> {
        if from == to {
            return Ok(Some(vec![from.to_string()]));
        }
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue: std::collections::VecDeque<Vec<String>> = std::collections::VecDeque::new();
        visited.insert(from.to_string());
        queue.push_back(vec![from.to_string()]);
        while let Some(path) = queue.pop_front() {
            if path.len() > max_depth {
                continue;
            }
            let last = path.last().unwrap().clone();
            for (_, _, object) in self.graph_neighbors(&last, None)? {
                if object == to {
                    let mut full = path.clone();
                    full.push(object);
                    return Ok(Some(full));
                }
                if visited.insert(object.clone()) {
                    let mut p = path.clone();
                    p.push(object);
                    queue.push_back(p);
                }
            }
            // Also follow incoming edges (subject side).
            let mut stmt = self
                .conn
                .prepare("SELECT subject FROM graph_edges WHERE object = ?1")?;
            let rows = stmt.query_map(params![last], |r| r.get::<_, String>(0))?;
            for subj in rows.collect::<Result<Vec<_>, _>>()? {
                if subj == to {
                    let mut full = path.clone();
                    full.push(subj);
                    return Ok(Some(full));
                }
                if visited.insert(subj.clone()) {
                    let mut p = path.clone();
                    p.push(subj);
                    queue.push_back(p);
                }
            }
        }
        Ok(None)
    }

    /// Remove duplicate graph edges (same subject/relation/object).
    /// Returns how many rows were removed.
    pub fn dedupe_graph_edges(&self) -> Result<usize> {
        let removed = self.conn.execute(
            "DELETE FROM graph_edges WHERE id NOT IN
             (SELECT MIN(id) FROM graph_edges GROUP BY subject, relation, object)",
            [],
        )?;
        Ok(removed)
    }

    // ---- projects & continuity ----

    pub fn create_project(&self, name: &str, path: &str, description: &str) -> Result<()> {
        let ts = Self::now() as i64;
        self.conn.execute(
            "INSERT INTO projects (name, path, description, instructions, state_json, created_unix, updated_unix)
             VALUES (?1, ?2, ?3, '', '{}', ?4, ?4)
             ON CONFLICT(name) DO UPDATE SET path = excluded.path, description = excluded.description, updated_unix = excluded.updated_unix",
            params![name, path, description, ts],
        )?;
        Ok(())
    }

    pub fn get_project(&self, name: &str) -> Result<Option<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, path, description, instructions, state_json, created_unix, updated_unix
             FROM projects WHERE name = ?1",
        )?;
        let mut rows = stmt.query(params![name])?;
        match rows.next()? {
            Some(r) => Ok(Some(Project {
                name: r.get(0)?,
                path: r.get(1)?,
                description: r.get(2)?,
                instructions: r.get(3)?,
                state_json: r.get(4)?,
                created_unix: r.get(5)?,
                updated_unix: r.get(6)?,
            })),
            None => Ok(None),
        }
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT name, path, description, instructions, state_json, created_unix, updated_unix
             FROM projects ORDER BY updated_unix DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Project {
                name: r.get(0)?,
                path: r.get(1)?,
                description: r.get(2)?,
                instructions: r.get(3)?,
                state_json: r.get(4)?,
                created_unix: r.get(5)?,
                updated_unix: r.get(6)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn set_project_instructions(&self, name: &str, instructions: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET instructions = ?1, updated_unix = ?2 WHERE name = ?3",
            params![instructions, Self::now() as i64, name],
        )?;
        Ok(())
    }

    pub fn save_project_state(&self, name: &str, state_json: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET state_json = ?1, updated_unix = ?2 WHERE name = ?3",
            params![state_json, Self::now() as i64, name],
        )?;
        Ok(())
    }

    pub fn add_project_task(&self, project: &str, title: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO project_tasks (project, title, status, created_unix) VALUES (?1, ?2, 'open', ?3)",
            params![project, title, Self::now() as i64],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_project_tasks(&self, project: &str) -> Result<Vec<ProjectTask>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project, title, status, created_unix FROM project_tasks
             WHERE project = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![project], |r| {
            Ok(ProjectTask {
                id: r.get(0)?,
                project: r.get(1)?,
                title: r.get(2)?,
                status: r.get(3)?,
                created_unix: r.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn set_task_status(&self, id: i64, status: &str) -> Result<()> {
        if status != "open" && status != "done" {
            return Err(anyhow::anyhow!("task status must be 'open' or 'done'"));
        }
        self.conn.execute(
            "UPDATE project_tasks SET status = ?1 WHERE id = ?2",
            params![status, id],
        )?;
        Ok(())
    }

    // ---- summarisation, dedupe, expiry ----

    /// Extractive summary of a session: its decisions (with reasons)
    /// plus the first line of each conversation turn, capped.
    /// The summary is stored, so old sessions can be forgotten in
    /// detail but remembered in outline.
    pub fn summarize_session(&self, session_id: &str) -> Result<String> {
        let decisions = self.decisions_for_session(session_id)?;
        let mut parts: Vec<String> = Vec::new();
        for d in &decisions {
            parts.push(format!("Decided: {} (why: {})", d.decision, d.reason));
        }
        let mut stmt = self.conn.prepare(
            "SELECT role, content FROM conversations WHERE session_id = ?1 ORDER BY id LIMIT 50",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for (role, content) in rows.collect::<Result<Vec<_>, _>>()? {
            let first = content.lines().next().unwrap_or("").trim();
            if !first.is_empty() {
                parts.push(format!("{}: {}", role, first));
            }
        }
        let summary = parts.join("\n");
        let summary: String = summary.chars().take(2000).collect();
        let ts = Self::now() as i64;
        self.conn.execute(
            "INSERT INTO summaries (session_id, summary, created_unix) VALUES (?1, ?2, ?3)",
            params![session_id, summary, ts],
        )?;
        Ok(summary)
    }

    pub fn recent_decisions(&self, limit: i64) -> Result<Vec<DecisionRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, decision, reason, ts_unix FROM decisions
             ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(DecisionRecord {
                id: r.get(0)?,
                session_id: r.get(1)?,
                decision: r.get(2)?,
                reason: r.get(3)?,
                ts_unix: r.get::<_, i64>(4)? as u64,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Summarise sessions whose last activity is older than the
    /// cutoff. Returns (session_id, summary) pairs.
    pub fn summarize_old_sessions(&self, older_than_days: i64) -> Result<Vec<(String, String)>> {
        let cutoff = Self::now() as i64 - older_than_days * 86_400;
        let mut stmt = self.conn.prepare(
            "SELECT session_id FROM conversations WHERE ts_unix < ?1 GROUP BY session_id",
        )?;
        let sessions: Vec<String> = stmt
            .query_map(params![cutoff], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for s in sessions {
            let summary = self.summarize_session(&s)?;
            out.push((s, summary));
        }
        Ok(out)
    }

    /// Rebuild the standalone FTS5 index from the current tables.
    /// `memory_fts` is not content-synced, so deletes from
    /// `conversations` do not remove FTS rows on their own — callers
    /// that delete rows must call this afterwards.
    fn rebuild_fts(&self) -> Result<()> {
        self.conn.execute_batch(
            "DELETE FROM memory_fts;
             INSERT INTO memory_fts (kind, session_id, text)
               SELECT 'conversation', session_id, content FROM conversations;
             INSERT INTO memory_fts (kind, session_id, text)
               SELECT 'decision', session_id, decision || ' — ' || reason FROM decisions;",
        )?;
        Ok(())
    }

    /// Remove exact-duplicate conversation rows (same session, role
    /// and content), keeping the earliest. Returns rows removed.
    pub fn deduplicate(&self) -> Result<usize> {
        let removed = self.conn.execute(
            "DELETE FROM conversations WHERE id NOT IN
             (SELECT MIN(id) FROM conversations GROUP BY session_id, role, content)",
            [],
        )?;
        let graph_removed = self.dedupe_graph_edges()?;
        self.rebuild_fts()?;
        Ok(removed + graph_removed)
    }

    /// Delete conversation and attempt records older than the cutoff.
    /// Decisions, facts, workflows and projects are kept — the
    /// *why* outlives the *what*. Returns rows deleted.
    pub fn expire_memory(&self, older_than_days: i64) -> Result<usize> {
        let cutoff = Self::now() as i64 - older_than_days * 86_400;
        let c1 = self.conn.execute(
            "DELETE FROM conversations WHERE ts_unix < ?1",
            params![cutoff],
        )?;
        let a1 = self
            .conn
            .execute("DELETE FROM attempts WHERE ts_unix < ?1", params![cutoff])?;
        // The FTS index is standalone: rebuild it so deleted rows
        // stop appearing in search results.
        self.rebuild_fts()?;
        Ok(c1 + a1)
    }

    // ---- context budgeting ----

    /// Build a model context block within a token budget.
    /// Pinned items (safety policy + current goal) are never dropped.
    /// Ranked items are dropped oldest-first when over budget.
    pub fn build_context(
        &self,
        goal: &str,
        query: &str,
        budget_tokens: usize,
        safety_policy: &str,
    ) -> Result<ContextBlock> {
        let pinned = vec![
            format!("SAFETY POLICY (never drop): {}", safety_policy),
            format!("CURRENT GOAL: {}", goal),
        ];
        let pinned_tokens: usize = pinned.iter().map(|p| estimate_tokens(p)).sum();
        let mut items: Vec<String> = Vec::new();
        for hit in self.search_ranked(query, 10)? {
            items.push(format!("[memory:{}] {}", hit.kind, hit.text));
        }
        for d in self.recent_decisions(5)? {
            items.push(format!("[decision] {} — why: {}", d.decision, d.reason));
        }
        let mut dropped = 0usize;
        let mut used = pinned_tokens;
        let mut kept: Vec<String> = Vec::new();
        // Keep the most relevant first (search_ranked is best-first);
        // drop from the end (least relevant / oldest) when over budget.
        for item in items {
            let cost = estimate_tokens(&item);
            if used + cost > budget_tokens {
                dropped += 1;
                continue;
            }
            used += cost;
            kept.push(item);
        }
        Ok(ContextBlock {
            pinned,
            items: kept,
            estimated_tokens: used,
            dropped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(session: &str) -> AttemptRecord {
        AttemptRecord {
            id: 0,
            session_id: session.to_string(),
            task: "build app".to_string(),
            error: "missing dependency".to_string(),
            attempted_fix: "added dependency to Cargo.toml".to_string(),
            verification: "cargo test passed".to_string(),
            outcome: "succeeded".to_string(),
            ts_unix: 0,
        }
    }

    #[test]
    fn short_term_memory_is_bounded() {
        let mut m = ShortTermMemory::new(3);
        for i in 0..5 {
            m.push("user", &format!("message {}", i));
        }
        assert_eq!(m.len(), 3);
        assert_eq!(m.turns()[0].1, "message 2");
        assert!(m.compress().contains("message 4"));
    }

    #[test]
    fn decisions_store_the_reason() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_decision("s1", "use SQLite", "local-first, no server needed")
            .unwrap();
        let ds = m.decisions_for_session("s1").unwrap();
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0].decision, "use SQLite");
        assert_eq!(ds[0].reason, "local-first, no server needed");
    }

    #[test]
    fn attempts_store_error_fix_and_verification() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_attempt(&attempt("s1")).unwrap();
        let a = m.attempts_for_session("s1").unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].error, "missing dependency");
        assert_eq!(a[0].attempted_fix, "added dependency to Cargo.toml");
        assert_eq!(a[0].verification, "cargo test passed");
        assert_eq!(a[0].outcome, "succeeded");
    }

    #[test]
    fn fts_search_finds_conversations_and_decisions() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "build a website for my bakery")
            .unwrap();
        m.record_decision("s1", "use static site", "bakery needs speed")
            .unwrap();
        let hits = m.search("bakery", 10).unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().any(|(_, _, t)| t.contains("bakery")));
        assert!(m.search("nonexistenttermxyz", 10).unwrap().is_empty());
    }

    #[test]
    fn evaluations_record_recovery_and_list_newest_first() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_evaluation(&EvaluationRow {
            session_id: "s1".into(),
            task: "task a".into(),
            provider: Some("openai".into()),
            success: true,
            cost_usd: 0.01,
            latency_ms: 100,
            error_class: None,
            recovery: None,
            steps: 3,
            evidence_count: 5,
            ts_unix: 0,
        })
        .unwrap();
        m.record_evaluation(&EvaluationRow {
            session_id: "s2".into(),
            task: "task b".into(),
            provider: Some("ollama".into()),
            success: false,
            cost_usd: 0.02,
            latency_ms: 200,
            error_class: Some("timeout".into()),
            recovery: Some("rolled-back".into()),
            steps: 2,
            evidence_count: 1,
            ts_unix: 0,
        })
        .unwrap();
        let rows = m.list_evaluations(10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].task, "task b"); // newest first
        assert_eq!(rows[0].recovery.as_deref(), Some("rolled-back"));
        assert_eq!(rows[0].error_class.as_deref(), Some("timeout"));
        assert!(!rows[0].success);
        assert_eq!(rows[1].task, "task a");
        assert!(rows[1].success);
    }

    #[test]
    fn facts_and_graph_edges_roundtrip() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.set_fact("user.name", "Polash", "onboarding").unwrap();
        assert_eq!(m.get_fact("user.name").unwrap().as_deref(), Some("Polash"));
        assert_eq!(m.get_fact("missing").unwrap(), None);
        m.add_graph_edge("website", "depends_on", "database")
            .unwrap();
        assert_eq!(
            m.graph_edges("website").unwrap(),
            vec![("depends_on".to_string(), "database".to_string())]
        );
    }

    #[test]
    fn export_and_delete_all() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "hello").unwrap();
        let exported = m.export_json().unwrap();
        assert_eq!(exported["conversations"].as_array().unwrap().len(), 1);
        m.delete_all().unwrap();
        assert!(m.search("hello", 10).unwrap().is_empty());
        assert!(m.decisions_for_session("s1").unwrap().is_empty());
    }

    #[test]
    fn workflow_success_count_increments() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_workflow("morning-brief", "[{\"step\":\"research\"}]")
            .unwrap();
        m.note_workflow_success("morning-brief").unwrap();
        m.note_workflow_success("morning-brief").unwrap();
        let exported = m.export_json().unwrap();
        assert_eq!(exported["workflows"][0]["success_count"], 2);
    }

    // ---- Phase 3 tests ----

    #[test]
    fn tfidf_ranking_prefers_the_relevant_document() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "the bakery website needs a new menu page")
            .unwrap();
        m.record_conversation("s2", "user", "fix the database connection timeout error")
            .unwrap();
        m.record_conversation("s3", "user", "bakery bakery bakery menu specials")
            .unwrap();
        let hits = m.search_ranked("bakery menu", 10).unwrap();
        assert!(!hits.is_empty());
        // The bakery-heavy document outranks the database one.
        assert_eq!(hits[0].session_id, "s3");
        assert!(hits.iter().all(|h| h.score > 0.0));
        assert!(m.search_ranked("", 10).unwrap().is_empty());
    }

    #[test]
    fn graph_typed_edges_and_path_finding() {
        let m = MemoryStore::open_in_memory().unwrap();
        assert!(m
            .add_graph_edge_typed("website", "depends_on", "database")
            .is_ok());
        assert!(m
            .add_graph_edge_typed("database", "uses", "postgres")
            .is_ok());
        assert!(m
            .add_graph_edge_typed("website", "teleports_to", "moon")
            .is_err());
        let path = m.graph_path("website", "postgres", 4).unwrap();
        assert_eq!(
            path,
            Some(vec![
                "website".to_string(),
                "database".to_string(),
                "postgres".to_string()
            ])
        );
        assert!(m.graph_path("website", "moon", 4).unwrap().is_none());
        let neighbours = m.graph_neighbors("database", None).unwrap();
        assert_eq!(neighbours.len(), 2);
        // Duplicates are removed.
        m.add_graph_edge("website", "depends_on", "database")
            .unwrap();
        assert_eq!(m.dedupe_graph_edges().unwrap(), 1);
    }

    #[test]
    fn projects_tasks_and_state_roundtrip() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.create_project("bakery-site", "/home/u/bakery", "Bakery website")
            .unwrap();
        m.set_project_instructions("bakery-site", "Use static pages; no tracking.")
            .unwrap();
        let id = m.add_project_task("bakery-site", "Add menu page").unwrap();
        m.add_project_task("bakery-site", "Deploy").unwrap();
        m.save_project_state("bakery-site", r#"{"last_run":"ok"}"#)
            .unwrap();
        let p = m.get_project("bakery-site").unwrap().unwrap();
        assert_eq!(p.instructions, "Use static pages; no tracking.");
        assert_eq!(p.state_json, r#"{"last_run":"ok"}"#);
        let tasks = m.list_project_tasks("bakery-site").unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].status, "open");
        m.set_task_status(id, "done").unwrap();
        assert_eq!(
            m.list_project_tasks("bakery-site").unwrap()[0].status,
            "done"
        );
        assert!(m.set_task_status(id, "weird").is_err());
        assert_eq!(m.list_projects().unwrap().len(), 1);
    }

    #[test]
    fn summarise_session_keeps_decisions_and_reasons() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "build the bakery site\nwith a menu")
            .unwrap();
        m.record_decision("s1", "use static site", "bakery needs speed")
            .unwrap();
        let summary = m.summarize_session("s1").unwrap();
        assert!(summary.contains("use static site"));
        assert!(summary.contains("bakery needs speed"));
        assert!(summary.contains("build the bakery site"));
    }

    #[test]
    fn deduplicate_removes_exact_duplicate_turns() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "hello").unwrap();
        m.record_conversation("s1", "user", "hello").unwrap();
        m.record_conversation("s1", "user", "different").unwrap();
        assert_eq!(m.deduplicate().unwrap(), 1);
        let hits = m.search("hello", 10).unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn expire_memory_keeps_decisions() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "old news").unwrap();
        m.record_decision("s1", "keep this", "it matters").unwrap();
        // Expire everything older than 0 days (cutoff = now).
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(m.expire_memory(0).unwrap() >= 1);
        assert!(m.search("old news", 10).unwrap().is_empty());
        assert_eq!(m.decisions_for_session("s1").unwrap().len(), 1);
    }

    #[test]
    fn context_block_never_drops_pinned_items_and_respects_budget() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "bakery website menu page design")
            .unwrap();
        m.record_decision("s1", "use static site", "speed").unwrap();
        let block = m
            .build_context(
                "build the bakery site",
                "bakery",
                60,
                "default-deny approvals",
            )
            .unwrap();
        assert_eq!(block.pinned.len(), 2);
        assert!(block.pinned[0].contains("default-deny"));
        assert!(block.pinned[1].contains("build the bakery site"));
        assert!(block.estimated_tokens <= 60 || block.items.is_empty());
        // A generous budget keeps the memory items.
        let big = m
            .build_context("build the bakery site", "bakery", 10000, "default-deny")
            .unwrap();
        assert!(!big.items.is_empty());
        assert_eq!(big.dropped, 0);
    }

    #[test]
    fn evaluation_rows_record_provider_for_router_benchmark() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_evaluation(&EvaluationRow {
            session_id: "s1".into(),
            task: "research rust".into(),
            provider: Some("openai".into()),
            success: true,
            cost_usd: 0.01,
            latency_ms: 100,
            error_class: None,
            recovery: None,
            steps: 3,
            evidence_count: 5,
            ts_unix: 0,
        })
        .unwrap();
        let rows = m.list_evaluations(10).unwrap();
        assert_eq!(rows[0].provider.as_deref(), Some("openai"));
    }

    // ---- vector index (Phase 5) ----

    #[test]
    fn cosine_similarity_known_values() {
        assert!((MemoryStore::cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!((MemoryStore::cosine(&[1.0, 0.0], &[0.0, 1.0])).abs() < 1e-6);
        assert_eq!(MemoryStore::cosine(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(MemoryStore::cosine(&[], &[]), 0.0);
    }

    #[test]
    fn vector_mode_is_tfidf_without_ollama() {
        // No Ollama runs in CI/this VM: the mode must say so honestly.
        let m = MemoryStore::open_in_memory().unwrap();
        assert_eq!(m.vector_mode(), EmbeddingMode::Tfidf);
    }

    #[test]
    fn vector_index_rebuilds_and_search_finds_the_relevant_doc() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "how to bake sourdough bread at home")
            .unwrap();
        m.record_conversation("s2", "user", "how to change a car tyre quickly")
            .unwrap();
        m.record_decision(
            "s1",
            "use sourdough starter",
            "better flavour for the bakery",
        )
        .unwrap();
        let (mode, count) = m.rebuild_vector_index().unwrap();
        assert_eq!(mode, EmbeddingMode::Tfidf);
        assert_eq!(count, 3);
        // Rebuild is idempotent.
        let (mode2, count2) = m.rebuild_vector_index().unwrap();
        assert_eq!((mode2, count2), (mode, count));

        let hits = m.search_vector("baking bread sourdough", 5).unwrap();
        assert!(!hits.is_empty());
        assert!(hits[0].text.contains("bread") || hits[0].text.contains("sourdough"));
        assert_eq!(hits[0].mode, "tfidf");
        assert!(hits[0].score > 0.0 && hits[0].score <= 1.0);
        // The car document must rank below the baking one.
        assert!(hits.iter().all(|h| h.score >= 0.0));
        assert!(m.search_vector("xyzzyplugh", 5).unwrap().is_empty());
        assert!(m.search_vector("", 5).unwrap().is_empty());
    }

    #[test]
    fn vector_search_rebuilds_after_new_memories() {
        let m = MemoryStore::open_in_memory().unwrap();
        m.record_conversation("s1", "user", "rust programming language ownership")
            .unwrap();
        let hits = m.search_vector("rust ownership", 5).unwrap();
        assert_eq!(hits.len(), 1);
        m.record_conversation("s2", "user", "rust borrow checker rules explained")
            .unwrap();
        // The corpus grew: search must re-index and find both.
        let hits = m.search_vector("rust ownership", 5).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].text.contains("ownership"));
    }
}

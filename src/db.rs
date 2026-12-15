//! Persistence (SQLite) and board rules: agents, messages, deliveries,
//! tasks with a state machine, and file reservations.

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SYSTEM: &str = "hivewire";
const MAX_BODY: usize = 32 * 1024;

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

pub fn new_token() -> Result<String> {
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(format!("hw_{}", hex(&buf)))
}

#[derive(Clone, Debug)]
pub struct Agent {
    pub project: String,
    pub name: String,
    pub role: String,
}

/// A stored message, ready to be pushed to its recipients.
pub struct Outgoing {
    pub project: String,
    pub recipients: Vec<String>,
    pub event: Value,
}

pub struct Store {
    conn: Connection,
    pub max_bounces: i64,
}

const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
-- WAL + NORMAL: never corrupts and survives process crashes; only an OS crash or
-- power loss can drop the last few commits. Avoids one fsync per message.
PRAGMA synchronous=NORMAL;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS agents(
  project TEXT NOT NULL, name TEXT NOT NULL, role TEXT NOT NULL,
  token_hash TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL,
  PRIMARY KEY(project, name));
CREATE TABLE IF NOT EXISTS messages(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL, sender TEXT NOT NULL,
  kind TEXT NOT NULL, task_id INTEGER, body TEXT NOT NULL, created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS deliveries(
  msg_id INTEGER NOT NULL REFERENCES messages(id), project TEXT NOT NULL,
  recipient TEXT NOT NULL, acked_at INTEGER, PRIMARY KEY(msg_id, recipient));
CREATE INDEX IF NOT EXISTS deliveries_pending ON deliveries(project, recipient, acked_at);
CREATE TABLE IF NOT EXISTS tasks(
  id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL, title TEXT NOT NULL,
  goal TEXT NOT NULL, acceptance TEXT NOT NULL, status TEXT NOT NULL,
  assign_to TEXT NOT NULL, assignee TEXT, creator TEXT NOT NULL, branch TEXT NOT NULL,
  bounces INTEGER NOT NULL DEFAULT 0, last_commit TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reservations(
  project TEXT NOT NULL, agent TEXT NOT NULL, pattern TEXT NOT NULL,
  exclusive INTEGER NOT NULL, expires_at INTEGER NOT NULL,
  PRIMARY KEY(project, agent, pattern));
"#;

fn s<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("missing field '{key}'"))
}

fn opt_s<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())
}

fn str_list(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect(),
        Some(Value::String(v)) => v
            .lines()
            .map(|l| l.trim().trim_start_matches(['-', '*']).trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => vec![],
    }
}

fn task_id(args: &Value) -> Result<i64> {
    match args.get("task") {
        Some(Value::Number(n)) => n.as_i64().ok_or_else(|| anyhow!("invalid task id")),
        Some(Value::String(t)) => t
            .trim()
            .trim_start_matches(['T', 't'])
            .trim_start_matches('-')
            .parse()
            .map_err(|_| anyhow!("invalid task id: {t}")),
        _ => bail!("missing field 'task'"),
    }
}

fn check_len(body: &str) -> Result<()> {
    if body.len() > MAX_BODY {
        bail!("message too long ({} bytes, max {MAX_BODY})", body.len());
    }
    Ok(())
}

/// Extracts @mentions (`@dev`, `@qa`, `@all`, `@alice`) from text.
pub fn mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, c) in text.char_indices() {
        if c != '@' {
            continue;
        }
        let prev_ok = i == 0 || !text[..i].chars().last().is_some_and(|p| p.is_alphanumeric());
        let rest: String = text[i + 1..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if prev_ok && !rest.is_empty() {
            out.push(rest.to_lowercase());
        }
    }
    out
}

/// Literal prefix of a pattern (up to the first wildcard).
fn literal_prefix(p: &str) -> &str {
    let cut = p.find(['*', '?', '[', '{']).unwrap_or(p.len());
    &p[..cut]
}

fn patterns_overlap(a: &str, b: &str) -> bool {
    let (pa, pb) = (literal_prefix(a), literal_prefix(b));
    pa.starts_with(pb) || pb.starts_with(pa)
}

impl Store {
    pub fn open(path: &str, max_bounces: i64) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self { conn, max_bounces })
    }

    // ---------- admin ----------

    pub fn add_agent(&self, project: &str, name: &str, role: &str) -> Result<String> {
        let valid = |v: &str| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid(project) || !valid(name) || !valid(role) {
            bail!("project, name and role may only contain letters, digits, '_' and '-'");
        }
        if name == SYSTEM || name == "all" {
            bail!("'{name}' is a reserved name");
        }
        let token = new_token()?;
        self.conn.execute(
            "INSERT INTO agents(project,name,role,token_hash,created_at) VALUES(?1,?2,?3,?4,?5)",
            params![project, name.to_lowercase(), role.to_lowercase(), hash_token(&token), now()],
        )?;
        Ok(token)
    }

    pub fn revoke_agent(&self, project: &str, name: &str) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM agents WHERE project=?1 AND name=?2", params![project, name])?)
    }

    pub fn list_agents(&self) -> Result<Vec<(String, String, String)>> {
        let mut st = self.conn.prepare("SELECT project,name,role FROM agents ORDER BY project,role,name")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn auth(&self, token: &str) -> Result<Option<Agent>> {
        Ok(self
            .conn
            .query_row(
                "SELECT project,name,role FROM agents WHERE token_hash=?1",
                params![hash_token(token)],
                |r| Ok(Agent { project: r.get(0)?, name: r.get(1)?, role: r.get(2)? }),
            )
            .optional()?)
    }

    fn agents_of(&self, project: &str) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare("SELECT name,role FROM agents WHERE project=?1")?;
        let rows = st.query_map(params![project], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Resolves targets (agent name, role or `all`) to agent names, excluding the sender.
    fn resolve(&self, project: &str, sender: &str, targets: &[String]) -> Result<(Vec<String>, Vec<String>)> {
        let agents = self.agents_of(project)?;
        let mut out = BTreeSet::new();
        let mut unknown = Vec::new();
        for t in targets {
            let t = t.trim().trim_start_matches('@').to_lowercase();
            if t.is_empty() {
                continue;
            }
            let hits: Vec<_> = agents
                .iter()
                .filter(|(n, r)| t == "all" || *n == t || *r == t)
                .map(|(n, _)| n.clone())
                .collect();
            if hits.is_empty() {
                unknown.push(t);
            }
            out.extend(hits);
        }
        out.remove(sender);
        Ok((out.into_iter().collect(), unknown))
    }

    // ---------- messages ----------

    fn insert_message(
        &self,
        project: &str,
        sender: &str,
        kind: &str,
        task: Option<i64>,
        body: &str,
        recipients: &[String],
    ) -> Result<Option<Outgoing>> {
        if recipients.is_empty() {
            return Ok(None);
        }
        let ts = now();
        self.conn.execute(
            "INSERT INTO messages(project,sender,kind,task_id,body,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
            params![project, sender, kind, task, body, ts],
        )?;
        let id = self.conn.last_insert_rowid();
        for r in recipients {
            self.conn.execute(
                "INSERT OR IGNORE INTO deliveries(msg_id,project,recipient) VALUES(?1,?2,?3)",
                params![id, project, r],
            )?;
        }
        Ok(Some(Outgoing {
            project: project.to_string(),
            recipients: recipients.to_vec(),
            event: json!({"type":"event","msg":{
                "id": id, "from": sender, "kind": kind,
                "task": task.map(|t| format!("T-{t}")), "body": body, "ts": ts,
                "to": recipients }}),
        }))
    }

    /// System message addressed to names/roles.
    fn notify(&self, project: &str, targets: &[String], task: i64, kind: &str, body: &str, exclude: &str) -> Result<Option<Outgoing>> {
        let (rcpt, _) = self.resolve(project, exclude, targets)?;
        self.insert_message(project, SYSTEM, kind, Some(task), body, &rcpt)
    }

    pub fn send(&self, a: &Agent, args: &Value) -> Result<(Value, Vec<Outgoing>)> {
        let body = s(args, "message")?;
        check_len(body)?;
        let mut targets: Vec<String> = match args.get("to") {
            Some(Value::String(v)) => v.split([',', ' ']).map(str::to_string).collect(),
            Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            _ => vec![],
        };
        targets.extend(mentions(body));
        let task = if args.get("task").is_some() { Some(task_id(args)?) } else { None };
        let (rcpt, unknown) = self.resolve(&a.project, &a.name, &targets)?;
        if rcpt.is_empty() {
            bail!("no valid recipients (use an agent name, a role such as dev/qa/ceo, or all); unknown: {unknown:?}");
        }
        let out = self.insert_message(&a.project, &a.name, "message", task, body, &rcpt)?;
        Ok((json!({"sent_to": rcpt, "unknown": unknown}), out.into_iter().collect()))
    }

    /// Unacknowledged messages for an agent.
    pub fn pending(&self, a: &Agent) -> Result<Vec<Value>> {
        let mut st = self.conn.prepare(
            "SELECT m.id,m.sender,m.kind,m.task_id,m.body,m.created_at FROM deliveries d
             JOIN messages m ON m.id=d.msg_id
             WHERE d.project=?1 AND d.recipient=?2 AND d.acked_at IS NULL ORDER BY m.id LIMIT 200",
        )?;
        let rows = st.query_map(params![a.project, a.name], |r| {
            let task: Option<i64> = r.get(3)?;
            Ok(json!({"type":"event","msg":{"id": r.get::<_, i64>(0)?, "from": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?, "task": task.map(|t| format!("T-{t}")),
                "body": r.get::<_, String>(4)?, "ts": r.get::<_, i64>(5)?}}))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn ack(&self, a: &Agent, ids: &[i64]) -> Result<usize> {
        let mut n = 0;
        for id in ids {
            n += self.conn.execute(
                "UPDATE deliveries SET acked_at=?1 WHERE msg_id=?2 AND project=?3 AND recipient=?4 AND acked_at IS NULL",
                params![now(), id, a.project, a.name],
            )?;
        }
        Ok(n)
    }

    pub fn history(&self, a: &Agent, args: &Value) -> Result<Value> {
        let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(20).clamp(1, 200);
        let task = if args.get("task").is_some() { Some(task_id(args)?) } else { None };
        let mut st = self.conn.prepare(
            "SELECT id,sender,kind,task_id,body,created_at FROM messages
             WHERE project=?1 AND (?2 IS NULL OR task_id=?2) ORDER BY id DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![a.project, task, limit], |r| {
            let t: Option<i64> = r.get(3)?;
            Ok(json!({"id": r.get::<_, i64>(0)?, "from": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
                "task": t.map(|t| format!("T-{t}")), "body": r.get::<_, String>(4)?, "ts": r.get::<_, i64>(5)?}))
        })?;
        let mut v: Vec<Value> = rows.collect::<Result<_, _>>()?;
        v.reverse();
        Ok(Value::Array(v))
    }

    // ---------- tasks ----------

    fn task(&self, project: &str, id: i64) -> Result<Value> {
        self.conn
            .query_row(
                "SELECT id,title,goal,acceptance,status,assign_to,assignee,creator,branch,bounces,last_commit
                 FROM tasks WHERE project=?1 AND id=?2",
                params![project, id],
                |r| {
                    let acc: String = r.get(3)?;
                    Ok(json!({"id": format!("T-{}", r.get::<_, i64>(0)?), "title": r.get::<_, String>(1)?,
                        "goal": r.get::<_, String>(2)?,
                        "criteria": serde_json::from_str::<Value>(&acc).unwrap_or(Value::Null),
                        "status": r.get::<_, String>(4)?, "assign_to": r.get::<_, String>(5)?,
                        "assignee": r.get::<_, Option<String>>(6)?, "creator": r.get::<_, String>(7)?,
                        "branch": r.get::<_, String>(8)?, "bounces": r.get::<_, i64>(9)?,
                        "last_commit": r.get::<_, Option<String>>(10)?}))
                },
            )
            .optional()?
            .ok_or_else(|| anyhow!("task T-{id} does not exist"))
    }

    fn set_status(&self, project: &str, id: i64, status: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE tasks SET status=?1, updated_at=?2 WHERE project=?3 AND id=?4",
            params![status, now(), project, id],
        )?;
        Ok(())
    }

    fn require_role(a: &Agent, roles: &[&str], action: &str) -> Result<()> {
        if roles.contains(&a.role.as_str()) || a.role == "human" {
            Ok(())
        } else {
            bail!("your role '{}' cannot {action} (allowed: {roles:?} or human)", a.role)
        }
    }

    pub fn board(&self, a: &Agent, args: &Value) -> Result<Value> {
        let status = opt_s(args, "status");
        let mut st = self.conn.prepare(
            "SELECT id FROM tasks WHERE project=?1 AND (?2 IS NULL OR status=?2) ORDER BY id DESC LIMIT 100",
        )?;
        let ids: Vec<i64> = st.query_map(params![a.project, status], |r| r.get(0))?.collect::<Result<_, _>>()?;
        let tasks: Vec<Value> = ids.iter().rev().map(|id| self.task(&a.project, *id)).collect::<Result<_>>()?;
        let mut rs = self.conn.prepare(
            "SELECT agent,pattern,exclusive,expires_at FROM reservations WHERE project=?1 AND expires_at>?2",
        )?;
        let res: Vec<Value> = rs
            .query_map(params![a.project, now()], |r| {
                Ok(json!({"agent": r.get::<_, String>(0)?, "pattern": r.get::<_, String>(1)?,
                    "exclusive": r.get::<_, i64>(2)? == 1, "expires_at": r.get::<_, i64>(3)?}))
            })?
            .collect::<Result<_, _>>()?;
        Ok(json!({"project": a.project, "tasks": tasks, "reservations": res}))
    }

    pub fn task_create(&self, a: &Agent, args: &Value) -> Result<(Value, Vec<Outgoing>)> {
        Self::require_role(a, &["ceo"], "create tasks")?;
        let title = s(args, "title")?;
        let goal = s(args, "goal")?;
        check_len(goal)?;
        let criteria = str_list(args, "criteria");
        if criteria.is_empty() {
            bail!("every task needs at least one acceptance criterion ('criteria')");
        }
        let assign = opt_s(args, "assign_to").unwrap_or("dev").trim_start_matches('@').to_lowercase();
        let ts = now();
        self.conn.execute(
            "INSERT INTO tasks(project,title,goal,acceptance,status,assign_to,creator,branch,created_at,updated_at)
             VALUES(?1,?2,?3,?4,'assigned',?5,?6,'',?7,?7)",
            params![a.project, title, goal, serde_json::to_string(&criteria)?, assign, a.name, ts],
        )?;
        let id = self.conn.last_insert_rowid();
        let branch = opt_s(args, "branch").map(str::to_string).unwrap_or_else(|| format!("t-{id}"));
        self.conn.execute("UPDATE tasks SET branch=?1 WHERE id=?2", params![branch, id])?;
        let crit = criteria.iter().map(|c| format!("  - {c}")).collect::<Vec<_>>().join("\n");
        let body = format!(
            "🟢 New task T-{id} for @{assign}: {title}\nGoal: {goal}\nAcceptance criteria:\n{crit}\nBranch: {branch}\nCreated by @{}. Claim it with hive_take_task.",
            a.name
        );
        let out = self.notify(&a.project, &[assign.clone()], id, "turn", &body, &a.name)?;
        let warn = if out.is_none() { Some(format!("no agents registered for '{assign}'; the task will wait")) } else { None };
        Ok((json!({"task": format!("T-{id}"), "branch": branch, "warning": warn}), out.into_iter().collect()))
    }

    pub fn task_take(&self, a: &Agent, args: &Value) -> Result<(Value, Vec<Outgoing>)> {
        let id = task_id(args)?;
        let t = self.task(&a.project, id)?;
        let assign_to = t["assign_to"].as_str().unwrap_or_default();
        if assign_to != a.name && assign_to != a.role && a.role != "human" {
            bail!("T-{id} is assigned to '{assign_to}', not to you");
        }
        let n = self.conn.execute(
            "UPDATE tasks SET assignee=?1, status='in_progress', updated_at=?2
             WHERE project=?3 AND id=?4 AND status IN ('assigned','rejected')
               AND (assignee IS NULL OR assignee=?1)",
            params![a.name, now(), a.project, id],
        )?;
        if n == 0 {
            bail!("could not take T-{id}: status {}, assignee {}", t["status"], t["assignee"]);
        }
        let creator = t["creator"].as_str().unwrap_or_default().to_string();
        let out = self.notify(&a.project, &[creator], id, "status", &format!("🛠️ @{} took T-{id}.", a.name), &a.name)?;
        Ok((self.task(&a.project, id)?, out.into_iter().collect()))
    }

    pub fn task_done(&self, a: &Agent, args: &Value) -> Result<(Value, Vec<Outgoing>)> {
        let id = task_id(args)?;
        let summary = s(args, "summary")?;
        check_len(summary)?;
        let commit = opt_s(args, "commit");
        let t = self.task(&a.project, id)?;
        if t["assignee"].as_str() != Some(a.name.as_str()) && a.role != "human" {
            bail!("only the assignee of T-{id} can submit it");
        }
        if t["status"] != "in_progress" {
            bail!("T-{id} is {}; only in_progress tasks can be submitted", t["status"]);
        }
        self.conn.execute(
            "UPDATE tasks SET status='in_qa', last_commit=?1, updated_at=?2 WHERE project=?3 AND id=?4",
            params![commit, now(), a.project, id],
        )?;
        let has_qa = self.agents_of(&a.project)?.iter().any(|(_, r)| r == "qa");
        let target = if has_qa { "qa".to_string() } else { t["creator"].as_str().unwrap_or("ceo").to_string() };
        let crit = t["criteria"]
            .as_array()
            .map(|v| v.iter().filter_map(|c| c.as_str()).map(|c| format!("  - {c}")).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let body = format!(
            "🔎 T-{id} ready for QA ({}). Submitted by @{}.\nSummary: {summary}\nBranch: {} · Commit: {}\nVerify these criteria:\n{crit}\nReply with hive_verdict.",
            t["title"].as_str().unwrap_or_default(),
            a.name,
            t["branch"].as_str().unwrap_or_default(),
            commit.unwrap_or("(not given)")
        );
        let out = self.notify(&a.project, &[target], id, "turn", &body, &a.name)?;
        Ok((self.task(&a.project, id)?, out.into_iter().collect()))
    }

    pub fn task_verdict(&self, a: &Agent, args: &Value) -> Result<(Value, Vec<Outgoing>)> {
        Self::require_role(a, &["qa", "ceo"], "issue verdicts")?;
        let id = task_id(args)?;
        let pass = args.get("approved").and_then(Value::as_bool).ok_or_else(|| anyhow!("missing 'approved' (true/false)"))?;
        let evidence = s(args, "evidence")?;
        check_len(evidence)?;
        let t = self.task(&a.project, id)?;
        if t["status"] != "in_qa" {
            bail!("T-{id} is {}; verdicts only apply to in_qa tasks", t["status"]);
        }
        let creator = t["creator"].as_str().unwrap_or("ceo").to_string();
        let assignee = t["assignee"].as_str().unwrap_or("dev").to_string();
        let branch = t["branch"].as_str().unwrap_or_default();
        let mut outs = Vec::new();
        if pass {
            self.set_status(&a.project, id, "approved")?;
            let body = format!(
                "✅ T-{id} approved by @{} ({}).\nEvidence: {evidence}\nBranch: {branch}. Review it, merge it and close it with hive_close_task.",
                a.name,
                t["title"].as_str().unwrap_or_default()
            );
            outs.extend(self.notify(&a.project, &[creator], id, "turn", &body, &a.name)?);
        } else {
            let bounces = t["bounces"].as_i64().unwrap_or(0) + 1;
            self.conn.execute("UPDATE tasks SET bounces=?1 WHERE project=?2 AND id=?3", params![bounces, a.project, id])?;
            if bounces >= self.max_bounces {
                self.set_status(&a.project, id, "escalated")?;
                let body = format!(
                    "⚠️ T-{id} escalated after {bounces} QA rejections. Last evidence from @{}: {evidence}\nDecide: rethink, split or reassign.",
                    a.name
                );
                outs.extend(self.notify(&a.project, &[creator], id, "turn", &body, &a.name)?);
                outs.extend(self.notify(&a.project, &[assignee], id, "status", &format!("⏸️ T-{id} was escalated to the lead; wait for instructions."), &a.name)?);
            } else {
                self.set_status(&a.project, id, "rejected")?;
                let body = format!(
                    "❌ T-{id} rejected by @{} (attempt {bounces}/{}).\nEvidence: {evidence}\nFix it on branch {branch}, take it again with hive_take_task, then hive_submit.",
                    a.name, self.max_bounces
                );
                outs.extend(self.notify(&a.project, &[assignee], id, "turn", &body, &a.name)?);
            }
        }
        Ok((self.task(&a.project, id)?, outs))
    }

    pub fn task_close(&self, a: &Agent, args: &Value) -> Result<(Value, Vec<Outgoing>)> {
        Self::require_role(a, &["ceo"], "close tasks")?;
        let id = task_id(args)?;
        let note = opt_s(args, "note").unwrap_or("");
        let t = self.task(&a.project, id)?;
        self.set_status(&a.project, id, "closed")?;
        let mut targets = vec![];
        if let Some(r) = t["assignee"].as_str() {
            targets.push(r.to_string());
        }
        targets.push("qa".into());
        let body = format!("🏁 T-{id} closed by @{}. {note}", a.name);
        let out = self.notify(&a.project, &targets, id, "status", &body, &a.name)?;
        Ok((self.task(&a.project, id)?, out.into_iter().collect()))
    }

    // ---------- reservations ----------

    pub fn reserve(&self, a: &Agent, args: &Value) -> Result<Value> {
        let paths: Vec<String> = str_list(args, "paths").into_iter().map(|p| p.trim_start_matches("./").to_string()).collect();
        if paths.is_empty() {
            bail!("missing 'paths' (list of repo-relative paths or patterns)");
        }
        let minutes = args.get("minutes").and_then(Value::as_i64).unwrap_or(60).clamp(1, 24 * 60);
        let exclusive = args.get("exclusive").and_then(Value::as_bool).unwrap_or(true);
        let ts = now();
        self.conn.execute("DELETE FROM reservations WHERE expires_at<=?1", params![ts])?;
        let mut st = self.conn.prepare("SELECT agent,pattern,exclusive FROM reservations WHERE project=?1 AND agent<>?2")?;
        let others: Vec<(String, String, bool)> = st
            .query_map(params![a.project, a.name], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? == 1)))?
            .collect::<Result<_, _>>()?;
        let conflicts: Vec<Value> = paths
            .iter()
            .flat_map(|p| {
                others
                    .iter()
                    .filter(move |(_, op, oex)| (exclusive || *oex) && patterns_overlap(p, op))
                    .map(move |(ag, op, _)| json!({"path": p, "held_by": ag, "pattern": op}))
            })
            .collect();
        if !conflicts.is_empty() {
            return Ok(json!({"ok": false, "conflicts": conflicts,
                "hint": "coordinate with the holder (hive_send) or wait until it is released"}));
        }
        for p in &paths {
            self.conn.execute(
                "INSERT OR REPLACE INTO reservations(project,agent,pattern,exclusive,expires_at) VALUES(?1,?2,?3,?4,?5)",
                params![a.project, a.name, p, exclusive as i64, ts + minutes * 60],
            )?;
        }
        Ok(json!({"ok": true, "reserved": paths, "minutes": minutes, "exclusive": exclusive}))
    }

    pub fn release(&self, a: &Agent, args: &Value) -> Result<Value> {
        let paths: Vec<String> = str_list(args, "paths").into_iter().map(|p| p.trim_start_matches("./").to_string()).collect();
        let n = if paths.is_empty() {
            self.conn.execute("DELETE FROM reservations WHERE project=?1 AND agent=?2", params![a.project, a.name])?
        } else {
            let mut n = 0;
            for p in &paths {
                n += self.conn.execute(
                    "DELETE FROM reservations WHERE project=?1 AND agent=?2 AND pattern=?3",
                    params![a.project, a.name, p],
                )?;
            }
            n
        };
        Ok(json!({"released": n}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open(":memory:", 2).unwrap()
    }

    fn agent(st: &Store, name: &str, role: &str) -> Agent {
        let tok = st.add_agent("demo", name, role).unwrap();
        assert!(tok.starts_with("hw_"));
        st.auth(&tok).unwrap().unwrap()
    }

    #[test]
    fn mentions_parse() {
        assert_eq!(mentions("hi @dev and @QA, mail a@b.com @all"), vec!["dev", "qa", "all"]);
    }

    #[test]
    fn overlap() {
        assert!(patterns_overlap("src/**", "src/auth/x.rs"));
        assert!(!patterns_overlap("src/api/**", "src/auth/**"));
    }

    #[test]
    fn full_loop() {
        let st = store();
        let ceo = agent(&st, "lead", "ceo");
        let dev = agent(&st, "builder", "dev");
        let qa = agent(&st, "checker", "qa");

        // dev cannot create tasks
        assert!(st.task_create(&dev, &json!({"title":"x","goal":"y","criteria":["z"]})).is_err());
        // criteria are mandatory
        assert!(st.task_create(&ceo, &json!({"title":"x","goal":"y"})).is_err());

        let (r, out) = st.task_create(&ceo, &json!({"title":"API","goal":"POST /users","criteria":["tests pass"]})).unwrap();
        assert_eq!(r["task"], "T-1");
        assert_eq!(out[0].recipients, vec!["builder"]);

        // qa cannot take a task assigned to dev
        assert!(st.task_take(&qa, &json!({"task":"T-1"})).is_err());
        st.task_take(&dev, &json!({"task":"T-1"})).unwrap();
        let (_, out) = st.task_done(&dev, &json!({"task":1,"summary":"done","commit":"abc"})).unwrap();
        assert_eq!(out[0].recipients, vec!["checker"]);

        // rejection goes back to dev
        let (_, out) = st.task_verdict(&qa, &json!({"task":1,"approved":false,"evidence":"500"})).unwrap();
        assert_eq!(out[0].recipients, vec!["builder"]);
        st.task_take(&dev, &json!({"task":1})).unwrap();
        st.task_done(&dev, &json!({"task":1,"summary":"fixed"})).unwrap();

        // second rejection with max_bounces=2 escalates to the lead
        let (t, out) = st.task_verdict(&qa, &json!({"task":1,"approved":false,"evidence":"still broken"})).unwrap();
        assert_eq!(t["status"], "escalated");
        assert_eq!(out[0].recipients, vec!["lead"]);

        // pending messages and acknowledgements
        let pend = st.pending(&ceo).unwrap();
        assert!(!pend.is_empty());
        let ids: Vec<i64> = pend.iter().map(|e| e["msg"]["id"].as_i64().unwrap()).collect();
        st.ack(&ceo, &ids).unwrap();
        assert!(st.pending(&ceo).unwrap().is_empty());
    }

    #[test]
    fn approve_and_close() {
        let st = store();
        let ceo = agent(&st, "lead", "ceo");
        let dev = agent(&st, "builder", "dev");
        let qa = agent(&st, "checker", "qa");
        st.task_create(&ceo, &json!({"title":"t","goal":"g","criteria":"- a\n- b"})).unwrap();
        st.task_take(&dev, &json!({"task":"T-1"})).unwrap();
        st.task_done(&dev, &json!({"task":"T-1","summary":"ok"})).unwrap();
        let (_, out) = st.task_verdict(&qa, &json!({"task":"T-1","approved":true,"evidence":"all green"})).unwrap();
        assert_eq!(out[0].recipients, vec!["lead"]);
        assert!(st.task_close(&dev, &json!({"task":"T-1"})).is_err());
        let (t, out) = st.task_close(&ceo, &json!({"task":"T-1"})).unwrap();
        assert_eq!(t["status"], "closed");
        assert_eq!(out[0].recipients, vec!["builder", "checker"]);
    }

    #[test]
    fn send_and_reserve() {
        let st = store();
        let ceo = agent(&st, "lead", "ceo");
        let dev = agent(&st, "builder", "dev");
        let (r, _) = st.send(&ceo, &json!({"message":"@dev please check the README"})).unwrap();
        assert_eq!(r["sent_to"], json!(["builder"]));
        assert!(st.send(&ceo, &json!({"message":"nobody here"})).is_err());

        assert_eq!(st.reserve(&dev, &json!({"paths":["src/**"]})).unwrap()["ok"], true);
        assert_eq!(st.reserve(&ceo, &json!({"paths":["src/main.rs"]})).unwrap()["ok"], false);
        st.release(&dev, &json!({})).unwrap();
        assert_eq!(st.reserve(&ceo, &json!({"paths":["src/main.rs"]})).unwrap()["ok"], true);
    }
}

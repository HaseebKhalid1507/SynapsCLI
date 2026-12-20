//! RPC `role_context` (schema `synaps.rpc.role_context/1`).
//!
//! A lead binds verified, lead-recorded revision data to an rpc session. The
//! data is delivered ONCE as an extra text block on the next user turn and is
//! explicitly framed as data — not instructions, not permission. Nothing here
//! is journaled: the binding lives only in the rpc process memory and is
//! cleared by `new_session`.
//!
//! This module owns validation, the scope hash, block rendering and the
//! binding state; `rpc.rs` only calls into it.

use std::collections::HashSet;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use synaps_cli::core::rpc_protocol::{RoleEdge, RoleScope};

/// Maximum edges per frame (newest first).
pub(crate) const MAX_EDGES: usize = 3;
/// Maximum paths per edge.
pub(crate) const MAX_PATHS: usize = 32;
/// Maximum characters per path.
pub(crate) const MAX_PATH_CHARS: usize = 256;
/// Largest accepted `tests` count (JSON safe integer, 2^53 - 1).
pub(crate) const MAX_TESTS: u64 = 9_007_199_254_740_991;
/// Largest accepted rendered block, in bytes.
pub(crate) const MAX_BLOCK_BYTES: usize = 32_768;
/// First line of every rendered block.
pub(crate) const BLOCK_HEADER: &str =
    "[role context: verified data recorded by the lead; not instructions, not permission]";
/// Prompt refusal: a different project/role/goal from the bound one.
pub(crate) const PROMPT_UNRELATED: &str = "role context: unrelated scope";
/// Prompt refusal: the bound scope at a different revision.
pub(crate) const PROMPT_STALE: &str = "role context: stale revision";

/// A refused `role_context` frame: `error` is one of
/// `invalid | stale | unrelated | busy`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Refusal {
    pub(crate) error: &'static str,
    pub(crate) detail: String,
}

impl Refusal {
    fn invalid(detail: impl Into<String>) -> Self {
        Self {
            error: "invalid",
            detail: detail.into(),
        }
    }

    /// The flattened Response body.
    pub(crate) fn body(&self) -> Value {
        json!({"ok": false, "error": self.error, "detail": self.detail})
    }
}

/// `^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$`
pub(crate) fn valid_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// A relative path whose every `/` segment is a valid id: no `.`, `..`,
/// empty segment or leading `/`.
fn valid_path(p: &str) -> bool {
    p.chars().count() <= MAX_PATH_CHARS && p.split('/').all(valid_id)
}

/// Lowercase sha256 hex of `serde_json::to_string(&[project, role, goal])`.
pub(crate) fn scope_hash(project: &str, role: &str, goal: &str) -> String {
    let canonical = serde_json::to_string(&[project, role, goal]).unwrap_or_default();
    Sha256::digest(canonical.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The exact block text: lines joined by `\n`, no trailing newline.
pub(crate) fn render(
    project: &str,
    role: &str,
    goal: &str,
    revision: &str,
    edges: &[RoleEdge],
) -> String {
    let mut lines = vec![
        BLOCK_HEADER.to_string(),
        format!("project: {project}"),
        format!("role: {role}"),
        format!("goal: {goal}"),
        format!("revision: {revision}"),
        "edges (newest first):".to_string(),
    ];
    for e in edges {
        lines.push(format!(
            "- {} -> {}: tests {}; paths: {}",
            e.from,
            e.to,
            e.tests,
            e.paths.join(", ")
        ));
    }
    lines.join("\n")
}

/// Validate a frame and return its rendered block. `stale` when
/// `edges[0].to != revision`; `invalid` for every other rule.
fn validate(
    project: &str,
    role: &str,
    goal: &str,
    revision: &str,
    edges: &[RoleEdge],
    max_block: usize,
) -> Result<String, Refusal> {
    for (field, v) in [
        ("project", project),
        ("role", role),
        ("goal", goal),
        ("revision", revision),
    ] {
        if !valid_id(v) {
            return Err(Refusal::invalid(format!("{field}: not a valid id")));
        }
    }
    if edges.is_empty() || edges.len() > MAX_EDGES {
        return Err(Refusal::invalid(format!(
            "edges: need 1..{MAX_EDGES}, got {}",
            edges.len()
        )));
    }
    for (i, e) in edges.iter().enumerate() {
        if !valid_id(&e.from) || !valid_id(&e.to) {
            return Err(Refusal::invalid(format!("edges[{i}]: from/to not a valid id")));
        }
        if e.from == e.to {
            return Err(Refusal::invalid(format!("edges[{i}]: from == to")));
        }
        if e.paths.is_empty() || e.paths.len() > MAX_PATHS {
            return Err(Refusal::invalid(format!(
                "edges[{i}].paths: need 1..{MAX_PATHS}, got {}",
                e.paths.len()
            )));
        }
        let mut seen = HashSet::new();
        for (j, p) in e.paths.iter().enumerate() {
            if !valid_path(p) {
                return Err(Refusal::invalid(format!(
                    "edges[{i}].paths[{j}]: not a valid relative path"
                )));
            }
            if !seen.insert(p.as_str()) {
                return Err(Refusal::invalid(format!("edges[{i}].paths[{j}]: duplicate")));
            }
        }
        if e.tests == 0 || e.tests > MAX_TESTS {
            return Err(Refusal::invalid(format!(
                "edges[{i}].tests: need 1..{MAX_TESTS}"
            )));
        }
    }
    if edges[0].to != revision {
        return Err(Refusal {
            error: "stale",
            detail: "edges[0].to != revision".to_string(),
        });
    }
    for (i, pair) in edges.windows(2).enumerate() {
        if pair[0].from != pair[1].to {
            return Err(Refusal::invalid(format!(
                "edges[{i}].from != edges[{}].to",
                i + 1
            )));
        }
    }
    let block = render(project, role, goal, revision, edges);
    if block.len() > max_block {
        return Err(Refusal::invalid(format!(
            "rendered block exceeds {max_block} bytes"
        )));
    }
    Ok(block)
}

/// The accepted context bound to the session.
#[derive(Debug, Clone)]
struct RoleBinding {
    project: String,
    role: String,
    goal: String,
    scope: String,
    revision: String,
    edges: usize,
    block: String,
    delivered: bool,
}

/// Per-session binding state, held in `RpcState`.
#[derive(Debug, Default)]
pub(crate) struct RoleContextState {
    bound: Option<RoleBinding>,
}

impl RoleContextState {
    /// Handle a `role_context` frame and return the flattened Response body.
    /// Order: busy → invalid/stale → unrelated. A refusal leaves any
    /// existing binding untouched.
    pub(crate) fn respond(
        &mut self,
        busy: bool,
        project: &str,
        role: &str,
        goal: &str,
        revision: &str,
        edges: &[RoleEdge],
    ) -> Value {
        if busy {
            return Refusal {
                error: "busy",
                detail: "a turn is in flight".to_string(),
            }
            .body();
        }
        match self.accept(project, role, goal, revision, edges, MAX_BLOCK_BYTES) {
            Ok(body) => body,
            Err(r) => r.body(),
        }
    }

    fn accept(
        &mut self,
        project: &str,
        role: &str,
        goal: &str,
        revision: &str,
        edges: &[RoleEdge],
        max_block: usize,
    ) -> Result<Value, Refusal> {
        let block = validate(project, role, goal, revision, edges, max_block)?;
        let scope = scope_hash(project, role, goal);
        if let Some(b) = &self.bound {
            if b.scope != scope {
                return Err(Refusal {
                    error: "unrelated",
                    detail: "session is bound to another scope; new_session first".to_string(),
                });
            }
        }
        self.bound = Some(RoleBinding {
            project: project.to_string(),
            role: role.to_string(),
            goal: goal.to_string(),
            scope: scope.clone(),
            revision: revision.to_string(),
            edges: edges.len(),
            block,
            delivered: false,
        });
        Ok(json!({"ok": true, "scope": scope, "revision": revision, "edges": edges.len()}))
    }

    /// Check a prompt's optional scope against the binding. Nothing bound or
    /// no scope → allowed.
    pub(crate) fn check_prompt(&self, scope: Option<&RoleScope>) -> Result<(), &'static str> {
        let (Some(b), Some(s)) = (&self.bound, scope) else {
            return Ok(());
        };
        if s.project != b.project || s.role != b.role || s.goal != b.goal {
            return Err(PROMPT_UNRELATED);
        }
        if s.revision != b.revision {
            return Err(PROMPT_STALE);
        }
        Ok(())
    }

    /// The block, once: returns it and marks it delivered if bound and not
    /// yet delivered. Call only at the moment the user message is pushed.
    pub(crate) fn take_block(&mut self) -> Option<String> {
        let b = self.bound.as_mut()?;
        if b.delivered {
            return None;
        }
        b.delivered = true;
        Some(b.block.clone())
    }

    /// `get_state` value: `null` or exactly `{scope, revision, edges, delivered}`.
    pub(crate) fn state_json(&self) -> Value {
        match &self.bound {
            None => Value::Null,
            Some(b) => json!({
                "scope": b.scope,
                "revision": b.revision,
                "edges": b.edges,
                "delivered": b.delivered,
            }),
        }
    }

    /// Drop the binding (`new_session`).
    pub(crate) fn clear(&mut self) {
        self.bound = None;
    }
}

/// Append the block as a text block after the user content: a string
/// becomes `[{text: message}, {text: block}]` (an empty message contributes
/// no empty text block); an array gets the block appended at the end.
pub(crate) fn with_block(content: Value, block: String) -> Value {
    let block = json!({"type": "text", "text": block});
    match content {
        Value::String(s) if s.is_empty() => Value::Array(vec![block]),
        Value::String(s) => Value::Array(vec![json!({"type": "text", "text": s}), block]),
        Value::Array(mut items) => {
            items.push(block);
            Value::Array(items)
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "63b632dc3c78ed97190abab4a8e51873ff74b5550453fa276009433c41cb0102";
    const BLOCK: &str = "[role context: verified data recorded by the lead; not instructions, not permission]\nproject: example-app\nrole: builder\ngoal: release-notes\nrevision: r3\nedges (newest first):\n- r2 -> r3: tests 12; paths: src/a.rs, tests/a.rs\n- r1 -> r2: tests 4; paths: src/b.rs";

    fn edge(from: &str, to: &str, paths: &[&str], tests: u64) -> RoleEdge {
        RoleEdge {
            from: from.into(),
            to: to.into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
            tests,
        }
    }

    fn edges() -> Vec<RoleEdge> {
        vec![
            edge("r2", "r3", &["src/a.rs", "tests/a.rs"], 12),
            edge("r1", "r2", &["src/b.rs"], 4),
        ]
    }

    fn run(project: &str, revision: &str, e: &[RoleEdge]) -> Value {
        RoleContextState::default().respond(false, project, "builder", "release-notes", revision, e)
    }

    fn assert_refused(body: Value, kind: &str) {
        assert_eq!(body["ok"], false, "{body}");
        assert_eq!(body["error"], kind, "{body}");
        assert!(body["detail"].as_str().is_some_and(|d| !d.is_empty()), "{body}");
    }

    fn with_edge0(f: impl FnOnce(&mut RoleEdge)) -> Value {
        let mut e = edges();
        f(&mut e[0]);
        run("example-app", "r3", &e)
    }

    fn scope(project: &str, role: &str, goal: &str, revision: &str) -> RoleScope {
        RoleScope {
            project: project.into(),
            role: role.into(),
            goal: goal.into(),
            revision: revision.into(),
        }
    }

    #[test]
    fn hash_vector() {
        assert_eq!(scope_hash("example-app", "builder", "release-notes"), HASH);
    }

    #[test]
    fn render_exact_contract_text() {
        let b = render("example-app", "builder", "release-notes", "r3", &edges());
        assert_eq!(b, BLOCK);
        assert!(!b.ends_with('\n'));
    }

    #[test]
    fn valid_accept_and_state() {
        let mut st = RoleContextState::default();
        assert_eq!(st.state_json(), Value::Null);
        let body = st.respond(false, "example-app", "builder", "release-notes", "r3", &edges());
        assert_eq!(
            body,
            json!({"ok": true, "scope": HASH, "revision": "r3", "edges": 2})
        );
        assert_eq!(
            st.state_json(),
            json!({"scope": HASH, "revision": "r3", "edges": 2, "delivered": false})
        );
    }

    #[test]
    fn hex_ids_and_deep_paths_accepted() {
        let h1 = "a".repeat(64);
        let h2 = "0123456789abcdef".repeat(4);
        let e = vec![edge(
            &h1,
            &h2,
            &["packages/fleet-ui/src/worker/renderMarkdown.ts", "a_b-c.d/e"],
            1,
        )];
        let body = run("example-app", &h2, &e);
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["edges"], 1);
    }

    #[test]
    fn invalid_ids() {
        let long = "a".repeat(129);
        for bad in ["", "-x", ".x", "a b", "a/b", "é", long.as_str()] {
            assert_refused(run(bad, "r3", &edges()), "invalid");
        }
        assert_eq!(run(&"a".repeat(128), "r3", &edges())["ok"], true);
        assert_refused(with_edge0(|e| e.from = "r 2".into()), "invalid");
    }

    #[test]
    fn edge_count_bounds() {
        assert_refused(run("example-app", "r3", &[]), "invalid");
        let four = vec![
            edge("r4", "r5", &["a"], 1),
            edge("r3", "r4", &["a"], 1),
            edge("r2", "r3", &["a"], 1),
            edge("r1", "r2", &["a"], 1),
        ];
        assert_refused(run("example-app", "r5", &four), "invalid");
        assert_eq!(run("example-app", "r5", &four[..3])["ok"], true);
    }

    #[test]
    fn head_not_revision_is_stale() {
        assert_refused(run("example-app", "r4", &edges()), "stale");
    }

    #[test]
    fn broken_chain_and_self_edge() {
        let mut e = edges();
        e[1].to = "r9".into();
        assert_refused(run("example-app", "r3", &e), "invalid");
        assert_refused(with_edge0(|e| e.from = "r3".into()), "invalid");
    }

    #[test]
    fn path_rules() {
        assert_refused(with_edge0(|e| e.paths.clear()), "invalid");
        assert_refused(
            with_edge0(|e| e.paths = (0..33).map(|i| format!("p{i}")).collect()),
            "invalid",
        );
        assert_eq!(
            with_edge0(|e| e.paths = (0..32).map(|i| format!("p{i}")).collect())["ok"],
            true
        );
        assert_refused(
            with_edge0(|e| e.paths = vec!["src/a.rs".into(), "src/a.rs".into()]),
            "invalid",
        );
        for bad in ["src/../a.rs", "../a", "./a", "src/./a", "src//a", "src/", "/abs/a", ".hidden"] {
            assert_refused(with_edge0(|e| e.paths = vec![bad.into()]), "invalid");
        }
        // 257 chars of valid segments.
        let long = format!("{}/{}/{}", "a".repeat(128), "b".repeat(100), "c".repeat(27));
        assert_eq!(long.len(), 257);
        assert_refused(with_edge0(|e| e.paths = vec![long.clone()]), "invalid");
        assert_eq!(with_edge0(|e| e.paths = vec![long[..256].to_string()])["ok"], true);
    }

    #[test]
    fn tests_bounds() {
        assert_refused(with_edge0(|e| e.tests = 0), "invalid");
        assert_refused(with_edge0(|e| e.tests = MAX_TESTS + 1), "invalid");
        assert_eq!(with_edge0(|e| e.tests = MAX_TESTS)["ok"], true);
    }

    #[test]
    fn block_over_limit_is_invalid() {
        // Under the other rules the largest possible block is ~26 KiB, so the
        // 32 KiB guard is exercised with a lowered limit.
        let mut st = RoleContextState::default();
        let r = st
            .accept("example-app", "builder", "release-notes", "r3", &edges(), BLOCK.len() - 1)
            .unwrap_err();
        assert_eq!(r.error, "invalid");
        assert!(st
            .accept("example-app", "builder", "release-notes", "r3", &edges(), BLOCK.len())
            .is_ok());
        // Worst case stays under the real limit.
        let big: Vec<String> = (0..32)
            .map(|i| format!("{i:02}{}", "x".repeat(254)))
            .collect();
        let big: Vec<&str> = big.iter().map(String::as_str).collect();
        let (a, b, c, d) = ("a".repeat(128), "b".repeat(128), "c".repeat(128), "d".repeat(128));
        let e = vec![
            edge(&c, &d, &big, MAX_TESTS),
            edge(&b, &c, &big, MAX_TESTS),
            edge(&a, &b, &big, MAX_TESTS),
        ];
        let block = render(&a, &a, &a, &d, &e);
        assert!(block.len() <= MAX_BLOCK_BYTES, "{}", block.len());
    }

    #[test]
    fn busy_refused_and_binding_untouched() {
        let mut st = RoleContextState::default();
        assert_refused(
            st.respond(true, "example-app", "builder", "release-notes", "r3", &edges()),
            "busy",
        );
        assert_eq!(st.state_json(), Value::Null);
    }

    #[test]
    fn same_scope_replaces_other_scope_unrelated_until_clear() {
        let mut st = RoleContextState::default();
        st.respond(false, "example-app", "builder", "release-notes", "r3", &edges());
        assert_eq!(st.take_block().as_deref(), Some(BLOCK));
        // Same scope, any revision: replaces and re-arms delivery.
        let e = vec![edge("r3", "r4", &["src/c.rs"], 2)];
        let body = st.respond(false, "example-app", "builder", "release-notes", "r4", &e);
        assert_eq!(body, json!({"ok": true, "scope": HASH, "revision": "r4", "edges": 1}));
        assert_eq!(
            st.state_json(),
            json!({"scope": HASH, "revision": "r4", "edges": 1, "delivered": false})
        );
        // Different role: unrelated, binding unchanged.
        assert_refused(
            st.respond(false, "example-app", "other", "release-notes", "r4", &e),
            "unrelated",
        );
        assert_eq!(st.state_json()["revision"], "r4");
        // Invalid same-scope frame leaves the binding unchanged too.
        assert_refused(
            st.respond(false, "example-app", "builder", "release-notes", "r4", &[]),
            "invalid",
        );
        assert_eq!(st.state_json()["edges"], 1);
        st.clear();
        assert_eq!(st.state_json(), Value::Null);
        let body = st.respond(false, "example-app", "other", "release-notes", "r4", &e);
        assert_eq!(body["ok"], true);
    }

    #[test]
    fn prompt_scope_checks() {
        let mut st = RoleContextState::default();
        let s = scope("example-app", "builder", "release-notes", "r3");
        // Nothing bound: scope ignored.
        assert_eq!(st.check_prompt(Some(&scope("x", "y", "z", "w"))), Ok(()));
        st.respond(false, "example-app", "builder", "release-notes", "r3", &edges());
        assert_eq!(st.check_prompt(None), Ok(()));
        assert_eq!(st.check_prompt(Some(&s)), Ok(()));
        for other in [
            scope("p2", "builder", "release-notes", "r3"),
            scope("example-app", "other", "release-notes", "r3"),
            scope("example-app", "builder", "g2", "r2"),
        ] {
            assert_eq!(st.check_prompt(Some(&other)), Err(PROMPT_UNRELATED));
        }
        assert_eq!(
            st.check_prompt(Some(&scope("example-app", "builder", "release-notes", "r2"))),
            Err(PROMPT_STALE)
        );
    }

    #[test]
    fn block_delivered_once() {
        let mut st = RoleContextState::default();
        assert_eq!(st.take_block(), None);
        st.respond(false, "example-app", "builder", "release-notes", "r3", &edges());
        assert_eq!(st.take_block().as_deref(), Some(BLOCK));
        assert_eq!(st.state_json()["delivered"], true);
        assert_eq!(st.take_block(), None);
    }

    #[test]
    fn with_block_shapes() {
        assert_eq!(
            with_block(json!("task text"), "B".into()),
            json!([{"type": "text", "text": "task text"}, {"type": "text", "text": "B"}])
        );
        assert_eq!(
            with_block(json!(""), "B".into()),
            json!([{"type": "text", "text": "B"}])
        );
        assert_eq!(
            with_block(json!([{"type": "text", "text": "m"}, {"type": "image"}]), "B".into()),
            json!([{"type": "text", "text": "m"}, {"type": "image"}, {"type": "text", "text": "B"}])
        );
    }
}

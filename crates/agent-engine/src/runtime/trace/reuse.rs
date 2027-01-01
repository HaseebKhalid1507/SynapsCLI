//! Local evidence about OpenAI-compatible streams. A matching translated
//! prefix is not proof of a provider hit. Never serialize an identity tag.
use super::{UsageMeta, UsageProvenance};
use serde::Serialize;
use serde_json::Value;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Terminal {
    Completed,
    Retry,
    Failed,
    Canceled,
    Dropped,
}

#[derive(Debug, Serialize)]
pub(crate) struct Evidence {
    status: &'static str,
    terminal: Terminal,
    sequence: u64,
    retried: bool,
    affinity: bool,
    failover: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_input: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_read: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<Changes>,
}

#[derive(Debug, Serialize)]
struct Changes {
    route: bool,
    model: bool,
    system: bool,
    tools: bool,
    settings: bool,
    history: bool,
    affinity: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<bool>,
}

#[derive(Clone, Copy)]
struct Shape {
    route: u64,
    model: u64,
    system: u64,
    tools: u64,
    settings: u64,
    history: u64,
    count: usize,
    affinity: Option<u64>,
    account: Option<u64>,
}

#[derive(Clone, Copy)]
struct Previous {
    shape: Option<Shape>,
    input: u64,
    read: u64,
    end: Instant,
}

#[derive(Default)]
struct State {
    generation: u64,
    previous: Option<Previous>,
}

#[derive(Default)]
pub(crate) struct Chain {
    key: RandomState,
    state: Mutex<State>,
}

impl Chain {
    // Take, don't clone: overlapping requests cannot both claim a predecessor.
    fn advance(&self) -> (u64, Option<Previous>) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.generation = s.generation.wrapping_add(1);
        (s.generation, s.previous.take())
    }

    pub(crate) fn clear(&self) {
        self.advance();
    }
}

pub(crate) struct Probe {
    chain: Arc<Chain>,
    generation: u64,
    prior: Option<Previous>,
    shape: Option<Shape>,
    changes: Option<Changes>,
    affinity: bool,
    failover: bool,
    retried: bool,
    start: Instant,
}

impl Probe {
    pub(crate) fn begin(
        chain: &Arc<Chain>,
        route: (&str, &str),
        body: &Value,
        bytes: usize,
        account: Option<&str>,
        rollover: bool,
    ) -> Self {
        let (generation, previous) = chain.advance();
        let prior = previous.filter(|_| !rollover);
        let (shape, changes) = compare(
            &chain.key,
            route,
            body,
            bytes,
            account,
            prior.and_then(|p| p.shape),
        );
        Self {
            chain: Arc::clone(chain),
            generation,
            prior,
            shape,
            changes,
            affinity: body.get("prompt_cache_key").is_some(),
            failover: false,
            retried: false,
            start: Instant::now(),
        }
    }

    pub(crate) fn retry(&mut self) {
        self.retried = true;
        self.prior = None;
        self.changes = None;
    }

    pub(crate) fn failover(&mut self, account: &str) {
        self.failover = true;
        if let Some(shape) = &mut self.shape {
            shape.account = Some(self.chain.key.hash_one(account));
        }
    }

    pub(crate) fn finish(&mut self, terminal: Terminal, usage: Option<&UsageMeta>) -> Evidence {
        let mut state = self.chain.state.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = state.generation == self.generation;
        let prior = self.prior.take().filter(|_| fresh && !self.failover);
        let mut status = "unknown";
        if let Some(u) = usage.filter(|u| u.provenance == UsageProvenance::ProviderReported) {
            if let (Some(input), Some(read)) = (u.input_tokens, u.cache_read_tokens) {
                if read > input || u.cache_write_tokens.unwrap_or_default() > input - read {
                    status = "invalid";
                } else if input > 0 {
                    status = "reported";
                    if fresh && terminal == Terminal::Completed && !self.retried && !self.failover {
                        state.previous = Some(Previous {
                            shape: self.shape,
                            input,
                            read,
                            end: Instant::now(),
                        });
                    }
                }
            }
        }
        Evidence {
            status,
            terminal,
            sequence: self.generation,
            retried: self.retried,
            affinity: self.affinity,
            failover: self.failover,
            previous_input: prior.map(|p| p.input),
            previous_read: prior.map(|p| p.read),
            idle_ms: prior.map(|p| self.start.saturating_duration_since(p.end).as_millis() as u64),
            changes: self.changes.take().filter(|_| prior.is_some()),
        }
    }
}

// Compare the translated JSON, not the internal messages, and never claim
// upstream byte identity (a remote broker can reserialize the payload).
// Cap additional work on image-heavy requests; compare a prefix by item,
// so normal appends don't look like edits. No extra serialization or clone.
const MAX_BYTES: usize = 2 * 1024 * 1024;
fn compare(
    key: &RandomState,
    route: (&str, &str),
    body: &Value,
    bytes: usize,
    account: Option<&str>,
    previous: Option<Shape>,
) -> (Option<Shape>, Option<Changes>) {
    let Some(object) = body.as_object().filter(|_| bytes <= MAX_BYTES) else {
        return (None, None);
    };
    let Some(items) = object
        .get("input")
        .or_else(|| object.get("messages"))
        .and_then(Value::as_array)
    else {
        return (None, None);
    };
    let mut settings = key.build_hasher();
    for (name, value) in object {
        if !matches!(
            name.as_str(),
            "model" | "instructions" | "tools" | "prompt_cache_key" | "messages" | "input"
        ) {
            (name, value).hash(&mut settings);
        }
    }
    let split = items
        .iter()
        .take_while(|v| matches!(v["role"].as_str(), Some("system" | "developer")))
        .count();
    let (system, history) = items.split_at(split);
    let mut digest = key.build_hasher();
    let (head, tail) = history.split_at(previous.map_or(0, |p| p.count.min(history.len())));
    for item in head {
        item.hash(&mut digest)
    }
    let prefix = digest.finish();
    for item in tail {
        item.hash(&mut digest)
    }
    let now = Shape {
        route: key.hash_one(route),
        model: key.hash_one(object.get("model")),
        system: key.hash_one((object.get("instructions"), system)),
        tools: key.hash_one(object.get("tools")),
        settings: settings.finish(),
        history: digest.finish(),
        count: history.len(),
        affinity: object.get("prompt_cache_key").map(|v| key.hash_one(v)),
        account: account.map(|v| key.hash_one(v)),
    };
    let changes = previous.map(|old| Changes {
        route: now.route != old.route,
        model: now.model != old.model,
        system: now.system != old.system,
        tools: now.tools != old.tools,
        settings: now.settings != old.settings,
        history: now.count < old.count || prefix != old.history,
        affinity: now.affinity != old.affinity,
        account: (now.account.is_some() || old.account.is_some())
            .then_some(now.account != old.account),
    });
    (Some(now), changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prepare(chain: &Arc<Chain>, body: &Value) -> Probe {
        Probe::begin(
            chain,
            ("provider", "secret-endpoint"),
            body,
            100,
            Some("secret-account"),
            false,
        )
    }

    fn finish(p: &mut Probe, read: u64) -> Value {
        serde_json::to_value(p.finish(
            Terminal::Completed,
            Some(&super::super::openai::provider_usage(100, 2, read)),
        ))
        .unwrap()
    }

    #[test]
    fn appends_and_edits_have_distinct_evidence_without_leaking_content() {
        let chain: Arc<Chain> = Arc::default();
        for field in ["messages", "input"] {
            chain.clear();
            let mut body = json!({"prompt_cache_key":"secret-key","tools":["secret-tool"],
                (field):[{"role":"system","content":"secret-system"},{"role":"user","content":"secret-text"}]});
            let first = finish(&mut prepare(&chain, &body), 0);
            assert_eq!(first["status"], "reported");
            assert!(first.get("changes").is_none());
            body[field]
                .as_array_mut()
                .unwrap()
                .push(json!({"role":"user","content":"append"}));
            let second = finish(&mut prepare(&chain, &body), 70);
            assert_eq!(second["previous_read"], 0);
            assert_eq!(second["previous_input"], 100);
            assert_eq!(second["affinity"], true);
            assert!(second["changes"]
                .as_object()
                .unwrap()
                .values()
                .all(|v| v == false));
            body[field][0]["content"] = json!("edit");
            body[field][1]["content"] = json!("edit");
            body["model"] = json!("other");
            body["tools"] = json!([]);
            body["temperature"] = json!(0.5);
            body["prompt_cache_key"] = json!("new");
            let mut p = Probe::begin(
                &chain,
                ("provider", "different"),
                &body,
                100,
                Some("different"),
                false,
            );
            let third = finish(&mut p, 100);
            assert_eq!(third["changes"].as_object().unwrap().len(), 8);
            assert!(third["changes"]
                .as_object()
                .unwrap()
                .values()
                .all(|v| v == true));
            assert!(!json!([first, second, third]).to_string().contains("secret"));
        }
    }

    #[test]
    fn missing_invalid_and_failed_attempts_never_seed_a_comparison() {
        let chain: Arc<Chain> = Arc::default();
        let body = json!({"input":[1]});
        let usage = super::super::openai::provider_usage(100, 1, 2);
        for terminal in [
            Terminal::Retry,
            Terminal::Canceled,
            Terminal::Dropped,
            Terminal::Failed,
        ] {
            prepare(&chain, &body).finish(terminal, Some(&usage));
            assert!(finish(&mut prepare(&chain, &body), 50)
                .get("changes")
                .is_none());
        }
        for (read, write, status) in [
            (None, None, "unknown"),
            (Some(101), None, "invalid"),
            (Some(99), Some(2), "invalid"),
        ] {
            let u = UsageMeta {
                cache_read_tokens: read,
                cache_write_tokens: write,
                ..usage
            };
            let row = prepare(&chain, &body).finish(Terminal::Completed, Some(&u));
            assert_eq!(row.status, status);
            assert!(finish(&mut prepare(&chain, &body), 20)
                .get("previous_read")
                .is_none());
        }
    }

    #[test]
    fn history_replacement_ends_comparison_even_with_the_same_session_id() {
        let mut runtime = crate::Runtime::new_headless();
        runtime.set_session_id(Some("same".into()));
        let chain = runtime.trace_context().reuse;
        let body = json!({"input":[1]});
        finish(&mut prepare(&chain, &body), 1);
        runtime.reset_context_continuation("same", &[]);
        assert!(finish(&mut prepare(&chain, &body), 2)
            .get("previous_input")
            .is_none());
        runtime.begin_conversation(Some("same".into()));
        assert!(finish(&mut prepare(&chain, &body), 3)
            .get("previous_input")
            .is_none());
        runtime.set_session_id(Some("other".into()));
        assert!(finish(&mut prepare(&chain, &body), 4)
            .get("previous_input")
            .is_none());
    }

    #[test]
    fn late_completion_reset_and_oversize_requests_are_conservative() {
        let chain: Arc<Chain> = Arc::default();
        let body = json!({"input":[1]});
        let mut late = prepare(&chain, &body);
        finish(&mut prepare(&chain, &body), 32);
        finish(&mut late, 100);
        assert_eq!(finish(&mut prepare(&chain, &body), 5)["previous_read"], 32);
        let mut current = prepare(&chain, &body);
        chain.clear();
        finish(&mut current, 100);
        assert!(finish(&mut prepare(&chain, &body), 1)
            .get("previous_read")
            .is_none());
        let mut skip = Probe::begin(&chain, ("p", "url"), &body, MAX_BYTES + 1, None, false);
        assert!(finish(&mut skip, 2).get("changes").is_none());
        assert!(finish(&mut prepare(&chain, &body), 3)
            .get("changes")
            .is_none());
        let mut roll = Probe::begin(&chain, ("p", "url"), &body, 100, None, true);
        assert!(finish(&mut roll, 4).get("previous_read").is_none());
        let mut hop = prepare(&chain, &body);
        hop.failover("new");
        hop.retry();
        let row = finish(&mut hop, 10);
        assert_eq!(row["failover"], true);
        assert!(row.get("previous_read").is_none());
        assert_eq!(row["retried"], true);
        let next = finish(&mut prepare(&chain, &body), 40);
        assert!(next.get("previous_read").is_none());
        assert_eq!(next["sequence"], row["sequence"].as_u64().unwrap() + 1);
    }
}

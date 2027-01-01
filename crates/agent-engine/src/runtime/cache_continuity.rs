//! Local cache evidence for native Messages requests. One accepted request
//! per chain, never a history of attempts. Only Evidence is serialized.
use super::api::{ApiOptions, KeepWarmMode};
use super::image_retention::Retention;
use super::keepwarm::{CacheAnchor, CacheAnchorState};
use super::openai::catalog::CodexRequestRole;
use super::request::marked_digest;
use super::telemetry::UsageRecord;
use super::trace::{CacheMissReason, ServerCacheDiagnosis};
use crate::core::config::CacheTtl;
use crate::session::cache_keepwarm::{age, governing_ttl, honoured_ttl, TtlEvidence};
use crate::SharedMessage;
use serde::Serialize;
use std::hash::{BuildHasher, RandomState};
use std::sync::{atomic::Ordering, Arc, OnceLock};

/// In-memory equality only. Never persist an account, endpoint or their tags.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Tag(u64);

impl std::fmt::Debug for Tag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<private>")
    }
}

pub(super) fn tag(value: &str) -> Tag {
    static HASH: OnceLock<RandomState> = OnceLock::new();
    Tag(HASH.get_or_init(RandomState::new).hash_one(value))
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Accepted {
    binding: Option<Tag>,
    route: Tag,
    ttl: CacheTtl,
    retired: usize,
    streak: usize,
    anchor: Option<Marker>,
}

/// Coordinates after sanitation. The lookback counts top-level blocks,
/// including the proposed marker itself, not nested tool-result content.
#[derive(Clone, Copy, Debug)]
struct Marker {
    message: usize,
    block: usize,
    ordinal: usize,
    digest: u64,
}

fn proposed(messages: &[SharedMessage]) -> Option<Marker> {
    let mut ordinal = 0;
    let mut first = None;
    for (message, m) in messages.iter().enumerate() {
        let Some(blocks) = m["content"].as_array() else {
            ordinal += 1;
            continue;
        };
        for (block, b) in blocks.iter().enumerate() {
            if b.get("cache_control").is_some() {
                // Require two distinct markers. A shared tail must not move.
                if let Some(marker) = first {
                    return Some(marker);
                }
                first = Some(Marker {
                    message,
                    block,
                    ordinal,
                    digest: 0,
                });
            }
            ordinal += 1;
        }
    }
    None
}

/// Move, never add, the retention marker. Verify the entire old marked
/// wire message and its predecessors byte-for-byte by digest. On a changed
/// history, missing block, or any doubt keep the ordinary placement.
fn move_back(messages: &[SharedMessage], old: Marker, new: Marker) -> Option<Vec<SharedMessage>> {
    if old.message >= new.message {
        return None;
    }
    messages.get(old.message)?["content"]
        .get(old.block)?
        .as_object()?;
    let mut copy = messages.to_vec();
    let marker = Arc::make_mut(&mut copy[new.message])["content"][new.block]
        .as_object_mut()?
        .remove("cache_control")?;
    Arc::make_mut(&mut copy[old.message])["content"][old.block]["cache_control"] = marker;
    (marked_digest(&copy[..=old.message]) == old.digest).then_some(copy)
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Evidence {
    binding: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    age_secs: Option<u64>,
    ttl_secs: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_cached: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prefix_changed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    images: Option<Images>,
    #[serde(skip_serializing_if = "Option::is_none")]
    read_shortfall: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    likely_cause: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, Serialize)]
struct Images {
    previous_retired: Option<usize>,
    retired: usize,
    projected_extra: usize,
    trigger: Option<&'static str>,
    streak: usize,
    previous: Option<usize>,
    proposed: Option<usize>,
    actual: Option<usize>,
    block_gap: Option<usize>,
    sticky: bool,
}

pub(super) struct Plan {
    accepted: Accepted,
    evidence: Evidence,
    rollover: bool,
    pub messages: Option<Vec<SharedMessage>>,
}

impl Plan {
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        options: &ApiOptions,
        messages: &[SharedMessage],
        identity: u64,
        route: Tag,
        binding: Option<Tag>,
        ttl: CacheTtl,
        anchored: bool,
        original: Retention,
        projected: Retention,
    ) -> Self {
        let (state, last) = options
            .cache_anchor
            .as_ref()
            .map(|cell| cell.previous())
            .unwrap_or_default();
        let now = CacheAnchor::now();
        let age_secs = last
            .and(state.anchor)
            .map(|a| age(&a, now.mono, now.wall).as_secs());
        let previous_cached = last
            .and(state.usage)
            .map(|u| u.read.saturating_add(u.write));
        let ttl_secs = history_ttl(options, &state, last.map_or(ttl, |a| a.ttl));
        let rollover = options.context_rollover.is_some_and(|r| r.first_request);
        let prefix_changed = state
            .prefix
            .zip(last)
            .map(|(p, a)| p.identity != identity || a.route != route || a.ttl != ttl);
        let binding_change = match (last.and_then(|a| a.binding), binding) {
            (Some(a), Some(b)) if a == b => "same",
            (Some(_), Some(_)) => "changed",
            _ => "unknown",
        };
        let compatible = !rollover
            && prefix_changed == Some(false)
            && last.is_some_and(|a| a.binding == binding)
            && age_secs.is_some_and(|age| age < ttl_secs)
            && previous_cached.is_some_and(|tokens| tokens > 0);
        let worker = options.codex_request_role == CodexRequestRole::Worker;
        let current = options.retention;
        let retired = current.retired + projected.retired;
        let prior = last.map(|a| a.retired);
        let replay = options
            .keepwarm
            .as_ref()
            .is_some_and(|k| k.mode == KeepWarmMode::Replay);
        let fresh = prior.is_some_and(|n| n < retired) && !rollover;
        let previous = last.and_then(|a| a.anchor);
        let candidate = (worker && anchored && options.compaction.is_none())
            .then(|| proposed(messages))
            .flatten();
        let gap = previous
            .zip(candidate)
            .and_then(|(old, new)| new.ordinal.checked_sub(old.ordinal));
        let old_streak = last.map_or(0, |a| a.streak);
        let streak = if replay && prior == Some(retired) && compatible {
            old_streak
        } else if fresh && options.keepwarm.is_none() {
            if compatible {
                old_streak.saturating_add(1)
            } else {
                1
            }
        } else {
            0
        };
        // During a chain of rewrites the usual marker can leap beyond the
        // previous entry. Advance again on the first ordinary round. A tool
        // ping replays its round's marker without consuming another round.
        let mut replacement = None;
        let mut actual = candidate;
        if compatible
            && old_streak > 0
            && (streak >= 2 || (replay && prior == Some(retired)))
            && gap.is_some_and(|n| n >= 20)
            && projected.retired == 0
        {
            if let (Some(old), Some(new)) = (previous, candidate) {
                replacement = move_back(messages, old, new);
                if replacement.is_some() {
                    actual = Some(old);
                }
            }
        }
        // Only a retiring round can need its mark on the next request.
        // Do not rehash long histories on ordinary turns or on sticky hits.
        if streak > 0 && replacement.is_none() {
            if let Some(marker) = &mut actual {
                marker.digest = marked_digest(&messages[..=marker.message]);
            }
        }
        let images = (retired > 0 || candidate.is_some()).then_some(Images {
            previous_retired: prior,
            retired,
            projected_extra: projected.retired.saturating_sub(original.retired),
            trigger: match (
                fresh,
                current.over_count || projected.over_count,
                current.over_bytes || projected.over_bytes,
            ) {
                (true, true, true) => Some("count_and_bytes"),
                (true, true, false) => Some("count"),
                (true, false, true) => Some("bytes"),
                _ => None,
            },
            streak,
            previous: previous.map(|a| a.message),
            proposed: candidate.map(|a| a.message),
            actual: actual.map(|a| a.message),
            block_gap: gap,
            sticky: replacement.is_some(),
        });
        Self {
            messages: replacement,
            rollover,
            accepted: Accepted {
                binding,
                route,
                ttl,
                retired,
                streak,
                anchor: actual,
            },
            evidence: Evidence {
                binding: binding_change,
                age_secs,
                ttl_secs,
                previous_cached,
                prefix_changed,
                images,
                read_shortfall: None,
                likely_cause: None,
            },
        }
    }

    pub fn accepted(&self, binding: Option<Tag>) -> Accepted {
        if self.accepted.binding == binding {
            self.accepted
        } else {
            Accepted {
                binding,
                anchor: None,
                streak: 0,
                ..self.accepted
            }
        }
    }

    pub fn evidence(
        &self,
        usage: &UsageRecord,
        server: Option<ServerCacheDiagnosis>,
        hop: bool,
        changed: bool,
    ) -> Evidence {
        let mut e = self.evidence;
        if hop {
            e.binding = "failover";
        } else if changed {
            e.binding = "refresh_changed";
        }
        // Only report a shortfall against observed usage. Divergence can
        // accompany a full hit; missing usage is not evidence of a miss.
        if usage.cache_write > 0 || usage.input > 0 || usage.cache_read > 0 {
            e.read_shortfall = e
                .previous_cached
                .and_then(|n| n.checked_sub(usage.cache_read))
                .filter(|n| *n > 0);
        }
        if e.read_shortfall.is_some() {
            e.likely_cause = Some(if hop {
                "account_failover"
            } else if changed || e.binding == "changed" {
                "account_changed"
            } else if self.rollover {
                "rollover"
            } else if e.age_secs.is_some_and(|age| age >= e.ttl_secs) {
                "possible_expiry"
            } else if let Some(
                reason @ (CacheMissReason::ModelChanged
                | CacheMissReason::SystemChanged
                | CacheMissReason::ToolsChanged),
            ) = server.map(|d| d.reason)
            {
                reason.as_str()
            } else if e.prefix_changed == Some(true) {
                "prefix_changed"
            } else if e.images.is_some_and(|i| i.trigger.is_some()) {
                "image_retirement"
            } else if server.is_some_and(|d| d.reason == CacheMissReason::MessagesChanged) {
                "messages_changed"
            } else {
                "unknown"
            });
        }
        e
    }
}

fn history_ttl(options: &ApiOptions, state: &CacheAnchorState, ttl: CacheTtl) -> u64 {
    governing_ttl(honoured_ttl(
        ttl,
        TtlEvidence {
            downgraded: options.ttl_downgrade_notified.load(Ordering::Relaxed),
            saw_1h: options.saw_1h_honored.load(Ordering::Relaxed),
            write_1h: state.usage.and_then(|u| u.write_1h).unwrap_or_default(),
            write_5m: state.usage.and_then(|u| u.write_5m).unwrap_or_default(),
        },
    ))
    .as_secs()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::runtime::api::KeepWarmRequest;
    use crate::runtime::helpers::HelperMethods;
    use crate::runtime::image_retention::{plan_request, round_images, Budget};
    use crate::runtime::keepwarm::{CacheAnchorCell, CacheUsage, CachedPrefix};
    use crate::runtime::telemetry::RolloverStamp;
    use serde_json::{json, Value};

    const TTL: CacheTtl = CacheTtl::FiveMinutes;
    const MODEL: &str = "claude-sonnet-4-6";

    fn worker() -> ApiOptions {
        ApiOptions {
            codex_request_role: CodexRequestRole::Worker,
            cache_anchor: Some(Arc::new(CacheAnchorCell::default())),
            ..Default::default()
        }
    }

    // Separate the first two image batches by `gap` *wire blocks*, not
    // messages. Empty thinking is removed; adjacent assistant blocks merge.
    pub(in crate::runtime) fn history(gap: usize, rounds: usize) -> Vec<SharedMessage> {
        const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aX1sAAAAASUVORK5CYII=";
        let mut h = vec![Arc::new(json!({"role":"user","content":"start"}))];
        for (i, n) in [6, 5, 5, 5, 0].into_iter().take(rounds).enumerate() {
            if i == 1 {
                h.push(Arc::new(
                    json!({"role":"assistant","content":[{"type":"thinking","thinking":""}]}),
                ));
                h.push(Arc::new(json!({"role":"assistant","content":vec![json!({"type":"text","text":"pad"});gap-11]})));
            }
            if n == 0 {
                h.push(Arc::new(json!({"role":"assistant","content":"ok"})));
                h.push(Arc::new(json!({"role":"user","content":"go"})));
                continue;
            }
            let ids: Vec<_> = (0..n).map(|j| format!("{i}-{j}")).collect();
            h.push(Arc::new(
                json!({"role":"assistant","content":ids.iter().map(|id|json!({
                "type":"tool_use","id":id,"name":"screen","input":{}})).collect::<Vec<_>>()}),
            ));
            h.push(Arc::new(json!({"role":"user","content":ids.iter().map(|id|json!({
                "type":"tool_result","tool_use_id":id,"content":[{"type":"text","text":"shot"},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG}}]})).collect::<Vec<_>>()})));
        }
        h
    }

    fn request(
        o: &ApiOptions,
        history: &[SharedMessage],
        account: &str,
    ) -> (Plan, Vec<SharedMessage>) {
        let round = round_images(MODEL, o.codex_request_role, history).unwrap();
        let options = ApiOptions {
            retention: round.applied(),
            ..o.clone()
        };
        let mut wire = round.views(history).0.to_vec();
        let native = plan_request(&wire, Budget::Native).unwrap();
        let anchored = HelperMethods::annotate_retention_anchor(
            &mut wire,
            super::super::image_retention::earliest(options.retention.frontier, native.frontier),
            TTL,
        );
        HelperMethods::sanitize_thinking_blocks(&mut wire);
        HelperMethods::annotate_cache_breakpoint(&mut wire, TTL);
        let plan = Plan::prepare(
            &options,
            &wire,
            7,
            tag("route"),
            Some(tag(account)),
            TTL,
            anchored,
            native,
            native,
        );
        (plan, wire)
    }

    fn accept(o: &ApiOptions, plan: &Plan, at: CacheAnchor) {
        let cell = o.cache_anchor.as_ref().unwrap();
        cell.stamp_request(
            at,
            Some(CachedPrefix::of(7, &[])),
            Some(plan.accepted(Some(tag("a")))),
        );
        cell.measure(
            at,
            CacheUsage {
                read: 90_000,
                write: 10_000,
                ..Default::default()
            },
        );
    }

    fn first_retirement(o: &ApiOptions, gap: usize) {
        for n in 1..=2 {
            let (p, _) = request(o, &history(gap, n), "a");
            assert_eq!(p.accepted.streak, n - 1);
            assert!(p.messages.is_none());
            accept(o, &p, CacheAnchor::now());
        }
    }

    #[test]
    fn wire_lookback_boundary_and_replay_benchmark() {
        // Long-distance cases include a 70-block jump observed on the wire.
        // Model lookup only: no live provider or token-savings assumption.
        let mut reachable = [0, 0];
        for gap in [12, 18, 19, 20, 21, 36, 66, 68, 70, 90] {
            let o = worker();
            first_retirement(&o, gap);
            let h = history(gap, 3);
            let original = serde_json::to_vec(&h).unwrap();
            let (p, ordinary) = request(&o, &h, "a");
            let images = p.evidence.images.unwrap();
            assert_eq!(images.trigger, Some("count"));
            assert_eq!(images.block_gap, Some(gap));
            assert_eq!(images.sticky, gap >= 20);
            assert_eq!(images.previous_retired, Some(6));
            assert_eq!(images.retired, 11);
            let sent = p.messages.as_ref().unwrap_or(&ordinary);
            let before = proposed(&ordinary).unwrap();
            let after = proposed(sent).unwrap();
            let old = o
                .cache_anchor
                .as_ref()
                .unwrap()
                .previous()
                .1
                .unwrap()
                .anchor
                .unwrap();
            reachable[0] += usize::from(before.ordinal - old.ordinal < 20);
            reachable[1] += usize::from(after.ordinal - old.ordinal < 20);
            assert_eq!(after.message, if gap < 20 { 3 } else { 1 });
            if gap >= 20 {
                assert_eq!(marked_digest(&sent[..=old.message]), old.digest);
            }
            let plain = |m: &[SharedMessage]| {
                let mut copy = serde_json::to_value(m).unwrap();
                let mut count = 0;
                for msg in copy.as_array_mut().unwrap() {
                    for block in msg["content"].as_array_mut().into_iter().flatten() {
                        if let Some(marker) = block.as_object_mut().unwrap().remove("cache_control")
                        {
                            assert_eq!(marker, json!({"type":"ephemeral"}));
                            count += 1;
                        }
                    }
                }
                assert_eq!(count, 2);
                copy
            };
            assert_eq!(plain(&ordinary), plain(sent));
            assert_eq!(original, serde_json::to_vec(&h).unwrap());
        }
        assert_eq!(reachable, [3, 10]);
        println!(
            "20-block lookup: baseline {}/10, sticky {}/10; short layouts unchanged",
            reachable[0], reachable[1]
        );
    }

    #[test]
    fn byte_retirement_is_not_recounted_when_only_the_watermark_repeats() {
        let o = worker();
        let mut h = history(20, 1);
        for m in &mut h[1..] {
            Arc::make_mut(m)["content"]
                .as_array_mut()
                .unwrap()
                .truncate(1);
        }
        let (p, _) = request(&o, &h, "a");
        accept(&o, &p, CacheAnchor::now());
        h.push(Arc::new(json!({"role":"assistant","content":"continue"})));
        h.push(Arc::new(
            json!({"role":"user","content":[{"type":"image","source":{
            "type":"base64","data":"a".repeat(4 * 1024 * 1024)}}]}),
        ));
        let (p, _) = request(&o, &h, "a");
        assert_eq!(p.evidence.images.unwrap().trigger, Some("bytes"));
        accept(&o, &p, CacheAnchor::now());
        let (same, _) = request(&o, &h, "a");
        assert_eq!(same.evidence.images.unwrap().trigger, None);
        assert_eq!(same.accepted.streak, 0);
    }

    #[test]
    fn ping_repeats_sticky_marker_then_chain_advances_on_quiet_round() {
        let o = worker();
        first_retirement(&o, 70);
        let (p, _) = request(&o, &history(70, 3), "a");
        accept(&o, &p, CacheAnchor::now());
        let ping = ApiOptions {
            keepwarm: Some(KeepWarmRequest {
                mode: KeepWarmMode::Replay,
                status: Default::default(),
                sent: Default::default(),
                connect_failed: Default::default(),
            }),
            ..o.clone()
        };
        let (replay, _) = request(&ping, &history(70, 3), "a");
        assert_eq!(replay.accepted.streak, 2);
        assert_eq!(replay.messages, p.messages);
        accept(&o, &replay, CacheAnchor::now());
        let (third, _) = request(&o, &history(70, 4), "a");
        assert_eq!(third.accepted.streak, 3);
        assert_eq!(third.accepted.anchor.unwrap().message, 1);
        accept(&o, &third, CacheAnchor::now());
        let (quiet, _) = request(&o, &history(70, 5), "a");
        assert!(quiet.messages.is_none());
        assert_eq!(quiet.accepted.streak, 0);
        assert_eq!(quiet.accepted.anchor.unwrap().message, 7);
        assert_eq!(quiet.evidence.images.unwrap().trigger, None);
    }

    #[test]
    fn changed_history_route_account_rollover_and_unaccepted_attempts_cannot_seed_a_move() {
        let mut o = worker();
        let h = history(70, 3);
        let (attempt, _) = request(&o, &history(70, 2), "a");
        assert!(request(&o, &h, "a").0.messages.is_none());
        first_retirement(&o, 70);
        assert!(request(&o, &h, "other").0.messages.is_none());
        let mut edited = h.clone();
        Arc::make_mut(&mut edited[0])["content"] = json!("edited");
        assert!(request(&o, &edited, "a").0.messages.is_none());
        let mut foreign = h.clone();
        Arc::make_mut(&mut foreign[1])["content"][0]["cache_control"] = json!({"type":"ephemeral"});
        assert!(request(&o, &foreign, "a").0.messages.is_none());
        o.context_rollover = Some(RolloverStamp {
            window: 2,
            first_request: true,
        });
        assert!(request(&o, &h, "a").0.messages.is_none());
        o.context_rollover = None;
        let cell = o.cache_anchor.as_ref().unwrap();
        let (state, last) = cell.previous();
        let at = state.anchor.unwrap();
        cell.stamp_request(
            at,
            state.prefix,
            Some(Accepted {
                route: tag("other"),
                ..last.unwrap()
            }),
        );
        cell.measure(at, state.usage.unwrap());
        assert!(request(&o, &h, "a").0.messages.is_none());
        cell.stamp_request(at, state.prefix, last);
        assert!(
            request(&o, &h, "a").0.messages.is_none(),
            "no provider usage yet"
        );
        cell.measure(at, state.usage.unwrap());
        let earlier = CacheAnchor {
            mono: at.mono - std::time::Duration::from_secs(1),
            ..at
        };
        accept(&o, &attempt, earlier);
        assert!(
            request(&o, &h, "a").0.messages.is_some(),
            "late stamp ignored"
        );
        o.codex_request_role = CodexRequestRole::Foreground;
        assert!(request(&o, &h, "a").0.messages.is_none());
        cell.clear_continuity();
        assert!(cell.previous().1.is_none());
    }

    #[test]
    fn local_evidence_is_bounded_private_and_never_calls_divergence_a_miss() {
        let o = worker();
        first_retirement(&o, 70);
        let (p, _) = request(&o, &history(70, 3), "a");
        let miss = UsageRecord {
            cache_write: 99_000,
            cache_read: 1000,
            ..Default::default()
        };
        let full = UsageRecord {
            cache_read: 100_000,
            ..Default::default()
        };
        assert_eq!(
            p.evidence(&miss, None, false, false).likely_cause,
            Some("image_retirement")
        );
        assert_eq!(
            p.evidence(&miss, None, true, true).likely_cause,
            Some("account_failover")
        );
        let divergence = Some(ServerCacheDiagnosis {
            reason: CacheMissReason::SystemChanged,
            missed_input_tokens: Some(999),
        });
        assert_eq!(
            p.evidence(&miss, divergence, false, false).likely_cause,
            Some("system_changed")
        );
        for usage in [full, UsageRecord::default()] {
            assert!(p
                .evidence(&usage, divergence, false, false)
                .likely_cause
                .is_none());
        }
        let (changed, _) = request(&o, &history(70, 3), "private-label");
        let e = changed.evidence(&miss, None, false, false);
        assert_eq!(e.likely_cause, Some("account_changed"));
        let json = serde_json::to_value(e).unwrap();
        assert_eq!(json["read_shortfall"], 99_000);
        assert_eq!(json["binding"], "changed");
        assert!(!json.to_string().contains("private-label"));
        assert_eq!(json["images"]["sticky"], Value::Bool(false));
        let cell = o.cache_anchor.as_ref().unwrap();
        let (state, last) = cell.previous();
        let at = CacheAnchor {
            wall: std::time::SystemTime::now() - std::time::Duration::from_secs(301),
            ..CacheAnchor::now()
        };
        cell.stamp_request(at, state.prefix, last);
        cell.measure(at, state.usage.unwrap());
        let (expired, _) = request(&o, &history(70, 3), "a");
        assert!(expired.messages.is_none());
        assert_eq!(
            expired.evidence(&miss, None, false, false).likely_cause,
            Some("possible_expiry")
        );
    }
}

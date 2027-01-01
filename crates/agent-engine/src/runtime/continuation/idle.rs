//! Optional early rollover for long-idle event sessions. No provider or
//! message-text matching: only the host can mark a turn as event-started.
use super::{
    ContextAssessment, ContextManagementConfig, ContextManagementMode, ContextReason, WorkPhase,
};
use crate::session::types::SessionEnv;
use std::time::Duration;
use tokio::time::Instant;

const SWITCH: &str = "SYNAPS_EVENT_IDLE_ROLLOVER";
const GAP: Duration = Duration::from_secs(40 * 60);
const TRIGGER: u64 = 120_000;
pub(crate) const TARGET: u64 = 60_000;
pub(super) const STATUS: &str = "\nIdle event rollover: on (40 min, 120k prompt, 60k target).";

pub(crate) fn enabled(config: &ContextManagementConfig, env: Option<&SessionEnv>) -> bool {
    if config.mode != ContextManagementMode::Auto
        || config.pressure_tokens.is_some()
        || config.rollover_tokens.is_some()
        || config.target_tokens.is_some()
    {
        return false;
    }
    match env {
        Some(vars) => vars
            .iter()
            .rev()
            .find(|(k, _)| k == SWITCH)
            .is_some_and(|(_, v)| v == "1"),
        None => std::env::var(SWITCH).as_deref() == Ok("1"),
    }
}

/// Consume the last completion on *every* turn, including intervening typed
/// prompts and aborted work. Only another successful event starts a new gap.
#[derive(Default)]
pub(crate) struct Clock(Option<Instant>);

impl Clock {
    pub(crate) fn begin(&mut self) -> bool {
        self.0.take().is_some_and(|at| at.elapsed() >= GAP)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn elapse_gap(&mut self) {
        let at = self.0.as_mut().expect("a successful event set the clock");
        *at -= GAP;
    }

    pub(crate) fn completed(&mut self) {
        self.0 = Some(Instant::now());
    }
}

/// A more recent cache refresh (including a keep-warm ping), or a known
/// longer-lived prefix, wins over the idle heuristic. Unknown is not a miss.
pub(crate) fn recently_refreshed(options: &crate::runtime::api::ApiOptions) -> bool {
    let Some(at) = options.cache_anchor.as_ref().and_then(|cell| cell.get()) else {
        return false;
    };
    let age = at.mono.elapsed();
    age < GAP
        || (options
            .saw_1h_honored
            .load(std::sync::atomic::Ordering::Relaxed)
            && age < Duration::from_secs(3600))
}

/// Never replace an ordinary rollover, hard stop, finish allowance or
/// cooldown. Leave room for history when system and tool schemas are large.
pub(crate) fn eligible(decision: &ContextAssessment, used: u64, fixed: u64) -> bool {
    matches!(
        decision.reason,
        ContextReason::BelowPressure | ContextReason::PrepareForRollover
    ) && !matches!(
        decision.next_state.phase(),
        WorkPhase::Plan | WorkPhase::WrapUp
    ) && used >= TRIGGER
        && fixed < TARGET
        && decision
            .thresholds
            .is_some_and(|t| t.pressure_tokens > TARGET && t.rollover_tokens > TRIGGER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{api::ApiOptions, keepwarm::CacheAnchor};
    use agent_core::core::context_policy::{assess_context, ContextBudget, ContextState};

    fn auto() -> ContextManagementConfig {
        ContextManagementConfig {
            mode: ContextManagementMode::Auto,
            ..Default::default()
        }
    }

    #[test]
    #[serial_test::serial(synaps_base_dir)]
    fn idle_opt_in_is_session_local_and_respects_context_settings() {
        use crate::test_env::EnvVarGuard;
        let _unset = EnvVarGuard::remove(SWITCH);
        let cfg = auto();
        assert!(!enabled(&cfg, None));
        let _on = EnvVarGuard::set(SWITCH, "1");
        assert!(enabled(&cfg, None));
        assert!(!enabled(&cfg, Some(&SessionEnv::new())));
        let (vars, stripped) =
            crate::session::types::strip_client_env([(SWITCH.into(), "1".into())]);
        assert!(stripped.is_empty());
        assert!(enabled(&cfg, Some(&vars)));
        let off = vec![(SWITCH.into(), "0".into())];
        assert!(!enabled(&cfg, Some(&off)));
        for custom in [
            ContextManagementConfig::default(),
            ContextManagementConfig {
                pressure_tokens: Some(180_000),
                ..cfg
            },
            ContextManagementConfig {
                rollover_tokens: Some(250_000),
                ..cfg
            },
            ContextManagementConfig {
                target_tokens: Some(80_000),
                ..cfg
            },
        ] {
            assert!(!enabled(&custom, Some(&vars)));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_gap_is_one_shot_and_a_refresh_protects_the_prefix() {
        let mut clock = Clock::default();
        assert!(!clock.begin());
        clock.completed();
        tokio::time::advance(GAP - Duration::from_secs(1)).await;
        assert!(!clock.begin());
        clock.completed();
        tokio::time::advance(GAP).await;
        assert!(clock.begin());
        assert!(!clock.begin());
        let options = ApiOptions {
            cache_anchor: Some(Default::default()),
            ..Default::default()
        };
        assert!(!recently_refreshed(&options));
        options
            .cache_anchor
            .as_ref()
            .unwrap()
            .stamp(CacheAnchor::now());
        assert!(recently_refreshed(&options));
        tokio::time::advance(GAP).await;
        assert!(!recently_refreshed(&options));
        options
            .saw_1h_honored
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(recently_refreshed(&options));
        tokio::time::advance(Duration::from_secs(20 * 60)).await;
        assert!(!recently_refreshed(&options));
    }

    #[test]
    fn idle_rollover_never_preempts_existing_limits_or_cooldown() {
        let check = |state: &ContextState, used, fixed, window| {
            let d = assess_context(
                &auto(),
                state,
                ContextBudget {
                    context_window_tokens: window,
                    used_tokens: used,
                    hard_remaining_tokens: window - used,
                    required_next_round_tokens: 20_000,
                },
            );
            eligible(&d, used, fixed)
        };
        let mut state = ContextState::default();
        assert!(!check(&state, TRIGGER - 1, 100, 1_000_000));
        assert!(check(&state, TRIGGER, 100, 1_000_000));
        assert!(check(&state, 300_000, 100, 1_000_000));
        assert!(!check(&state, TRIGGER, TARGET, 1_000_000));
        assert!(!check(&state, 400_000, 100, 1_000_000));
        assert!(!check(&state, 995_000, 100, 1_000_000));
        assert!(!check(&state, TRIGGER, 100, 128_000));
        state.defer_unproductive_rollover(TRIGGER);
        assert!(!check(&state, TRIGGER, 100, 1_000_000));
        for phase in [WorkPhase::Plan, WorkPhase::WrapUp] {
            state.reset();
            state.report_phase(phase);
            assert!(!check(&state, TRIGGER, 100, 1_000_000));
        }
    }
}

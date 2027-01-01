//! Facts a provider's live model list gives about a model this build has no
//! static entry for: its context window and its list price.
//!
//! Process-local; entries are updated, never removed. The static tables in [`crate::models`] and
//! [`crate::pricing`] win for every id they know, so a wrong or hostile list
//! can neither reprice nor resize a known model, and a model that leaves the
//! list keeps the numbers a running session already uses.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

/// USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveRates {
    pub input: f64,
    pub output: f64,
    pub cached: f64,
}

/// A list price: base rates, plus the rates a request whose prompt has at
/// least `.0` tokens pays instead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivePrice {
    pub base: LiveRates,
    pub long: Option<(u64, LiveRates)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LiveModel {
    pub context_tokens: Option<u64>,
    pub price: Option<LivePrice>,
}

/// Windows outside this range are treated as not stated.
const WINDOW: std::ops::RangeInclusive<u64> = 8_192..=10_000_000;
/// USD per million tokens; anything above is treated as not stated.
const MAX_RATE: f64 = 10_000.0;
/// Far above any real list; a runaway list stops adding entries here.
const MAX_MODELS: usize = 4_096;

fn table() -> &'static RwLock<HashMap<String, LiveModel>> {
    static TABLE: OnceLock<RwLock<HashMap<String, LiveModel>>> = OnceLock::new();
    TABLE.get_or_init(Default::default)
}

fn valid(rates: &LiveRates) -> bool {
    [rates.input, rates.output, rates.cached]
        .iter()
        .all(|rate| (0.0..=MAX_RATE).contains(rate))
        && rates.input + rates.output > 0.0
}

/// Record what a live list says about `model` (provider-qualified id).
/// Implausible values are dropped, never clamped.
pub fn record(model: &str, facts: LiveModel) {
    let facts = LiveModel {
        context_tokens: facts.context_tokens.filter(|n| WINDOW.contains(n)),
        price: facts
            .price
            .filter(|p| valid(&p.base) && p.long.as_ref().is_none_or(|(_, r)| valid(r))),
    };
    if facts == LiveModel::default() {
        return;
    }
    if let Ok(mut table) = table().write() {
        if table.len() < MAX_MODELS || table.contains_key(model) {
            table.insert(model.to_string(), facts);
        }
    }
}

/// What a live list said about `model`, if anything.
pub fn get(model: &str) -> Option<LiveModel> {
    table().read().ok()?.get(model).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: LiveRates = LiveRates {
        input: 1.0,
        output: 3.0,
        cached: 0.1,
    };

    #[test]
    fn implausible_facts_are_dropped_not_clamped() {
        for (tokens, kept) in [(0, None), (1_000, None), (1 << 60, None), (576_000, Some(576_000))] {
            let id = format!("live-test/window-{tokens}");
            record(
                &id,
                LiveModel {
                    context_tokens: Some(tokens),
                    price: None,
                },
            );
            assert_eq!(get(&id).and_then(|m| m.context_tokens), kept, "{tokens}");
        }
        for (name, base) in [
            ("nan", LiveRates { input: f64::NAN, ..RATES }),
            ("negative", LiveRates { output: -1.0, ..RATES }),
            ("huge", LiveRates { input: 1e9, ..RATES }),
            ("zero", LiveRates { input: 0.0, output: 0.0, cached: 0.0 }),
        ] {
            let id = format!("live-test/price-{name}");
            record(
                &id,
                LiveModel {
                    context_tokens: None,
                    price: Some(LivePrice { base, long: None }),
                },
            );
            assert_eq!(get(&id), None, "{name}");
        }
    }

    #[test]
    fn unknown_xai_models_take_window_and_price_from_the_live_list() {
        let model = "xai-auth/grok-live-test-9";
        assert_eq!(crate::models::context_window_for_model(model), 200_000);
        assert!(!crate::pricing::has_list_price(model));
        record(
            model,
            LiveModel {
                context_tokens: Some(700_000),
                price: Some(LivePrice {
                    base: RATES,
                    long: Some((
                        256_000,
                        LiveRates {
                            input: 2.0,
                            output: 6.0,
                            cached: 0.2,
                        },
                    )),
                }),
            },
        );
        assert_eq!(crate::models::context_window_for_model(model), 700_000);
        assert!(crate::pricing::has_list_price(model));
        let cost = |tokens| crate::pricing::calculate_cost(model, tokens, 0, 0, 0);
        assert!((cost(100_000) - 0.1).abs() < 1e-9);
        assert!((cost(256_000) - 0.512).abs() < 1e-9);
    }

    #[test]
    fn the_static_tables_win_and_other_providers_are_not_affected() {
        let facts = LiveModel {
            context_tokens: Some(9_000_000),
            price: Some(LivePrice {
                base: LiveRates {
                    input: 99.0,
                    output: 99.0,
                    cached: 99.0,
                },
                long: None,
            }),
        };
        for model in ["xai-auth/grok-4.7", "anthropic/claude-sonnet-5", "groq/live-test"] {
            let before = (
                crate::models::context_window_for_model(model),
                crate::pricing::calculate_cost(model, 1_000, 1_000, 0, 0),
            );
            record(model, facts);
            assert_eq!(
                before,
                (
                    crate::models::context_window_for_model(model),
                    crate::pricing::calculate_cost(model, 1_000, 1_000, 0, 0),
                ),
                "{model}"
            );
        }
    }
}

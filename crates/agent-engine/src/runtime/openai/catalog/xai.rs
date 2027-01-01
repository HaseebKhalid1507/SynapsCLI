//! xAI (Grok) text models: a static table, and the live list xAI serves for
//! the signed-in account.
//!
//! `GET /language-models` decides which models there are (only rows whose
//! output is text; image, video and voice models have other lists) and what
//! they take as input; `GET /models` adds the context window. Both go through
//! the credential broker. Without a login, or when xAI can't be read, the
//! rows held before stay, else the static table.
//!
//! Any id of the safe shape routes to the pinned `api.x.ai` origin, as for
//! the other server-listed providers: a daemon or a resumed session may not
//! have read the list yet. An id grants nothing else: thinking levels,
//! picture input, context window and price come from an exact live row or the
//! static table, never from a similar name.

use std::collections::HashMap;
use std::sync::RwLock;

use agent_core::core::live_models::{self, LiveModel, LivePrice, LiveRates};
use agent_core::reasoning::ReasoningLevel;
use serde::Deserialize;

use super::{
    capability_cache, valid_server_model_id, CatalogBrokerError, CatalogModel,
    CatalogProviderKind, CatalogSource, Modality, PricingSummary, ReasoningSupport,
};

pub const XAI_PROVIDER_KEY: &str = "xai-auth";
const XAI_PROVIDER_NAME: &str = "xAI (Grok)";
/// Broker paths of the two live lists (pinned origin `https://api.x.ai/v1`).
pub const XAI_LANGUAGE_MODELS_PATH: &str = "/language-models";
pub const XAI_MODELS_PATH: &str = "/models";
/// Far above any real list.
const MAX_ROWS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XaiModelDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub context_tokens: Option<u64>,
    pub reasoning: bool,
}

const fn model(
    id: &'static str,
    label: &'static str,
    context_tokens: Option<u64>,
    reasoning: bool,
) -> XaiModelDescriptor {
    XaiModelDescriptor {
        id,
        label,
        context_tokens,
        reasoning,
    }
}

/// Offered before the live list is read, and when it can't be. Ids and
/// windows: <https://docs.x.ai/developers/models>, read 2026-12-31.
pub const XAI_TEXT_MODELS: &[XaiModelDescriptor] = &[
    model("grok-4.3", "Grok 4.3", Some(1_000_000), true),
    model("grok-4.3-latest", "Grok 4.3 (latest alias)", Some(1_000_000), true),
    model("grok-latest", "Grok (latest alias)", None, true),
    model(
        "grok-4.20-0309-reasoning",
        "Grok 4.20 Reasoning",
        Some(1_000_000),
        true,
    ),
    model(
        "grok-4.20-0309-non-reasoning",
        "Grok 4.20 Non-Reasoning",
        Some(1_000_000),
        false,
    ),
    model(
        "grok-4.20-multi-agent-0309",
        "Grok 4.20 Multi-Agent",
        Some(1_000_000),
        true,
    ),
    model("grok-4.5", "Grok 4.5", Some(500_000), true),
    model("grok-4.5-latest", "Grok 4.5 (latest alias)", Some(500_000), true),
    model("grok-4.6", "Grok 4.6", Some(500_000), true),
    model("grok-4.7", "Grok 4.7", Some(500_000), true),
];

/// Documented ids that are not offered until the live list has them: Grok 5
/// Beta is open to selected accounts only
/// (<https://docs.x.ai/developers/grok-5-beta>), the others are aliases.
const XAI_UNLISTED_MODELS: &[XaiModelDescriptor] = &[
    model("grok-5-beta", "Grok 5 Beta", Some(576_000), true),
    model("grok-4.7-latest", "Grok 4.7 (latest alias)", Some(500_000), true),
    model("grok-4.6-latest", "Grok 4.6 (latest alias)", Some(500_000), true),
];

/// The static entry for an exact id, offered or not.
pub fn xai_model(id: &str) -> Option<&'static XaiModelDescriptor> {
    XAI_TEXT_MODELS
        .iter()
        .chain(XAI_UNLISTED_MODELS)
        .find(|model| model.id == id)
}

/// True when `id` may be sent to the pinned xAI origin: the safe shape only.
/// xAI decides whether the account has the model (HTTP 404 if not).
pub fn xai_routable_id(id: &str) -> bool {
    valid_server_model_id(id)
}

// ─── Exact-id reasoning capability (spec: anthropic-xai-reasoning-modes) ─────

/// Reasoning capability of an exact xAI model id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XaiReasoningCapability {
    /// Named-effort control (`reasoning:{effort:"..."}` on the Responses
    /// wire).
    Effort {
        supported: Vec<ReasoningLevel>,
        default_level: Option<ReasoningLevel>,
        /// Whether reasoning can be disabled (effort `none`). `false` → `Off`
        /// must be rejected, never silently omitted/downgraded.
        can_disable: bool,
    },
    /// Reasoning is intrinsic; no documented effort control or disable switch.
    IntrinsicReasoning,
    /// Model does not reason; named reasoning levels must be rejected.
    NonReasoning,
}

/// Exact-id static capability, never substring-based: what the live list
/// says (read 2026-12-31), and for Grok 5 Beta and the multi-agent model
/// <https://docs.x.ai/developers/model-capabilities/text/reasoning>.
/// Unknown ids return `None` and fail closed at validation time.
pub fn xai_static_capability(model_id: &str) -> Option<XaiReasoningCapability> {
    use ReasoningLevel::*;
    let effort = |supported: &[ReasoningLevel], default_level, can_disable| {
        Some(XaiReasoningCapability::Effort {
            supported: supported.to_vec(),
            default_level,
            can_disable,
        })
    };
    match model_id {
        "grok-5-beta" => effort(&[Low, Medium, High, Max], Some(Medium), false),
        "grok-4.5" | "grok-4.5-latest" | "grok-4.6" | "grok-4.6-latest" | "grok-4.7"
        | "grok-4.7-latest" => effort(&[Low, Medium, High, XHigh], Some(High), false),
        "grok-4.3" | "grok-4.3-latest" => effort(&[Low, Medium, High, XHigh], Some(Low), true),
        // Effort controls agent count; no documented default level.
        "grok-4.20-multi-agent-0309" => effort(&[Low, Medium, High, XHigh], None, false),
        "grok-latest" | "grok-4.20-0309-reasoning" => {
            Some(XaiReasoningCapability::IntrinsicReasoning)
        }
        "grok-4.20-0309-non-reasoning" => Some(XaiReasoningCapability::NonReasoning),
        _ => None,
    }
}

/// [`xai_static_capability`] with the live row first. A live row that names
/// no effort levels says nothing about them and leaves the static entry.
pub fn xai_capability(model_id: &str) -> Option<XaiReasoningCapability> {
    if let Some(ReasoningSupport::NamedEffort {
        mut supported,
        default_level,
    }) = live_row(model_id).map(|row| row.reasoning)
    {
        let can_disable = supported.contains(&ReasoningLevel::Off);
        supported.retain(|level| *level != ReasoningLevel::Off);
        return Some(XaiReasoningCapability::Effort {
            supported,
            default_level,
            can_disable,
        });
    }
    xai_static_capability(model_id)
}

// ─── Rows ────────────────────────────────────────────────────────────────────

/// The last list read in this process.
static LIVE: RwLock<Option<XaiLiveCatalog>> = RwLock::new(None);

fn live_row(id: &str) -> Option<CatalogModel> {
    let live = LIVE.read().ok()?;
    let live = live.as_ref()?;
    let listed = live.aliases.get(id).map_or(id, String::as_str);
    let mut row = live.models.iter().find(|row| row.id == listed)?.clone();
    row.id = id.to_string();
    Some(row)
}

/// What is known about an exact id or alias: the live row, else the static
/// entry. `None` = an id nobody documented and xAI did not list.
pub fn xai_catalog_row(id: &str) -> Option<CatalogModel> {
    live_row(id).or_else(|| xai_model(id).map(static_row))
}

fn row(id: &str, label: String, source: CatalogSource) -> CatalogModel {
    CatalogModel {
        provider_key: XAI_PROVIDER_KEY.into(),
        provider_name: XAI_PROVIDER_NAME.into(),
        provider_kind: CatalogProviderKind::Generic {
            key: XAI_PROVIDER_KEY.into(),
        },
        id: id.into(),
        label: Some(label),
        context_tokens: agent_core::models::xai_context_window(id),
        max_output_tokens: None,
        input_modalities: vec![Modality::Text],
        pricing: PricingSummary::default(),
        reasoning: match xai_static_capability(id) {
            Some(XaiReasoningCapability::Effort {
                mut supported,
                default_level,
                can_disable,
            }) => {
                if can_disable {
                    supported.insert(0, ReasoningLevel::Off);
                }
                ReasoningSupport::NamedEffort {
                    supported,
                    default_level,
                }
            }
            Some(XaiReasoningCapability::IntrinsicReasoning) => ReasoningSupport::GenericOpenAi,
            Some(XaiReasoningCapability::NonReasoning) => ReasoningSupport::None,
            None => ReasoningSupport::Unknown,
        },
        source,
    }
}

/// A picture-capable model also gets PDFs inline: xAI has no separate flag,
/// and its Responses endpoint reads a PDF sent as `file_data`.
fn add_pictures(row: &mut CatalogModel) {
    row.input_modalities.extend([Modality::Image, Modality::File]);
}

fn static_row(descriptor: &XaiModelDescriptor) -> CatalogModel {
    let mut row = row(
        descriptor.id,
        descriptor.label.into(),
        CatalogSource::StaticFallback,
    );
    row.context_tokens = descriptor.context_tokens;
    // Every documented text model lists image input; `grok-latest` has no
    // entry of its own in the docs.
    if descriptor.id != "grok-latest" {
        add_pictures(&mut row);
    }
    row
}

pub fn xai_static_catalog_models() -> Vec<CatalogModel> {
    XAI_TEXT_MODELS.iter().map(static_row).collect()
}

// ─── Live list ───────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct Listing {
    /// `/language-models`
    #[serde(default)]
    models: Option<Vec<serde_json::Value>>,
    /// `/models`
    #[serde(default)]
    data: Option<Vec<serde_json::Value>>,
}

#[derive(Deserialize)]
struct LiveRow {
    id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    created: u64,
    #[serde(default)]
    input_modalities: Vec<String>,
    #[serde(default)]
    output_modalities: Vec<String>,
    #[serde(default)]
    capabilities: Option<Capabilities>,
    #[serde(default)]
    context_length: Option<u64>,
    // Prices: USD cents per 100 million tokens.
    #[serde(default)]
    prompt_text_token_price: Option<u64>,
    #[serde(default)]
    cached_prompt_text_token_price: Option<u64>,
    #[serde(default)]
    completion_text_token_price: Option<u64>,
    #[serde(default)]
    long_context_threshold: Option<u64>,
    #[serde(default)]
    prompt_text_token_price_long_context: Option<u64>,
    #[serde(default)]
    cached_prompt_text_token_price_long_context: Option<u64>,
    #[serde(default)]
    completion_text_token_price_long_context: Option<u64>,
}

#[derive(Deserialize)]
struct Capabilities {
    #[serde(default)]
    reasoning_effort: Vec<String>,
    #[serde(default)]
    default_reasoning_effort: Option<String>,
}

fn level(effort: &str) -> Option<ReasoningLevel> {
    Some(match effort {
        "none" => ReasoningLevel::Off,
        "low" => ReasoningLevel::Low,
        "medium" => ReasoningLevel::Medium,
        "high" => ReasoningLevel::High,
        "xhigh" => ReasoningLevel::XHigh,
        "max" => ReasoningLevel::Max,
        _ => return None,
    })
}

fn rates(input: Option<u64>, cached: Option<u64>, output: Option<u64>) -> Option<LiveRates> {
    let usd_per_million = |price: u64| price as f64 / 10_000.0;
    let input = usd_per_million(input?);
    Some(LiveRates {
        input,
        output: usd_per_million(output?),
        // Not stated: no discount.
        cached: cached.map_or(input, usd_per_million),
    })
}

impl LiveRow {
    fn price(&self) -> Option<LivePrice> {
        let base = rates(
            self.prompt_text_token_price,
            self.cached_prompt_text_token_price,
            self.completion_text_token_price,
        )?;
        let long = self.long_context_threshold.filter(|n| *n > 0).zip(rates(
            self.prompt_text_token_price_long_context,
            self.cached_prompt_text_token_price_long_context,
            self.completion_text_token_price_long_context,
        ));
        Some(LivePrice { base, long })
    }
}

/// Rows of a listing body. One malformed row never costs the others.
fn listing(body: &str) -> Result<Vec<LiveRow>, serde_json::Error> {
    let listing: Listing = serde_json::from_str(body)?;
    Ok(listing
        .models
        .or(listing.data)
        .unwrap_or_default()
        .into_iter()
        .take(MAX_ROWS)
        .filter_map(|row| serde_json::from_value::<LiveRow>(row).ok())
        .filter(|row| valid_server_model_id(&row.id))
        .collect())
}

/// `grok-5-beta` → `Grok 5 Beta`.
fn label(id: &str) -> String {
    if let Some(known) = xai_model(id) {
        return known.label.into();
    }
    id.split('-')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let (first, rest) = word.split_at(1);
            first.to_ascii_uppercase() + rest
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A parsed live list.
#[derive(Debug)]
struct XaiLiveCatalog {
    /// Newest model first.
    models: Vec<CatalogModel>,
    /// Alias → listed id.
    aliases: HashMap<String, String>,
    /// Window and price per runtime id, aliases included.
    facts: Vec<(String, LiveModel)>,
}

/// Join `/language-models` with the context windows of `/models` (`None` when
/// that list could not be read).
fn parse_xai_catalog(
    language_models: &str,
    models: Option<&str>,
) -> Result<XaiLiveCatalog, String> {
    let mut rows = listing(language_models).map_err(|_| "xAI model list is not valid JSON")?;
    let windows: HashMap<String, u64> = models
        .and_then(|body| listing(body).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| Some((row.id, row.context_length?)))
        .collect();
    rows.retain(|row| row.output_modalities.iter().any(|kind| kind == "text"));
    if rows.is_empty() {
        return Err("xAI model list names no text model".into());
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.created));
    let listed: std::collections::HashSet<String> =
        rows.iter().map(|row| row.id.clone()).collect();
    let mut catalog = XaiLiveCatalog {
        models: Vec::new(),
        aliases: HashMap::new(),
        facts: Vec::new(),
    };
    for live in rows {
        if catalog.models.iter().any(|row| row.id == live.id) {
            continue;
        }
        let mut row = row(&live.id, label(&live.id), CatalogSource::Live);
        let window = live.context_length.or_else(|| windows.get(&live.id).copied());
        // One number everywhere: a known model keeps the static window its
        // sessions are measured by.
        row.context_tokens = row.context_tokens.or(window);
        if live.input_modalities.iter().any(|kind| kind == "image") {
            add_pictures(&mut row);
        }
        let mut supported: Vec<ReasoningLevel> = Vec::new();
        let capabilities = live.capabilities.as_ref();
        for effort in capabilities.iter().flat_map(|c| &c.reasoning_effort) {
            if let Some(level) = level(effort).filter(|level| !supported.contains(level)) {
                supported.push(level);
            }
        }
        if !supported.is_empty() {
            let default_level = capabilities
                .and_then(|c| level(c.default_reasoning_effort.as_deref()?))
                .filter(|level| supported.contains(level));
            row.reasoning = ReasoningSupport::NamedEffort {
                supported,
                default_level,
            };
        }
        let facts = LiveModel {
            context_tokens: window,
            price: live.price(),
        };
        for alias in &live.aliases {
            if valid_server_model_id(alias) && !listed.contains(alias) {
                catalog.aliases.insert(alias.clone(), live.id.clone());
                catalog
                    .facts
                    .push((format!("{XAI_PROVIDER_KEY}/{alias}"), facts));
            }
        }
        catalog.facts.push((row.runtime_id(), facts));
        catalog.models.push(row);
    }
    Ok(catalog)
}

/// Put a parsed list in force for this process.
fn install(catalog: XaiLiveCatalog) -> Vec<CatalogModel> {
    for (model, facts) in &catalog.facts {
        live_models::record(model, *facts);
    }
    let models = catalog.models.clone();
    *LIVE.write().unwrap_or_else(|e| e.into_inner()) = Some(catalog);
    // Same rows in the shared cache: its generation tells pickers to redraw.
    capability_cache::replace_provider(XAI_PROVIDER_KEY, &models);
    models
}

/// Read both lists through `broker` and put them in force.
pub(super) async fn load_xai_catalog(
    broker: &std::sync::Arc<dyn crate::auth::CredentialBroker>,
) -> Result<Vec<CatalogModel>, CatalogBrokerError> {
    let get = |path| super::broker_proxy_catalog_body_via(broker, XAI_PROVIDER_KEY, path);
    let (language_models, models) =
        futures::join!(get(XAI_LANGUAGE_MODELS_PATH), get(XAI_MODELS_PATH));
    let catalog = parse_xai_catalog(&language_models?, models.ok().as_deref())
        .map_err(CatalogBrokerError::Failed)?;
    Ok(install(catalog))
}

/// The list for pickers: live, else the live rows held before, else the
/// static table. Never an error; a failure is logged.
pub(super) async fn xai_catalog_or_last_known(
    broker: &std::sync::Arc<dyn crate::auth::CredentialBroker>,
) -> Vec<CatalogModel> {
    match load_xai_catalog(broker).await {
        Ok(models) => return models,
        Err(CatalogBrokerError::NotAuthenticated(_)) => {}
        Err(CatalogBrokerError::Failed(error)) => {
            tracing::warn!("xAI model list not read, keeping the last known one: {error}");
        }
    }
    let held = LIVE.read().unwrap_or_else(|e| e.into_inner());
    held.as_ref()
        .map_or_else(xai_static_catalog_models, |live| live.models.clone())
}

/// Serializes tests that replace the process-global `xai-auth/*` rows.
#[cfg(test)]
pub(crate) fn test_cache_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Put a listing in force as if xAI had answered with it.
#[cfg(test)]
pub(crate) fn install_for_tests(language_models: &str, models: Option<&str>) {
    install(parse_xai_catalog(language_models, models).expect("test listing"));
}

/// Forget every live row and alias.
#[cfg(test)]
pub(crate) fn clear_for_tests() {
    capability_cache::replace_provider(XAI_PROVIDER_KEY, &[]);
    *LIVE.write().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
#[path = "xai_tests.rs"]
mod tests;

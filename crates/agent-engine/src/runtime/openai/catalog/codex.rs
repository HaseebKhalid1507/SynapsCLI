use super::*;
use agent_core::reasoning::ReasoningLevel;
use serde::Deserialize;

/// Canonical provider key (matches OAuth storage / broker id).
pub const PROVIDER_KEY: &str = "openai-codex";
/// User-facing provider name.
pub const PROVIDER_NAME: &str = "OpenAI Codex";
/// Pinned ChatGPT backend host for Codex model catalog discovery.
pub const MODELS_BASE_URL: &str = "https://chatgpt.com/backend-api";
/// Relative path allowlisted on the broker for catalog discovery.
///
/// This is the Codex-specific catalog (`/codex/models`), which publishes
/// `display_name` / `visibility` / `supported_reasoning_levels` per model.
/// The sibling `/models` path serves the ChatGPT web picker (different
/// schema, `-wm` slugs, no `visibility`) and must not be used here.
pub const MODELS_PATH: &str = "/codex/models";
/// Codex client protocol version advertised on catalog discovery.
///
/// The ChatGPT backend filters `/codex/models` by `client_version` against
/// each model's `minimal_client_version`: an unknown or too-old version
/// (e.g. SynapsCLI's own crate version) yields an empty catalog. This value
/// is therefore decoupled from `CARGO_PKG_VERSION` and pinned to the lowest
/// official Codex CLI release that exposes the newest generation. Observed
/// live (2026-10-04): `gpt-6-astra` is listed from 0.153.0, `gpt-6-sol` /
/// `gpt-6-luna` from 0.155.0 and `gpt-6.1-sol` only from 0.159.0 (its row
/// still reports minimal_client_version 0.153.0 — the backend gates it
/// separately, so trust the observed floor, not that field). Raised to
/// 0.177.0 for `gpt-6.3-astra`, whose row (bundled Codex 0.177.3 catalog)
/// publishes minimal_client_version 0.177.0. Sent only as the
/// `client_version` query on catalog discovery, never on response requests.
/// Bump deliberately when a new model raises the floor; never derive it from
/// SynapsCLI's version.
pub const CODEX_CLIENT_VERSION: &str = "0.177.0";

// ─── Static capability table ─────────────────────────────────────────────────
//
// Per spec §Assumptions #1: the live catalog publishes exact
// `supported_reasoning_levels` per model. These static values are the
// safe fallback for offline / not-yet-configured sessions, and the
// authoritative capability table for the worktree implementation.
//
// Levels are ordered from least to most intensive (matching the spec table).

/// Static per-model capability for the known Codex catalog, keyed by model id.
/// Used when live catalog data is unavailable.
pub fn codex_static_capability(model_id: &str) -> Option<ReasoningSupport> {
    use ReasoningLevel::*;
    let (supported, default_level, multi_agent_version): (
        &[ReasoningLevel],
        ReasoningLevel,
        Option<CodexMultiAgentVersion>,
    ) = match model_id {
        // GPT-6.3 Astra, from the bundled Codex 0.177.3 catalog row: default
        // low, low through ultra, multi-agent v2 with
        // multi_agent_reasoning_effort xhigh. Its `persistent` level is not
        // supported yet (the catalog parser drops it).
        "gpt-6.3-astra" => (
            &[Low, Medium, High, XHigh, Max, Ultra],
            Low,
            Some(CodexMultiAgentVersion::V2),
        ),
        // GPT-6.2 generation (official model pages): Responses API,
        // reasoning.effort, multi-agent. No Codex ladder or default is
        // published, so each row copies its predecessor: Sol as gpt-6.1-sol,
        // Astra as gpt-6-astra. `none` is rejected by the API, so Off is sent
        // as low (see `codex_effort_floor_is_low`).
        "gpt-6.2-sol" => (
            &[Low, Medium, High, XHigh, Max, Ultra],
            Low,
            Some(CodexMultiAgentVersion::V2),
        ),
        "gpt-6.2-astra" => (
            &[Low, Medium, High, XHigh, Max, Ultra],
            Medium,
            Some(CodexMultiAgentVersion::V2),
        ),
        // GPT-6.1 generation. Live row (2026-10-04, client_version >= 0.159.0):
        // default low, full ladder through Ultra, multi-agent v2 with
        // multi_agent_reasoning_effort xhigh (Ultra requests use xhigh).
        "gpt-6.1-sol" => (
            &[Low, Medium, High, XHigh, Max, Ultra],
            Low,
            Some(CodexMultiAgentVersion::V2),
        ),
        // GPT-6 generation. Live row (2026-09): default medium, full ladder
        // through Ultra, multi-agent v2 (Ultra requests use xhigh).
        "gpt-6-astra" => (
            &[Low, Medium, High, XHigh, Max, Ultra],
            Medium,
            Some(CodexMultiAgentVersion::V2),
        ),
        // GPT-6-Luna, from its model page: reasoning.effort none, low,
        // medium (default), high, xhigh, max. `none` is Off, which no
        // supported list carries; no Ultra. The page names no multi-agent
        // support, so none is assumed.
        "gpt-6-luna" => (&[Low, Medium, High, XHigh, Max], Medium, None),
        "gpt-5.6-sol" => (
            &[Low, Medium, High, XHigh, Max, Ultra],
            Low,
            Some(CodexMultiAgentVersion::V2),
        ),
        "gpt-5.6-terra" => (
            &[Low, Medium, High, XHigh, Max, Ultra],
            Medium,
            Some(CodexMultiAgentVersion::V2),
        ),
        "gpt-5.6-luna" => (
            &[Low, Medium, High, XHigh, Max],
            Medium,
            Some(CodexMultiAgentVersion::V1),
        ),
        "gpt-5.5" | "gpt-5.4" | "gpt-5.4-mini" => (&[Low, Medium, High, XHigh], Medium, None),
        "gpt-5.3-codex-spark" => (&[Low, Medium, High, XHigh], High, None),
        _ => return None,
    };
    Some(ReasoningSupport::CodexNamed {
        supported: supported.to_vec(),
        multi_agent_reasoning_effort: matches!(
            model_id,
            "gpt-6.3-astra" | "gpt-6.2-sol" | "gpt-6.2-astra" | "gpt-6-astra" | "gpt-6.1-sol"
        )
        .then_some(XHigh),
        default_level: Some(default_level),
        multi_agent_version,
    })
}

/// GPT-6.2 models (bare id or `openai-codex/`-qualified, exact ids only).
/// Their API rejects `reasoning.effort: none` (use `low` for none/minimal)
/// and appends the top-level `instructions` field after `input`, so the
/// system prompt belongs in a leading developer message instead.
pub fn is_gpt_6_2_model(model: &str) -> bool {
    let id = model.strip_prefix("openai-codex/").unwrap_or(model);
    matches!(id, "gpt-6.2-sol" | "gpt-6.2-astra")
}

/// Models sent the GPT-6.2 request shape (bare id or `openai-codex/`-
/// qualified, exact ids only): the GPT-6.2 models and GPT-6.3 Astra. Off is
/// sent as `low`, and the system prompt goes as a leading developer message
/// instead of the top-level `instructions` field.
pub fn uses_gpt_6_2_wire(model: &str) -> bool {
    let id = model.strip_prefix("openai-codex/").unwrap_or(model);
    is_gpt_6_2_model(id) || id == "gpt-6.3-astra"
}

/// Whether `model_id` must never be sent an effort below `low` (`none` /
/// `minimal`): Off is planned as wire `low`.
pub fn codex_effort_floor_is_low(model_id: &str) -> bool {
    uses_gpt_6_2_wire(model_id)
}

/// Build the static catalog models with static capability data attached.
pub fn codex_static_catalog_models() -> Vec<CatalogModel> {
    [
        ("gpt-6.3-astra", "GPT-6.3-Astra"),
        ("gpt-6.2-sol", "GPT-6.2-Sol"),
        ("gpt-6.2-astra", "GPT-6.2-Astra"),
        ("gpt-6.1-sol", "GPT-6.1-Sol"),
        ("gpt-6-astra", "GPT-6-Astra"),
        ("gpt-6-luna", "GPT-6-Luna"),
        ("gpt-5.6-sol", "GPT-5.6-Sol"),
        ("gpt-5.6-terra", "GPT-5.6-Terra"),
        ("gpt-5.6-luna", "GPT-5.6-Luna"),
        ("gpt-5.5", "GPT-5.5"),
        ("gpt-5.4", "GPT-5.4"),
        ("gpt-5.4-mini", "GPT-5.4 Mini"),
        ("gpt-5.3-codex-spark", "GPT-5.3-Codex-Spark"),
    ]
    .into_iter()
    .filter_map(|(id, label)| {
        let mut m = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, id)?;
        m.provider_kind = CatalogProviderKind::OpenAiCodex;
        m.label = Some(label.to_string());
        m.reasoning = codex_static_capability(id).unwrap_or(ReasoningSupport::Unknown);
        // GPT-6.2: exact 1,050,000-token window from the official model pages.
        // GPT-6.3 Astra: 272,000 tokens, from the bundled Codex 0.177.3 row.
        if is_gpt_6_2_model(id) || id == "gpt-6.3-astra" {
            m.context_tokens = Some(agent_core::models::context_window_for_model(id));
        }
        // Exact input-modality evidence from the official local Codex cache,
        // verified 2026-09-05. Do not infer from generation/family names:
        // gpt-5.4 was not observed, and spark explicitly advertises text only.
        // GPT-6.2: "Text, Image" input on both official model pages.
        // GPT-6.3 Astra: text and image from the bundled Codex 0.177.3 row;
        // its audio input is not supported yet.
        if matches!(
            id,
            "gpt-6.3-astra"
                | "gpt-6.2-sol"
                | "gpt-6.2-astra"
                | "gpt-6.1-sol"
                | "gpt-6-astra"
                | "gpt-5.6-sol"
                | "gpt-5.6-terra"
                | "gpt-5.6-luna"
                | "gpt-5.5"
                | "gpt-5.4-mini"
        ) {
            m.input_modalities.push(Modality::Image);
        }
        // No static row has observed File support.
        m.source = CatalogSource::StaticFallback;
        Some(m)
    })
    .collect()
}

/// Build the broker-relative path for the ChatGPT backend Codex catalog
/// endpoint, including the required `client_version` query (matches
/// official Codex). An empty `client_version` falls back to the pinned
/// [`CODEX_CLIENT_VERSION`] — never SynapsCLI's own crate version, which
/// the backend would reject with an empty catalog.
pub fn codex_models_path(client_version: &str) -> String {
    let version = if client_version.trim().is_empty() {
        CODEX_CLIENT_VERSION
    } else {
        client_version.trim()
    };
    format!("{MODELS_PATH}?client_version={version}")
}

/// Full pinned models URL (host + path + client_version query).
pub fn codex_models_url(client_version: &str) -> String {
    format!("{MODELS_BASE_URL}{}", codex_models_path(client_version))
}

// ─── Live catalog wire types ──────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct CodexModelsResponse {
    models: Vec<CodexModelItem>,
}

#[derive(Debug, Deserialize)]
struct CodexModelItem {
    slug: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
    #[serde(default)]
    supported_in_api: Option<bool>,
    #[serde(default)]
    context_window: Option<u64>,
    /// Exact advertised inputs. Absence must not inherit static image support.
    #[serde(default)]
    input_modalities: Option<Vec<String>>,
    /// Live catalog reasoning metadata.
    #[serde(default)]
    supported_reasoning_levels: Option<Vec<CodexReasoningLevelItem>>,
    #[serde(default)]
    default_reasoning_level: Option<String>,
    #[serde(default)]
    multi_agent_version: Option<String>,
    #[serde(default)]
    multi_agent_reasoning_effort: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CodexReasoningLevelItem {
    effort: String,
}

// ─── Picker eligibility ───────────────────────────────────────────────────────

/// True when a Codex catalog row should appear as a selectable model.
///
/// Mirrors the official Codex picker rule: picker eligibility is determined by
/// list visibility. `supported_in_api` describes API-key support and therefore
/// must not filter the ChatGPT OAuth catalog.
pub fn codex_model_is_selectable(
    visibility: Option<&str>,
    _supported_in_api: Option<bool>,
) -> bool {
    match visibility.map(str::trim).filter(|v| !v.is_empty()) {
        None => true,
        Some("list") => true,
        Some(other) => {
            // Anything other than the known list-visible token is hidden.
            // Official Codex uses "list" for picker rows and "hide" for internal.
            other.eq_ignore_ascii_case("list")
        }
    }
}

// ─── Reasoning level parsing ──────────────────────────────────────────────────

/// Parse an ordered list of `CodexReasoningLevelItem` into `ReasoningLevel`
/// values, silently discarding unknown strings.
///
/// Unknown effort strings are ignored, never silently coerced to a known level.
fn parse_reasoning_levels(items: &[CodexReasoningLevelItem]) -> Vec<ReasoningLevel> {
    items
        .iter()
        .filter_map(|item| ReasoningLevel::parse(&item.effort))
        .collect()
}

/// Parse a `default_reasoning_level` string, returning `None` for unknown values.
fn parse_default_level(s: Option<&str>) -> Option<ReasoningLevel> {
    s.and_then(ReasoningLevel::parse)
}

fn parse_multi_agent_version(s: Option<&str>) -> Option<CodexMultiAgentVersion> {
    s.map(|version| match version {
        "v1" => CodexMultiAgentVersion::V1,
        "v2" => CodexMultiAgentVersion::V2,
        _ => CodexMultiAgentVersion::Unknown,
    })
}

/// Build a `ReasoningSupport` for a parsed Codex model item.
/// Falls back to static capability data when the live response omits the fields.
fn codex_reasoning_support(item: &CodexModelItem) -> ReasoningSupport {
    let default_level = parse_default_level(item.default_reasoning_level.as_deref());
    let multi_agent_version = parse_multi_agent_version(item.multi_agent_version.as_deref());
    let multi_agent_reasoning_effort =
        parse_default_level(item.multi_agent_reasoning_effort.as_deref());

    if let Some(items) = item.supported_reasoning_levels.as_deref() {
        return ReasoningSupport::CodexNamed {
            supported: parse_reasoning_levels(items),
            multi_agent_reasoning_effort,
            default_level,
            multi_agent_version,
        };
    }
    // A live row may omit reasoning levels, so retain the existing static
    // level fallback. Never backfill the live row's collaboration version:
    // missing live V2 evidence must not authorize Ultra.
    match codex_static_capability(&item.slug) {
        Some(ReasoningSupport::CodexNamed {
            supported,
            default_level: static_default,
            ..
        }) => ReasoningSupport::CodexNamed {
            supported,
            default_level: default_level.or(static_default),
            // Live absence must not borrow Astra's offline override.
            multi_agent_reasoning_effort,
            multi_agent_version,
        },
        Some(other) => other,
        None => ReasoningSupport::Unknown,
    }
}

// ─── Parser ───────────────────────────────────────────────────────────────────

/// Parse the ChatGPT backend-api models response into normalized catalog rows.
///
/// Response shape: `{ "models": [ { "slug", "display_name", "visibility",
/// "supported_in_api", "context_window",
/// "supported_reasoning_levels": [{"effort": "..."}],
/// "default_reasoning_level": "...", ... }, ... ] }`.
pub fn parse_codex_catalog_models(body: &str) -> Result<Vec<CatalogModel>, serde_json::Error> {
    let resp: CodexModelsResponse = serde_json::from_str(body)?;
    let models: Vec<CatalogModel> = resp
        .models
        .into_iter()
        .filter(|item| codex_model_is_selectable(item.visibility.as_deref(), item.supported_in_api))
        .filter_map(|item| {
            let reasoning = codex_reasoning_support(&item);
            let mut m = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, item.slug)?;
            m.provider_kind = CatalogProviderKind::OpenAiCodex;
            m.label = item.display_name.filter(|name| !name.trim().is_empty());
            m.context_tokens = item.context_window;
            if let Some(modalities) = item.input_modalities {
                // Even an explicit empty/text-only list is authoritative. Unknown
                // tokens remain Other and never authorize a supported modality.
                m.input_modalities = modalities.iter().map(|m| Modality::from_str(m)).collect();
            }
            m.reasoning = reasoning;
            m.source = CatalogSource::Live;
            Some(m)
        })
        .collect();
    Ok(models)
}

// ─── Typed request planning ───────────────────────────────────────────────────

/// Reasoning values accepted by the Codex Responses request wire.
/// Logical Ultra is deliberately absent and must be lowered by the planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexWireEffort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl CodexWireEffort {
    fn from_level(level: ReasoningLevel) -> Option<Self> {
        match level {
            ReasoningLevel::Low => Some(Self::Low),
            ReasoningLevel::Medium => Some(Self::Medium),
            ReasoningLevel::High => Some(Self::High),
            ReasoningLevel::XHigh => Some(Self::XHigh),
            ReasoningLevel::Max => Some(Self::Max),
            // Logical/omission modes must never be emitted as wire effort.
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexExecutionMode {
    Standard,
    Max,
    Ultra,
}

impl CodexExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexMultiAgentMode {
    ExplicitRequestOnly,
    Proactive,
}

impl CodexMultiAgentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitRequestOnly => "explicit_request_only",
            Self::Proactive => "proactive",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionRole {
    #[default]
    Foreground,
    Worker,
    Internal,
}

impl ExecutionRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Worker => "worker",
            Self::Internal => "internal",
        }
    }
}

/// Backward-compatible name; request role semantics are provider-neutral.
pub type CodexRequestRole = ExecutionRole;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexCapabilitySource {
    Live,
    Static,
}

impl CodexCapabilitySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Static => "static",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexPlanErrorCode {
    InvalidProviderIdentity,
    CapabilityMetadataMissing,
    UnsupportedReasoningLevel,
    UltraRequiresMultiAgentV2,
}

impl CodexPlanErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidProviderIdentity => "invalid_provider_identity",
            Self::CapabilityMetadataMissing => "capability_metadata_missing",
            Self::UnsupportedReasoningLevel => "unsupported_reasoning_level",
            Self::UltraRequiresMultiAgentV2 => "ultra_requires_multi_agent_v2",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexPlanError {
    code: CodexPlanErrorCode,
    message: String,
}

impl CodexPlanError {
    fn new(code: CodexPlanErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> CodexPlanErrorCode {
        self.code
    }
}

impl std::fmt::Display for CodexPlanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CodexPlanError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexExecutionPlan {
    pub qualified_model: String,
    pub selected_level: ReasoningLevel,
    pub mode: CodexExecutionMode,
    pub wire_effort: Option<CodexWireEffort>,
    pub multi_agent_version: Option<CodexMultiAgentVersion>,
    pub multi_agent_mode: Option<CodexMultiAgentMode>,
    pub request_role: CodexRequestRole,
    pub capability_source: Option<CodexCapabilitySource>,
}

impl CodexExecutionPlan {
    pub fn automatic_delegation(&self) -> bool {
        self.multi_agent_mode == Some(CodexMultiAgentMode::Proactive)
    }

    pub fn wire_effort_label(&self) -> &'static str {
        self.wire_effort.map_or("omitted", CodexWireEffort::as_str)
    }

    pub fn multi_agent_version_label(&self) -> &'static str {
        self.multi_agent_version
            .map_or("missing", CodexMultiAgentVersion::as_str)
    }

    pub fn multi_agent_mode_label(&self) -> &'static str {
        self.multi_agent_mode
            .map_or("disabled", CodexMultiAgentMode::as_str)
    }
}

#[derive(Debug, Clone)]
struct CodexCapabilitySnapshot {
    supported: Vec<ReasoningLevel>,
    multi_agent_reasoning_effort: Option<ReasoningLevel>,
    multi_agent_version: Option<CodexMultiAgentVersion>,
    source: CodexCapabilitySource,
}

fn snapshot_from_model(
    model: &CatalogModel,
    source: CodexCapabilitySource,
) -> Option<CodexCapabilitySnapshot> {
    match &model.reasoning {
        ReasoningSupport::CodexNamed {
            supported,
            multi_agent_reasoning_effort,
            multi_agent_version,
            ..
        } => Some(CodexCapabilitySnapshot {
            supported: supported.clone(),
            multi_agent_reasoning_effort: *multi_agent_reasoning_effort,
            multi_agent_version: *multi_agent_version,
            source,
        }),
        _ => None,
    }
}

fn authoritative_source(
    model: &CatalogModel,
    qualified_model: &str,
) -> Result<CodexCapabilitySource, CodexPlanError> {
    match model.source {
        CatalogSource::Live => Ok(CodexCapabilitySource::Live),
        CatalogSource::StaticFallback => Ok(CodexCapabilitySource::Static),
        CatalogSource::StaticWithLive | CatalogSource::Inferred => Err(CodexPlanError::new(
            CodexPlanErrorCode::CapabilityMetadataMissing,
            format!(
                "authoritative exact-model capability metadata is unavailable for {qualified_model}"
            ),
        )),
    }
}

fn authoritative_capability(
    qualified_model: &str,
    model_id: &str,
    catalog_model: Option<&CatalogModel>,
) -> Result<Option<CodexCapabilitySnapshot>, CodexPlanError> {
    if let Some(model) = catalog_model {
        if model.runtime_id() != qualified_model
            || model.provider_kind != CatalogProviderKind::OpenAiCodex
        {
            return Err(CodexPlanError::new(
                CodexPlanErrorCode::InvalidProviderIdentity,
                format!("catalog identity does not match exact Codex model {qualified_model}"),
            ));
        }
        let source = authoritative_source(model, qualified_model)?;
        return Ok(snapshot_from_model(model, source));
    }

    // A present live row is authoritative even when it lacks usable Codex
    // metadata. Never mix that absence with a static V2 fallback.
    if let Some(model) = super::capability_cache::get(qualified_model) {
        if model.runtime_id() != qualified_model
            || model.provider_kind != CatalogProviderKind::OpenAiCodex
        {
            return Err(CodexPlanError::new(
                CodexPlanErrorCode::InvalidProviderIdentity,
                format!(
                    "cached catalog identity does not match exact Codex model {qualified_model}"
                ),
            ));
        }
        let source = authoritative_source(&model, qualified_model)?;
        return Ok(snapshot_from_model(&model, source));
    }

    Ok(match codex_static_capability(model_id) {
        Some(ReasoningSupport::CodexNamed {
            supported,
            multi_agent_reasoning_effort,
            multi_agent_version,
            ..
        }) => Some(CodexCapabilitySnapshot {
            supported,
            multi_agent_reasoning_effort,
            multi_agent_version,
            source: CodexCapabilitySource::Static,
        }),
        _ => None,
    })
}

/// Derive the exact Codex request contract from provider-qualified identity,
/// logical selection, authoritative capability metadata, and runtime role.
pub fn plan_codex_execution(
    qualified_model: &str,
    selected_level: ReasoningLevel,
    request_role: CodexRequestRole,
    catalog_model: Option<&CatalogModel>,
) -> Result<CodexExecutionPlan, CodexPlanError> {
    let Some(model_id) = qualified_model.strip_prefix("openai-codex/") else {
        return Err(CodexPlanError::new(
            CodexPlanErrorCode::InvalidProviderIdentity,
            format!("{qualified_model} is not an exact openai-codex identity"),
        ));
    };
    if model_id.is_empty() || model_id.contains('/') {
        return Err(CodexPlanError::new(
            CodexPlanErrorCode::InvalidProviderIdentity,
            format!("{qualified_model} is not an exact openai-codex identity"),
        ));
    }

    let capability = authoritative_capability(qualified_model, model_id, catalog_model)?;
    if !matches!(
        selected_level,
        ReasoningLevel::Off | ReasoningLevel::Adaptive
    ) {
        let Some(capability) = capability.as_ref() else {
            return Err(CodexPlanError::new(
                CodexPlanErrorCode::CapabilityMetadataMissing,
                format!(
                    "no capability metadata for {qualified_model}; cannot authorize level '{selected_level}'"
                ),
            ));
        };
        if !capability.supported.contains(&selected_level) {
            return Err(CodexPlanError::new(
                CodexPlanErrorCode::UnsupportedReasoningLevel,
                format!(
                    "reasoning level '{selected_level}' is not supported by {qualified_model}; supported: [{}]",
                    capability
                        .supported
                        .iter()
                        .map(|level| level.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
    }

    let multi_agent_version = capability
        .as_ref()
        .and_then(|capability| capability.multi_agent_version);
    if selected_level == ReasoningLevel::Ultra
        && multi_agent_version != Some(CodexMultiAgentVersion::V2)
    {
        return Err(CodexPlanError::new(
            CodexPlanErrorCode::UltraRequiresMultiAgentV2,
            format!(
                "reasoning level 'ultra' requires multi-agent v2 capability for {qualified_model}"
            ),
        ));
    }

    let mode = match selected_level {
        ReasoningLevel::Max => CodexExecutionMode::Max,
        ReasoningLevel::Ultra => CodexExecutionMode::Ultra,
        _ => CodexExecutionMode::Standard,
    };
    let wire_effort = if selected_level == ReasoningLevel::Ultra {
        // Official Codex client::reasoning_effort_for_request applies this to
        // BOTH foreground and worker requests. Honor only a supported wire
        // effort; otherwise prefer Max, then the last supported wire effort.
        // A malformed ladder with no wire effort fails closed before network.
        let cap = capability
            .as_ref()
            .expect("Ultra capability validated above");
        Some(
            cap.multi_agent_reasoning_effort
                .filter(|level| cap.supported.contains(level))
                .and_then(CodexWireEffort::from_level)
                .or_else(|| {
                    cap.supported
                        .contains(&ReasoningLevel::Max)
                        .then_some(CodexWireEffort::Max)
                })
                .or_else(|| {
                    cap.supported
                        .iter()
                        .rev()
                        .find_map(|level| CodexWireEffort::from_level(*level))
                })
                .ok_or_else(|| {
                    CodexPlanError::new(
                        CodexPlanErrorCode::CapabilityMetadataMissing,
                        format!("no supported wire effort for Ultra on {qualified_model}"),
                    )
                })?,
        )
    } else if selected_level == ReasoningLevel::Off && codex_effort_floor_is_low(model_id) {
        // GPT-6.2 rejects `none` (docs: use `low` for none/minimal), so Off
        // is sent as the lowest accepted effort instead of being omitted.
        Some(CodexWireEffort::Low)
    } else {
        CodexWireEffort::from_level(selected_level)
    };
    let multi_agent_mode = if request_role == CodexRequestRole::Foreground
        && multi_agent_version == Some(CodexMultiAgentVersion::V2)
    {
        Some(if selected_level == ReasoningLevel::Ultra {
            CodexMultiAgentMode::Proactive
        } else {
            CodexMultiAgentMode::ExplicitRequestOnly
        })
    } else {
        None
    };

    Ok(CodexExecutionPlan {
        qualified_model: qualified_model.to_string(),
        selected_level,
        mode,
        wire_effort,
        multi_agent_version,
        multi_agent_mode,
        request_role,
        capability_source: capability.map(|capability| capability.source),
    })
}

// ─── Capability validation helper ─────────────────────────────────────────────

/// Validate that the given `level` is supported by the Codex model identified
/// by `model_id`. Uses the provided catalog when available, else falls back to
/// the static table.
///
/// Returns `Ok(())` if supported, `Err(message)` if not.
/// Always fails for providers without authoritative Codex metadata.
pub fn validate_codex_level(
    model_id: &str,
    level: ReasoningLevel,
    catalog_model: Option<&CatalogModel>,
) -> Result<(), String> {
    let qualified = format!("openai-codex/{model_id}");
    plan_codex_execution(
        &qualified,
        level,
        CodexRequestRole::Foreground,
        catalog_model,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("fixtures/openai_codex_models.json");
    /// Trimmed rows from the bundled Codex 0.177.3 catalog.
    const FIXTURE_0177: &str = include_str!("fixtures/openai_codex_models_0177.json");

    #[test]
    fn catalog_rows_never_gate_hosted_web_search() {
        use crate::runtime::openai::codex_wire::codex_web_search_unsupported_reason as reason;
        // Real row shape (2026-10 live cache). `use_responses_lite` is
        // upstream's request-format switch and `supports_search_tool` is
        // tool_search; Synaps sends full Responses requests, so neither keeps
        // hosted web_search off (only spark and a learned rejection do).
        let body = r#"{"models":[
            {"slug":"gpt-zz-live-lite","visibility":"list","use_responses_lite":true,
             "supports_search_tool":true,"web_search_tool_type":"text_and_image"},
            {"slug":"gpt-zz-live-full","visibility":"list","use_responses_lite":false,
             "supports_search_tool":false,"web_search_tool_type":"text"},
            {"slug":"gpt-zz-live-silent","visibility":"list"}
        ]}"#;
        assert_eq!(parse_codex_catalog_models(body).unwrap().len(), 3);
        assert_eq!(reason("gpt-zz-live-lite"), None);
        assert_eq!(reason("gpt-zz-live-full"), None);
        assert_eq!(reason("gpt-zz-live-silent"), None);
    }

    #[test]
    fn input_modalities_use_only_exact_observed_static_and_fixture_rows() {
        for models in [
            codex_static_catalog_models(),
            parse_codex_catalog_models(FIXTURE).unwrap(),
        ] {
            for model in models {
                let expected = match model.id.as_str() {
                    "gpt-6.3-astra" | "gpt-6.2-sol" | "gpt-6.2-astra" | "gpt-6.1-sol"
                    | "gpt-6-astra" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-5.6-luna" | "gpt-5.5"
                    | "gpt-5.4-mini" => {
                        vec![Modality::Text, Modality::Image]
                    }
                    // 5.4 unobserved; spark explicitly text-only; 6-luna
                    // not observed in the local Codex cache.
                    "gpt-5.4" | "gpt-5.3-codex-spark" | "gpt-6-luna" => vec![Modality::Text],
                    _ => panic!("unexpected selectable fixture row"),
                };
                assert_eq!(model.input_modalities, expected, "{}", model.id);
                assert!(!model.input_modalities.contains(&Modality::File));
            }
        }
    }

    #[test]
    fn live_input_modalities_never_backfill_static_images() {
        for (field, expected) in [
            ("", vec![Modality::Text]),
            (r#", "input_modalities": null"#, vec![Modality::Text]),
            (r#", "input_modalities": ["text"]"#, vec![Modality::Text]),
            (r#", "input_modalities": []"#, vec![]),
            (r#", "input_modalities": ["image"]"#, vec![Modality::Image]),
            (
                r#", "input_modalities": ["text", "file"]"#,
                vec![Modality::Text, Modality::File],
            ),
            (
                r#", "input_modalities": ["Image", "image/png", "future"]"#,
                vec![
                    Modality::Other("Image".into()),
                    Modality::Other("image/png".into()),
                    Modality::Other("future".into()),
                ],
            ),
        ] {
            let body = format!(r#"{{"models":[{{"slug":"gpt-6-astra"{field}}}]}}"#);
            let models = parse_codex_catalog_models(&body).unwrap();
            assert_eq!(models[0].input_modalities, expected);
            assert_eq!(models[0].source, CatalogSource::Live);
        }
    }

    #[test]
    fn malformed_input_modalities_reject_catalog_instead_of_authorizing_static() {
        for value in [
            r#""image""#,
            "true",
            "{}",
            "[null]",
            "[1]",
            r#"["text", {}]"#,
        ] {
            let body =
                format!(r#"{{"models":[{{"slug":"gpt-6-astra","input_modalities":{value}}}]}}"#);
            assert!(parse_codex_catalog_models(&body).is_err());
        }
    }

    fn ultra_test_row(
        id: &str,
        levels: &[&str],
        override_value: serde_json::Value,
    ) -> CatalogModel {
        let body = serde_json::json!({"models": [{
            "slug": id, "visibility": "list", "multi_agent_version": "v2",
            "supported_reasoning_levels": levels.iter().map(|level| serde_json::json!({"effort": level})).collect::<Vec<_>>(),
            "multi_agent_reasoning_effort": override_value,
        }]}).to_string();
        parse_codex_catalog_models(&body).unwrap().remove(0)
    }

    #[test]
    fn ultra_uses_supported_override_for_foreground_worker_and_internal() {
        for (value, wire) in [
            ("low", CodexWireEffort::Low),
            ("medium", CodexWireEffort::Medium),
            ("high", CodexWireEffort::High),
            ("xhigh", CodexWireEffort::XHigh),
            ("max", CodexWireEffort::Max),
        ] {
            let row = ultra_test_row(
                "gpt-override-matrix",
                &["low", "medium", "high", "xhigh", "max", "ultra"],
                value.into(),
            );
            for role in [
                CodexRequestRole::Foreground,
                CodexRequestRole::Worker,
                CodexRequestRole::Internal,
            ] {
                let plan = plan_codex_execution(
                    &row.runtime_id(),
                    ReasoningLevel::Ultra,
                    role,
                    Some(&row),
                )
                .unwrap();
                assert_eq!(plan.selected_level, ReasoningLevel::Ultra);
                assert_eq!(plan.wire_effort, Some(wire));
                assert_eq!(
                    plan.automatic_delegation(),
                    role == CodexRequestRole::Foreground
                );
            }
        }
    }

    #[test]
    fn ultra_invalid_or_absent_override_uses_supported_fallback_only() {
        for value in [
            serde_json::Value::Null,
            "future".into(),
            "ultra".into(),
            "adaptive".into(),
            "off".into(),
            "ultracode".into(),
            "high".into(),
        ] {
            for (levels, expected) in [
                (vec!["low", "max", "xhigh", "ultra"], CodexWireEffort::Max),
                (vec!["low", "xhigh", "ultra"], CodexWireEffort::XHigh),
                (vec!["low", "ultra"], CodexWireEffort::Low),
            ] {
                let row = ultra_test_row("gpt-fallback-matrix", &levels, value.clone());
                let plan = plan_codex_execution(
                    &row.runtime_id(),
                    ReasoningLevel::Ultra,
                    CodexRequestRole::Foreground,
                    Some(&row),
                )
                .unwrap();
                assert_eq!(
                    plan.wire_effort,
                    Some(expected),
                    "override={value} levels={levels:?}"
                );
            }
        }
        let row = ultra_test_row("gpt-no-wire-effort", &["ultra"], "xhigh".into());
        assert_eq!(
            plan_codex_execution(
                &row.runtime_id(),
                ReasoningLevel::Ultra,
                CodexRequestRole::Foreground,
                Some(&row)
            )
            .unwrap_err()
            .code(),
            CodexPlanErrorCode::CapabilityMetadataMissing
        );
    }

    #[test]
    fn astra_live_absence_never_borrows_static_xhigh_override() {
        for levels in [
            Some(serde_json::json!([{"effort":"max"},{"effort":"ultra"}])),
            None,
        ] {
            for value in [None, Some(serde_json::Value::Null), Some("future".into())] {
                let mut body = serde_json::json!({"models":[{"slug":"gpt-6-astra", "multi_agent_version":"v2"}]});
                if let Some(levels) = &levels {
                    body["models"][0]["supported_reasoning_levels"] = levels.clone();
                }
                if let Some(value) = value {
                    body["models"][0]["multi_agent_reasoning_effort"] = value;
                }
                let row = parse_codex_catalog_models(&body.to_string())
                    .unwrap()
                    .remove(0);
                let plan = plan_codex_execution(
                    &row.runtime_id(),
                    ReasoningLevel::Ultra,
                    CodexRequestRole::Foreground,
                    Some(&row),
                )
                .unwrap();
                assert_eq!(plan.wire_effort, Some(CodexWireEffort::Max));
                assert_eq!(plan.capability_source, Some(CodexCapabilitySource::Live));
            }
        }
    }

    #[test]
    fn ultra_override_survives_cache_and_refresh_removal() {
        // Synthetic exact identity avoids races with any live/ambient catalog.
        let id = "gpt-ultra-cache-override-removal";
        let row = ultra_test_row(id, &["high", "max", "ultra"], "high".into());
        let qualified = row.runtime_id();
        super::super::capability_cache::insert(row);
        assert_eq!(
            plan_codex_execution(
                &qualified,
                ReasoningLevel::Ultra,
                CodexRequestRole::Worker,
                None
            )
            .unwrap()
            .wire_effort,
            Some(CodexWireEffort::High)
        );
        let row = ultra_test_row(id, &["high", "max", "ultra"], serde_json::Value::Null);
        super::super::capability_cache::insert(row);
        assert_eq!(
            plan_codex_execution(
                &qualified,
                ReasoningLevel::Ultra,
                CodexRequestRole::Worker,
                None
            )
            .unwrap()
            .wire_effort,
            Some(CodexWireEffort::Max)
        );
    }

    #[test]
    fn astra_override_does_not_change_explicit_levels_or_omission_modes() {
        let row = parse_codex_catalog_models(FIXTURE).unwrap().remove(0);
        for (level, wire) in [
            (ReasoningLevel::Max, Some(CodexWireEffort::Max)),
            (ReasoningLevel::XHigh, Some(CodexWireEffort::XHigh)),
            (ReasoningLevel::Medium, Some(CodexWireEffort::Medium)),
            (ReasoningLevel::Off, None),
            (ReasoningLevel::Adaptive, None),
        ] {
            let plan = plan_codex_execution(
                &row.runtime_id(),
                level,
                CodexRequestRole::Foreground,
                Some(&row),
            )
            .unwrap();
            assert_eq!(plan.wire_effort, wire);
            assert!(!plan.automatic_delegation());
        }
        assert!(validate_codex_level("gpt-6-astra-wm", ReasoningLevel::Ultra, None).is_err());
    }

    #[test]
    fn ultra_override_does_not_grant_missing_v2() {
        for version in [None, Some("v1"), Some("future")] {
            let mut body = serde_json::json!({"models":[{"slug":"gpt-6-astra", "multi_agent_reasoning_effort":"xhigh"}]});
            if let Some(version) = version {
                body["models"][0]["multi_agent_version"] = version.into();
            }
            let row = parse_codex_catalog_models(&body.to_string())
                .unwrap()
                .remove(0);
            assert_eq!(
                plan_codex_execution(
                    &row.runtime_id(),
                    ReasoningLevel::Ultra,
                    CodexRequestRole::Foreground,
                    Some(&row)
                )
                .unwrap_err()
                .code(),
                CodexPlanErrorCode::UltraRequiresMultiAgentV2
            );
        }
    }

    #[test]
    fn parse_fixture_matches_list_visible_chatgpt_picker_models() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "gpt-6-astra",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-5.6-luna",
                "gpt-5.5",
                "gpt-5.4",
                "gpt-5.4-mini",
                "gpt-5.3-codex-spark",
            ]
        );
        // `supported_in_api` describes API-key availability, not ChatGPT OAuth
        // picker eligibility. Spark is list-visible despite this being false.
        assert!(ids.contains(&"gpt-5.3-codex-spark"));
        // Non-list-visible backend rows are not user-selectable.
        assert!(!ids.contains(&"codex-auto-review"));
        assert!(!ids.contains(&"codex-internal-eval"));
        assert!(models
            .iter()
            .all(|m| m.runtime_id().starts_with("openai-codex/")));
        assert!(models.iter().all(|m| m.source == CatalogSource::Live));
        assert!(models
            .iter()
            .all(|m| m.provider_kind == CatalogProviderKind::OpenAiCodex));
    }

    #[test]
    fn parse_fixture_reads_display_name_and_context_window() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let gpt55 = models.iter().find(|m| m.id == "gpt-5.5").unwrap();
        assert_eq!(gpt55.label.as_deref(), Some("GPT-5.5"));
        assert_eq!(gpt55.context_tokens, Some(272_000));
    }

    #[test]
    fn execution_plan_fixture_preserves_multi_agent_versions() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let version = |id: &str| {
            models
                .iter()
                .find(|model| model.id == id)
                .and_then(CatalogModel::codex_multi_agent_version)
        };
        assert_eq!(version("gpt-6-astra"), Some(CodexMultiAgentVersion::V2));
        assert_eq!(version("gpt-5.6-sol"), Some(CodexMultiAgentVersion::V2));
        assert_eq!(version("gpt-5.6-terra"), Some(CodexMultiAgentVersion::V2));
        assert_eq!(version("gpt-5.6-luna"), Some(CodexMultiAgentVersion::V1));
        assert_eq!(version("gpt-5.5"), None);
    }

    #[test]
    fn execution_plan_maps_max_ultra_and_xhigh_exactly() {
        let max = plan_codex_execution(
            "openai-codex/gpt-5.6-sol",
            ReasoningLevel::Max,
            CodexRequestRole::Foreground,
            None,
        )
        .expect("Sol Max plan");
        assert_eq!(max.mode, CodexExecutionMode::Max);
        assert_eq!(max.wire_effort, Some(CodexWireEffort::Max));
        assert_eq!(
            max.multi_agent_mode,
            Some(CodexMultiAgentMode::ExplicitRequestOnly)
        );

        let ultra = plan_codex_execution(
            "openai-codex/gpt-5.6-sol",
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            None,
        )
        .expect("Sol Ultra plan");
        assert_eq!(ultra.mode, CodexExecutionMode::Ultra);
        assert_eq!(ultra.wire_effort, Some(CodexWireEffort::Max));
        assert_eq!(ultra.multi_agent_mode, Some(CodexMultiAgentMode::Proactive));

        let xhigh = plan_codex_execution(
            "openai-codex/gpt-5.6-sol",
            ReasoningLevel::XHigh,
            CodexRequestRole::Foreground,
            None,
        )
        .expect("Sol XHigh plan");
        assert_eq!(xhigh.mode, CodexExecutionMode::Standard);
        assert_eq!(xhigh.wire_effort, Some(CodexWireEffort::XHigh));
        assert_eq!(
            xhigh.multi_agent_mode,
            Some(CodexMultiAgentMode::ExplicitRequestOnly)
        );
    }

    #[test]
    fn execution_plan_luna_max_uses_max_without_v2_context() {
        let plan = plan_codex_execution(
            "openai-codex/gpt-5.6-luna",
            ReasoningLevel::Max,
            CodexRequestRole::Foreground,
            None,
        )
        .expect("Luna Max plan");
        assert_eq!(plan.wire_effort, Some(CodexWireEffort::Max));
        assert_eq!(plan.multi_agent_version, Some(CodexMultiAgentVersion::V1));
        assert_eq!(plan.multi_agent_mode, None);
    }

    #[test]
    fn execution_plan_worker_ultra_never_enables_proactive_mode() {
        let plan = plan_codex_execution(
            "openai-codex/gpt-5.6-sol",
            ReasoningLevel::Ultra,
            CodexRequestRole::Worker,
            None,
        )
        .expect("worker Ultra plan");
        assert_eq!(plan.wire_effort, Some(CodexWireEffort::Max));
        assert_eq!(plan.multi_agent_mode, None);
        assert!(!plan.automatic_delegation());
    }

    #[test]
    fn execution_plan_ultra_requires_live_v2_without_static_backfill() {
        for (slug, version_field) in [
            ("gpt-ultra-live-missing", ""),
            ("gpt-ultra-live-v1", r#", "multi_agent_version": "v1""#),
            ("gpt-ultra-live-unknown", r#", "multi_agent_version": "v3""#),
        ] {
            let body = format!(
                r#"{{"models":[{{
                    "slug":"{slug}",
                    "visibility":"list",
                    "supported_reasoning_levels":[{{"effort":"max"}},{{"effort":"ultra"}}]
                    {version_field}
                }}]}}"#
            );
            let models = parse_codex_catalog_models(&body).expect("parse live row");
            let error = plan_codex_execution(
                &format!("openai-codex/{slug}"),
                ReasoningLevel::Ultra,
                CodexRequestRole::Foreground,
                Some(&models[0]),
            )
            .expect_err("live missing/v1/unknown version must deny Ultra");
            assert_eq!(error.code(), CodexPlanErrorCode::UltraRequiresMultiAgentV2);
        }
    }

    #[test]
    fn execution_plan_rejects_wrong_provider_identity() {
        let error = plan_codex_execution(
            "openrouter/gpt-5.6-sol",
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            None,
        )
        .expect_err("wrong provider must fail closed");
        assert_eq!(error.code(), CodexPlanErrorCode::InvalidProviderIdentity);
    }

    #[test]
    fn execution_plan_rejects_wrong_provider_kind_in_cache() {
        let id = "gpt-cached-provider-kind-spoof";
        let qualified = format!("openai-codex/{id}");
        let mut spoofed = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, id).unwrap();
        spoofed.reasoning = ReasoningSupport::CodexNamed {
            multi_agent_reasoning_effort: None,
            supported: vec![ReasoningLevel::Max, ReasoningLevel::Ultra],
            default_level: Some(ReasoningLevel::Max),
            multi_agent_version: Some(CodexMultiAgentVersion::V2),
        };
        super::super::capability_cache::insert(spoofed);

        let error = plan_codex_execution(
            &qualified,
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            None,
        )
        .expect_err("cache rows must preserve the exact Codex provider kind");
        assert_eq!(error.code(), CodexPlanErrorCode::InvalidProviderIdentity);
    }

    #[test]
    fn execution_plan_rejects_inferred_capability_provenance() {
        fn inferred_model(id: &str) -> CatalogModel {
            let mut model = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, id).unwrap();
            model.provider_kind = CatalogProviderKind::OpenAiCodex;
            model.source = CatalogSource::Inferred;
            model.reasoning = ReasoningSupport::CodexNamed {
                multi_agent_reasoning_effort: None,
                supported: vec![ReasoningLevel::Max, ReasoningLevel::Ultra],
                default_level: Some(ReasoningLevel::Max),
                multi_agent_version: Some(CodexMultiAgentVersion::V2),
            };
            model
        }

        let explicit_id = "gpt-inferred-explicit-provenance";
        let explicit = inferred_model(explicit_id);
        let explicit_error = plan_codex_execution(
            &format!("openai-codex/{explicit_id}"),
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            Some(&explicit),
        )
        .expect_err("inferred explicit metadata must never authorize Ultra");
        assert_eq!(
            explicit_error.code(),
            CodexPlanErrorCode::CapabilityMetadataMissing
        );

        let cached_id = "gpt-inferred-cached-provenance";
        super::super::capability_cache::insert(inferred_model(cached_id));
        let cached_error = plan_codex_execution(
            &format!("openai-codex/{cached_id}"),
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            None,
        )
        .expect_err("inferred cached metadata must never authorize Ultra");
        assert_eq!(
            cached_error.code(),
            CodexPlanErrorCode::CapabilityMetadataMissing
        );
    }

    // ── Reasoning level parsing from fixture ──────────────────────────────────

    #[test]
    fn parse_fixture_astra_is_first_with_full_ladder_and_v2() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let astra = &models[0];
        assert_eq!(
            astra.id, "gpt-6-astra",
            "astra is priority 1 in the live catalog"
        );
        assert_eq!(astra.label.as_deref(), Some("GPT-6-Astra"));
        assert_eq!(astra.context_tokens, Some(272_000));
        for level in [
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh,
            ReasoningLevel::Max,
            ReasoningLevel::Ultra,
        ] {
            assert!(
                astra.codex_supports_level(level),
                "astra must support {level}"
            );
        }
        assert_eq!(
            astra.codex_multi_agent_version(),
            Some(CodexMultiAgentVersion::V2)
        );
        assert_eq!(astra.runtime_id(), "openai-codex/gpt-6-astra");
    }

    #[test]
    fn parse_fixture_sol_has_ultra() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let sol = models.iter().find(|m| m.id == "gpt-5.6-sol").unwrap();
        assert!(
            sol.codex_supports_level(ReasoningLevel::Ultra),
            "sol must support ultra"
        );
        assert!(sol.codex_supports_level(ReasoningLevel::Max));
        assert!(sol.codex_supports_level(ReasoningLevel::XHigh));
    }

    #[test]
    fn parse_fixture_terra_has_ultra() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let terra = models.iter().find(|m| m.id == "gpt-5.6-terra").unwrap();
        assert!(terra.codex_supports_level(ReasoningLevel::Ultra));
        assert!(terra.codex_supports_level(ReasoningLevel::Max));
    }

    #[test]
    fn parse_fixture_luna_has_max_not_ultra() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let luna = models.iter().find(|m| m.id == "gpt-5.6-luna").unwrap();
        assert!(luna.codex_supports_level(ReasoningLevel::Max));
        assert!(
            !luna.codex_supports_level(ReasoningLevel::Ultra),
            "luna must NOT support ultra"
        );
    }

    #[test]
    fn parse_fixture_gpt55_has_xhigh_not_max_or_ultra() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let m = models.iter().find(|m| m.id == "gpt-5.5").unwrap();
        assert!(m.codex_supports_level(ReasoningLevel::XHigh));
        assert!(
            !m.codex_supports_level(ReasoningLevel::Max),
            "gpt-5.5 must NOT support max"
        );
        assert!(
            !m.codex_supports_level(ReasoningLevel::Ultra),
            "gpt-5.5 must NOT support ultra"
        );
    }

    #[test]
    fn parse_fixture_spark_has_xhigh_not_max_or_ultra() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let spark = models
            .iter()
            .find(|m| m.id == "gpt-5.3-codex-spark")
            .unwrap();
        assert!(spark.codex_supports_level(ReasoningLevel::XHigh));
        assert!(!spark.codex_supports_level(ReasoningLevel::Max));
        assert!(!spark.codex_supports_level(ReasoningLevel::Ultra));
    }

    #[test]
    fn parse_fixture_default_levels_match_observed_cache() {
        let models = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let get = |id: &str| {
            models
                .iter()
                .find(|m| m.id == id)
                .unwrap_or_else(|| panic!("missing {id}"))
        };
        let default_of = |id: &str| match &get(id).reasoning {
            ReasoningSupport::CodexNamed { default_level, .. } => *default_level,
            other => panic!("{id}: expected CodexNamed, got {other:?}"),
        };
        assert_eq!(
            default_of("gpt-6-astra"),
            Some(ReasoningLevel::Medium),
            "astra"
        );
        assert_eq!(default_of("gpt-5.6-sol"), Some(ReasoningLevel::Low), "sol");
        assert_eq!(
            default_of("gpt-5.6-terra"),
            Some(ReasoningLevel::Medium),
            "terra"
        );
        assert_eq!(
            default_of("gpt-5.6-luna"),
            Some(ReasoningLevel::Medium),
            "luna"
        );
        assert_eq!(default_of("gpt-5.5"), Some(ReasoningLevel::Medium), "5.5");
        assert_eq!(default_of("gpt-5.4"), Some(ReasoningLevel::Medium), "5.4");
        assert_eq!(
            default_of("gpt-5.4-mini"),
            Some(ReasoningLevel::Medium),
            "5.4-mini"
        );
        assert_eq!(
            default_of("gpt-5.3-codex-spark"),
            Some(ReasoningLevel::High),
            "spark"
        );
    }

    #[test]
    fn unknown_effort_strings_are_ignored_not_coerced() {
        let body = r#"{"models":[{
            "slug": "gpt-test",
            "visibility": "list",
            "supported_reasoning_levels": [
                {"effort": "low"},
                {"effort": "hyper-ultra-experimental"},
                {"effort": "high"}
            ]
        }]}"#;
        let models = parse_codex_catalog_models(body).unwrap();
        let m = &models[0];
        // "hyper-ultra-experimental" is silently dropped; only low and high survive.
        assert!(m.codex_supports_level(ReasoningLevel::Low));
        assert!(m.codex_supports_level(ReasoningLevel::High));
        assert!(!m.codex_supports_level(ReasoningLevel::Ultra));
        assert!(!m.codex_supports_level(ReasoningLevel::Max));
    }

    #[test]
    fn live_known_model_with_only_unknown_efforts_does_not_borrow_static_ultra() {
        let item: CodexModelItem = serde_json::from_str(
            r#"{
            "slug": "gpt-5.6-sol",
            "visibility": "list",
            "supported_reasoning_levels": [{"effort": "future-effort"}],
            "multi_agent_version": "v2"
        }"#,
        )
        .expect("parse live Sol row");
        let mut model = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, &item.slug).unwrap();
        model.provider_kind = CatalogProviderKind::OpenAiCodex;
        model.source = CatalogSource::Live;
        model.reasoning = codex_reasoning_support(&item);

        let error = plan_codex_execution(
            "openai-codex/gpt-5.6-sol",
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            Some(&model),
        )
        .expect_err("an explicit unknown live effort list must fail closed");
        assert_eq!(error.code(), CodexPlanErrorCode::UnsupportedReasoningLevel);
    }

    // ── Static capability table ───────────────────────────────────────────────

    #[test]
    fn static_astra_has_ultra_v2_and_default_medium() {
        let cap = codex_static_capability("gpt-6-astra").expect("astra");
        match cap {
            ReasoningSupport::CodexNamed {
                supported,
                default_level,
                multi_agent_version,
                ..
            } => {
                assert_eq!(
                    supported,
                    vec![
                        ReasoningLevel::Low,
                        ReasoningLevel::Medium,
                        ReasoningLevel::High,
                        ReasoningLevel::XHigh,
                        ReasoningLevel::Max,
                        ReasoningLevel::Ultra,
                    ],
                    "astra ladder matches the live catalog exactly"
                );
                assert_eq!(
                    default_level,
                    Some(ReasoningLevel::Medium),
                    "astra default is Medium (unlike Sol's Low)"
                );
                assert_eq!(
                    multi_agent_version,
                    Some(CodexMultiAgentVersion::V2),
                    "astra advertises multi-agent v2 so Ultra is authorizable offline"
                );
            }
            _ => panic!("expected CodexNamed"),
        }
    }

    #[test]
    fn static_astra_matches_fixture_row_exactly() {
        // Guard against the static seed drifting from the live/fixture row.
        let live = parse_codex_catalog_models(FIXTURE).expect("parse fixture");
        let live_astra = live.iter().find(|m| m.id == "gpt-6-astra").unwrap();
        let static_astra = codex_static_catalog_models()
            .into_iter()
            .find(|m| m.id == "gpt-6-astra")
            .unwrap();
        assert_eq!(static_astra.label, live_astra.label);
        assert_eq!(static_astra.reasoning, live_astra.reasoning);
        assert_eq!(
            static_astra.codex_supported_levels(),
            live_astra.codex_supported_levels()
        );
        assert_eq!(
            static_astra.codex_multi_agent_version(),
            live_astra.codex_multi_agent_version()
        );
        assert_eq!(static_astra.source, CatalogSource::StaticFallback);
        assert_eq!(live_astra.source, CatalogSource::Live);
    }

    #[test]
    fn static_sol_has_ultra_and_default_low() {
        let cap = codex_static_capability("gpt-5.6-sol").expect("sol");
        match cap {
            ReasoningSupport::CodexNamed {
                supported,
                default_level,
                ..
            } => {
                assert!(
                    supported.contains(&ReasoningLevel::Ultra),
                    "sol needs ultra"
                );
                assert!(supported.contains(&ReasoningLevel::Max), "sol needs max");
                assert_eq!(
                    default_level,
                    Some(ReasoningLevel::Low),
                    "sol default is Low"
                );
            }
            _ => panic!("expected CodexNamed"),
        }
    }

    #[test]
    fn static_terra_has_ultra_and_default_medium() {
        let cap = codex_static_capability("gpt-5.6-terra").expect("terra");
        match cap {
            ReasoningSupport::CodexNamed {
                supported,
                default_level,
                ..
            } => {
                assert!(
                    supported.contains(&ReasoningLevel::Ultra),
                    "terra needs ultra"
                );
                assert!(supported.contains(&ReasoningLevel::Max), "terra needs max");
                assert_eq!(
                    default_level,
                    Some(ReasoningLevel::Medium),
                    "terra default is Medium"
                );
            }
            _ => panic!("expected CodexNamed"),
        }
    }

    #[test]
    fn static_luna_has_max_not_ultra_and_default_medium() {
        let cap = codex_static_capability("gpt-5.6-luna").unwrap();
        match cap {
            ReasoningSupport::CodexNamed {
                supported,
                default_level,
                ..
            } => {
                assert!(supported.contains(&ReasoningLevel::Max));
                assert!(!supported.contains(&ReasoningLevel::Ultra));
                assert_eq!(
                    default_level,
                    Some(ReasoningLevel::Medium),
                    "luna default is Medium"
                );
            }
            _ => panic!(),
        }
    }

    #[test]
    fn static_gpt55_family_has_xhigh_not_max_ultra_default_medium() {
        for id in ["gpt-5.5", "gpt-5.4", "gpt-5.4-mini"] {
            let cap = codex_static_capability(id).expect(id);
            match cap {
                ReasoningSupport::CodexNamed {
                    supported,
                    default_level,
                    ..
                } => {
                    assert!(
                        supported.contains(&ReasoningLevel::XHigh),
                        "{id} needs xhigh"
                    );
                    assert!(
                        !supported.contains(&ReasoningLevel::Max),
                        "{id} must NOT have max"
                    );
                    assert!(
                        !supported.contains(&ReasoningLevel::Ultra),
                        "{id} must NOT have ultra"
                    );
                    assert_eq!(
                        default_level,
                        Some(ReasoningLevel::Medium),
                        "{id} default is Medium"
                    );
                }
                _ => panic!(),
            }
        }
    }

    #[test]
    fn static_spark_default_high() {
        let cap = codex_static_capability("gpt-5.3-codex-spark").unwrap();
        match cap {
            ReasoningSupport::CodexNamed {
                supported,
                default_level,
                ..
            } => {
                assert!(supported.contains(&ReasoningLevel::XHigh));
                assert!(!supported.contains(&ReasoningLevel::Max));
                assert!(!supported.contains(&ReasoningLevel::Ultra));
                assert_eq!(
                    default_level,
                    Some(ReasoningLevel::High),
                    "spark default is High"
                );
            }
            _ => panic!(),
        }
    }

    #[test]
    fn static_unknown_model_returns_none() {
        assert!(codex_static_capability("gpt-future-unknown").is_none());
        // Internal/hidden models are also not in the table.
        assert!(codex_static_capability("codex-auto-review").is_none());
    }

    // ── validate_codex_level ──────────────────────────────────────────────────

    #[test]
    fn validate_astra_full_ladder_ok() {
        for level in [
            ReasoningLevel::Low,
            ReasoningLevel::Medium,
            ReasoningLevel::High,
            ReasoningLevel::XHigh,
            ReasoningLevel::Max,
            ReasoningLevel::Ultra,
        ] {
            assert!(
                validate_codex_level("gpt-6-astra", level, None).is_ok(),
                "astra must accept {level}"
            );
        }
    }

    #[test]
    fn execution_plan_astra_ultra_is_proactive_foreground_xhigh_wire() {
        let plan = plan_codex_execution(
            "openai-codex/gpt-6-astra",
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            None,
        )
        .expect("astra ultra plan");
        assert_eq!(plan.mode, CodexExecutionMode::Ultra);
        assert_eq!(plan.wire_effort, Some(CodexWireEffort::XHigh));
        assert_eq!(plan.multi_agent_version, Some(CodexMultiAgentVersion::V2));
        assert_eq!(plan.multi_agent_mode, Some(CodexMultiAgentMode::Proactive));
        assert!(plan.automatic_delegation());
    }

    #[test]
    fn static_gpt_6_1_sol_plans_max_offline_and_ultra_as_xhigh() {
        // Offline / pre-catalog sessions must still authorize the bridge's
        // `thinking = max` for gpt-6.1-sol (live row: default low, full ladder,
        // multi-agent v2, multi_agent_reasoning_effort xhigh).
        let max = plan_codex_execution(
            "openai-codex/gpt-6.1-sol",
            ReasoningLevel::Max,
            CodexRequestRole::Foreground,
            None,
        )
        .expect("gpt-6.1-sol max plan");
        assert_eq!(max.mode, CodexExecutionMode::Max);
        assert_eq!(max.wire_effort, Some(CodexWireEffort::Max));
        assert!(!max.automatic_delegation());

        let ultra = plan_codex_execution(
            "openai-codex/gpt-6.1-sol",
            ReasoningLevel::Ultra,
            CodexRequestRole::Foreground,
            None,
        )
        .expect("gpt-6.1-sol ultra plan");
        assert_eq!(ultra.wire_effort, Some(CodexWireEffort::XHigh));
        assert_eq!(ultra.multi_agent_version, Some(CodexMultiAgentVersion::V2));

        let models = codex_static_catalog_models();
        let row = models
            .iter()
            .find(|m| m.id == "gpt-6.1-sol")
            .expect("static gpt-6.1-sol row");
        assert!(row.input_modalities.contains(&Modality::Image));
    }

    #[test]
    fn validate_sol_ultra_ok() {
        assert!(validate_codex_level("gpt-5.6-sol", ReasoningLevel::Ultra, None).is_ok());
    }

    #[test]
    fn validate_sol_client_omission_modes_ok() {
        assert!(validate_codex_level("gpt-5.6-sol", ReasoningLevel::Off, None).is_ok());
        assert!(validate_codex_level("gpt-5.6-sol", ReasoningLevel::Adaptive, None).is_ok());
    }

    #[test]
    fn validate_luna_ultra_rejected() {
        let err = validate_codex_level("gpt-5.6-luna", ReasoningLevel::Ultra, None).unwrap_err();
        assert!(err.contains("ultra"), "error must name the rejected level");
        assert!(err.contains("gpt-5.6-luna"));
    }

    #[test]
    fn validate_gpt55_max_rejected() {
        assert!(validate_codex_level("gpt-5.5", ReasoningLevel::Max, None).is_err());
        assert!(validate_codex_level("gpt-5.5", ReasoningLevel::Ultra, None).is_err());
    }

    #[test]
    fn validate_unknown_model_rejected() {
        let err = validate_codex_level("gpt-future-x", ReasoningLevel::Max, None).unwrap_err();
        assert!(err.contains("no capability metadata"));
    }

    #[test]
    fn validate_live_catalog_overrides_static() {
        // Build a live catalog model that supports ONLY low+medium (fewer than static).
        let mut live = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, "gpt-5.6-sol").unwrap();
        live.provider_kind = CatalogProviderKind::OpenAiCodex;
        live.reasoning = ReasoningSupport::CodexNamed {
            multi_agent_reasoning_effort: None,
            supported: vec![ReasoningLevel::Low, ReasoningLevel::Medium],
            default_level: Some(ReasoningLevel::Low),
            multi_agent_version: None,
        };
        // Ultra is in the static table but the live model says otherwise.
        let err =
            validate_codex_level("gpt-5.6-sol", ReasoningLevel::Ultra, Some(&live)).unwrap_err();
        assert!(err.contains("ultra"));
        // Low is accepted.
        assert!(validate_codex_level("gpt-5.6-sol", ReasoningLevel::Low, Some(&live)).is_ok());
    }

    #[test]
    fn validate_live_ultra_requires_v2_even_when_listed() {
        let mut live = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, "gpt-ultra-no-v2").unwrap();
        live.provider_kind = CatalogProviderKind::OpenAiCodex;
        live.source = CatalogSource::Live;
        live.reasoning = ReasoningSupport::CodexNamed {
            multi_agent_reasoning_effort: None,
            supported: vec![ReasoningLevel::Max, ReasoningLevel::Ultra],
            default_level: Some(ReasoningLevel::Max),
            multi_agent_version: None,
        };

        assert!(validate_codex_level("gpt-ultra-no-v2", ReasoningLevel::Max, Some(&live)).is_ok());
        let err = validate_codex_level("gpt-ultra-no-v2", ReasoningLevel::Ultra, Some(&live))
            .expect_err("Ultra must require exact v2 capability");
        assert!(err.contains("multi-agent v2"), "{err}");
    }

    /// Verify that `validate_codex_level(..., None)` consults the process-local
    /// capability cache (gap 1): a narrower live entry must override the static
    /// table even when no explicit catalog_model argument is supplied.
    #[test]
    fn validate_cache_narrows_sol_rejects_ultra_without_catalog_arg() {
        // Use a unique model slug to avoid cross-test pollution from the shared cache.
        let unique_id = "gpt-5.6-sol-cache-test-ultra";
        let qualified = format!("openai-codex/{unique_id}");

        // Insert a live cache entry that supports only Low+Medium (no Ultra).
        let mut live = CatalogModel::new(PROVIDER_KEY, PROVIDER_NAME, unique_id).unwrap();
        live.provider_kind = CatalogProviderKind::OpenAiCodex;
        live.source = CatalogSource::Live;
        live.reasoning = ReasoningSupport::CodexNamed {
            multi_agent_reasoning_effort: None,
            supported: vec![ReasoningLevel::Low, ReasoningLevel::Medium],
            default_level: Some(ReasoningLevel::Low),
            multi_agent_version: None,
        };
        super::super::capability_cache::insert(live);

        // Confirm it's in the cache.
        let cached = super::super::capability_cache::get(&qualified)
            .expect("model must be in cache after insert");
        assert!(matches!(
            cached.reasoning,
            ReasoningSupport::CodexNamed { .. }
        ));

        // validate_codex_level with catalog_model=None must use the cache and
        // reject Ultra (which the static sol table would have allowed).
        let err = validate_codex_level(unique_id, ReasoningLevel::Ultra, None)
            .expect_err("cache should narrow Ultra rejection");
        assert!(
            err.contains("ultra"),
            "error must name the rejected level; got: {err}"
        );

        // Low is still accepted via the cache.
        assert!(
            validate_codex_level(unique_id, ReasoningLevel::Low, None).is_ok(),
            "Low must still pass via cache"
        );
    }

    // ── Existing catalog tests ────────────────────────────────────────────────

    #[test]
    fn models_path_includes_client_version_query() {
        assert_eq!(
            codex_models_path("0.153.3"),
            "/codex/models?client_version=0.153.3"
        );
        assert_eq!(
            codex_models_url("0.153.3"),
            "https://chatgpt.com/backend-api/codex/models?client_version=0.153.3"
        );
    }

    #[test]
    fn models_path_empty_version_falls_back_to_pinned_protocol_version() {
        // Never the crate version: the backend returns an empty catalog for
        // unknown client versions, which would silently hide every model.
        assert_eq!(
            codex_models_path(""),
            format!("/codex/models?client_version={CODEX_CLIENT_VERSION}")
        );
        assert_eq!(codex_models_path("   "), codex_models_path(""));
    }

    #[test]
    fn models_path_targets_codex_catalog_not_chatgpt_web_picker() {
        // `/models` is the ChatGPT web picker (different schema, `-wm` slugs,
        // no `visibility`); the Codex catalog lives under `/codex/models`.
        assert_eq!(MODELS_PATH, "/codex/models");
        assert!(codex_models_path("0.153.3").starts_with("/codex/models?"));
    }

    #[test]
    fn selectable_rules_match_codex_picker() {
        assert!(codex_model_is_selectable(Some("list"), Some(true)));
        assert!(codex_model_is_selectable(Some("list"), Some(false)));
        assert!(codex_model_is_selectable(None, Some(true)));
        assert!(codex_model_is_selectable(Some("list"), None));
        assert!(!codex_model_is_selectable(Some("hide"), Some(true)));
        assert!(!codex_model_is_selectable(Some("internal"), Some(false)));
        assert!(!codex_model_is_selectable(Some("hidden"), Some(true)));
    }

    /// GPT-6.2 rows copy their predecessor's ladder (Sol: gpt-6.1-sol,
    /// Astra: gpt-6-astra), carry the exact 1,050,000 window, and never plan
    /// `none`: Off is sent as `low`. Predecessors are unchanged.
    #[test]
    fn gpt_6_2_rows_copy_their_predecessors_with_exact_window_and_low_floor() {
        let models = codex_static_catalog_models();
        for (id, pred) in [
            ("gpt-6.2-sol", "gpt-6.1-sol"),
            ("gpt-6.2-astra", "gpt-6-astra"),
        ] {
            let row = models.iter().find(|m| m.id == id).expect(id);
            let prev = models.iter().find(|m| m.id == pred).expect(pred);
            assert_eq!(row.reasoning, prev.reasoning, "{id}");
            assert_eq!(row.input_modalities, prev.input_modalities, "{id}");
            assert_eq!(
                row.input_modalities,
                vec![Modality::Text, Modality::Image],
                "{id}"
            );
            assert_eq!(row.context_tokens, Some(1_050_000), "{id}");
            assert_eq!(prev.context_tokens, None, "{pred}");
            assert_eq!(row.runtime_id(), format!("openai-codex/{id}"));
            assert!(
                validate_codex_level(id, ReasoningLevel::Ultra, None).is_ok(),
                "{id}"
            );
            let qualified = format!("openai-codex/{id}");
            let off = plan_codex_execution(
                &qualified,
                ReasoningLevel::Off,
                CodexRequestRole::Foreground,
                None,
            )
            .expect("off plan");
            assert_eq!(
                off.wire_effort,
                Some(CodexWireEffort::Low),
                "{id}: none -> low"
            );
            assert!(is_gpt_6_2_model(id) && is_gpt_6_2_model(&qualified));
        }
        // Predecessors keep Off omitted, as before.
        for pred in ["openai-codex/gpt-6.1-sol", "openai-codex/gpt-6-astra"] {
            let off = plan_codex_execution(
                pred,
                ReasoningLevel::Off,
                CodexRequestRole::Foreground,
                None,
            )
            .expect("predecessor off plan");
            assert_eq!(off.wire_effort, None, "{pred}");
        }
        for other in [
            "gpt-6.2-astra-preview",
            "other/gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6-astra",
        ] {
            assert!(!is_gpt_6_2_model(other), "{other}");
        }
    }

    /// Codex 0.177.3 catalog shape: GPT-6.3-Astra lists a `persistent` level,
    /// which is dropped (never coerced), and the new keys (max_context_window,
    /// service_tiers, additional_speed_tiers) are ignored. Hidden rows stay
    /// out, and the older fixture still parses.
    #[test]
    fn codex_0177_fixture_drops_persistent_and_keeps_known_levels() {
        use ReasoningLevel::*;
        let models = parse_codex_catalog_models(FIXTURE_0177).expect("0.177 fixture");
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["gpt-6.3-astra", "gpt-6.2-astra"]);
        let astra = &models[0];
        assert_eq!(astra.label.as_deref(), Some("GPT-6.3-Astra"));
        assert_eq!(astra.context_tokens, Some(272_000));
        assert_eq!(
            astra.reasoning,
            ReasoningSupport::CodexNamed {
                supported: vec![Low, Medium, High, XHigh, Max, Ultra],
                multi_agent_reasoning_effort: Some(XHigh),
                default_level: Some(Low),
                multi_agent_version: Some(CodexMultiAgentVersion::V2),
            }
        );
        assert_eq!(
            astra.input_modalities,
            vec![Modality::Text, Modality::Image, Modality::Audio]
        );
        assert_eq!(astra.source, CatalogSource::Live);
        assert!(!parse_codex_catalog_models(FIXTURE).unwrap().is_empty());
    }

    /// The static GPT-6.3-Astra row is the bundled 0.177.3 row without
    /// `persistent` and audio input: same label, levels, default, multi-agent
    /// version and effort, and context window. It is listed first (bundled
    /// priority 1), takes the GPT-6.2 request shape (Off as low) and is not
    /// a GPT-6.2 model (no 1,050,000 window).
    #[test]
    fn static_gpt_6_3_astra_matches_codex_0177_row() {
        let live = parse_codex_catalog_models(FIXTURE_0177).expect("0.177 fixture");
        let live = live.iter().find(|m| m.id == "gpt-6.3-astra").expect("live");
        let models = codex_static_catalog_models();
        let row = models
            .iter()
            .find(|m| m.id == "gpt-6.3-astra")
            .expect("static gpt-6.3-astra");
        assert_eq!(models[0].id, "gpt-6.3-astra");
        assert_eq!(row.label, live.label);
        assert_eq!(row.reasoning, live.reasoning);
        assert_eq!(row.context_tokens, Some(272_000));
        assert_eq!(row.context_tokens, live.context_tokens);
        assert_eq!(row.input_modalities, vec![Modality::Text, Modality::Image]);
        assert_eq!(row.source, CatalogSource::StaticFallback);
        assert_eq!(row.runtime_id(), "openai-codex/gpt-6.3-astra");
        let qualified = "openai-codex/gpt-6.3-astra";
        let plan = |level| {
            plan_codex_execution(qualified, level, CodexRequestRole::Foreground, None)
                .expect("gpt-6.3-astra plan")
        };
        assert_eq!(plan(ReasoningLevel::Off).wire_effort, Some(CodexWireEffort::Low));
        let ultra = plan(ReasoningLevel::Ultra);
        assert_eq!(ultra.wire_effort, Some(CodexWireEffort::XHigh));
        assert_eq!(ultra.multi_agent_mode, Some(CodexMultiAgentMode::Proactive));
        assert!(validate_codex_level("gpt-6.3-astra", ReasoningLevel::Ultra, None).is_ok());
        assert!(codex_effort_floor_is_low(qualified));
        assert!(codex_effort_floor_is_low("gpt-6.3-astra"));
        assert!(!is_gpt_6_2_model("gpt-6.3-astra"));
        assert!(!is_gpt_6_2_model(qualified));
        for other in ["gpt-6.3-astra-preview", "other/gpt-6.3-astra", "gpt-6.3-sol"] {
            assert!(!codex_effort_floor_is_low(other), "{other}");
        }
    }

    #[test]
    fn static_catalog_is_current_safe_chatgpt_oauth_set() {
        let models = codex_static_catalog_models();
        let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "gpt-6.3-astra",
                "gpt-6.2-sol",
                "gpt-6.2-astra",
                "gpt-6.1-sol",
                "gpt-6-astra",
                "gpt-6-luna",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-5.6-luna",
                "gpt-5.5",
                "gpt-5.4",
                "gpt-5.4-mini",
                "gpt-5.3-codex-spark",
            ]
        );
        // ChatGPT-web-only / API-only slugs never appear in the Codex picker.
        for api_only in [
            "gpt-6-astra-wm",
            "gpt-6-pro",
            "gpt-5.6-sol-wm",
            "gpt-5.6-pro",
            "gpt-5.5-pro",
        ] {
            assert!(!ids.contains(&api_only));
        }
        assert!(models
            .iter()
            .all(|m| m.source == CatalogSource::StaticFallback));
        assert!(models
            .iter()
            .all(|m| m.runtime_id().starts_with("openai-codex/")));
    }

    #[test]
    fn static_catalog_has_codex_named_reasoning() {
        let models = codex_static_catalog_models();
        for m in &models {
            assert!(
                matches!(m.reasoning, ReasoningSupport::CodexNamed { .. }),
                "static model {} must have CodexNamed reasoning",
                m.id
            );
        }
    }

    #[test]
    fn invalid_json_returns_error() {
        assert!(parse_codex_catalog_models("{not json}").is_err());
    }

    #[test]
    fn missing_models_key_returns_error() {
        assert!(parse_codex_catalog_models(r#"{"data":[]}"#).is_err());
    }
}

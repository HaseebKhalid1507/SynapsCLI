//! Typed OAuth provider identity, descriptors, registry validation, and dispatch.
//!
//! This registry is deliberately about authentication policy, not runtime wire
//! routing. CLI aliases are normalized before a value enters this module.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    str::FromStr,
};

use reqwest::Client;

use super::OAuthCredentials;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OAuthProviderId {
    Anthropic,
    OpenAiCodex,
    Xai,
    GitHubCopilot,
    KimiCode,
    Muse,
}

impl OAuthProviderId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAiCodex => "openai-codex",
            Self::Xai => "xai-auth",
            Self::GitHubCopilot => "github-copilot",
            Self::KimiCode => "kimi-code",
            Self::Muse => "muse",
        }
    }
}

impl fmt::Display for OAuthProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OAuthProviderId {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "anthropic" => Ok(Self::Anthropic),
            "openai-codex" => Ok(Self::OpenAiCodex),
            "xai-auth" => Ok(Self::Xai),
            "github-copilot" => Ok(Self::GitHubCopilot),
            "kimi-code" => Ok(Self::KimiCode),
            "muse" => Ok(Self::Muse),
            _ => Err(format!("unknown canonical OAuth provider id: {value}")),
        }
    }
}

impl TryFrom<&str> for OAuthProviderId {
    type Error = String;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<String> for OAuthProviderId {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<&String> for OAuthProviderId {
    type Error = String;
    fn try_from(value: &String) -> Result<Self, Self::Error> {
        value.as_str().parse()
    }
}

/// How a runtime may obtain a usable credential from the broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerCredentialStrategy {
    /// Broker may vend only an access token and its expiry. Refresh credentials
    /// remain broker-owned.
    OAuthAccessToken,
    /// Requests are executed/signed at the broker; no raw static key is vended.
    ProxyOrSign,
    /// Temporary local-only compatibility. Implementations MUST reject remote
    /// callers and audit use. No provider currently opts into this mode.
    SameHostStaticKeyCompatibility,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderBehavior {
    Anthropic,
    OpenAiCodex,
    Xai,
    GitHubCopilot,
    KimiCode,
    Muse,
}

#[derive(Debug, Clone, Copy)]
pub struct OAuthProviderDescriptor {
    pub id: OAuthProviderId,
    pub display_name: &'static str,
    pub description: &'static str,
    pub recommended: bool,
    pub broker_strategy: BrokerCredentialStrategy,
    pub behavior: ProviderBehavior,
}

#[derive(Debug, Clone, Copy)]
pub struct ProviderReference {
    pub name: &'static str,
    pub oauth_provider: OAuthProviderId,
}

#[derive(Debug)]
pub struct OAuthProviderRegistry {
    descriptors: HashMap<OAuthProviderId, OAuthProviderDescriptor>,
}

impl OAuthProviderRegistry {
    pub fn validate(
        descriptors: impl IntoIterator<Item = OAuthProviderDescriptor>,
        references: impl IntoIterator<Item = ProviderReference>,
    ) -> Result<Self, String> {
        let mut map = HashMap::new();
        let mut behavior = HashSet::new();
        for descriptor in descriptors {
            if map.insert(descriptor.id, descriptor).is_some() {
                return Err(format!("duplicate OAuth provider id: {}", descriptor.id));
            }
            if !behavior.insert(descriptor.behavior) {
                return Err(format!(
                    "duplicate OAuth provider behavior: {:?}",
                    descriptor.behavior
                ));
            }
        }
        for reference in references {
            if !map.contains_key(&reference.oauth_provider) {
                return Err(format!(
                    "{} references missing OAuth provider {}",
                    reference.name, reference.oauth_provider
                ));
            }
        }
        Ok(Self { descriptors: map })
    }

    pub fn get(&self, id: OAuthProviderId) -> Option<&OAuthProviderDescriptor> {
        self.descriptors.get(&id)
    }
    pub fn iter(&self) -> impl Iterator<Item = &OAuthProviderDescriptor> {
        self.descriptors.values()
    }
}

pub fn registry() -> OAuthProviderRegistry {
    OAuthProviderRegistry::validate(DESCRIPTORS, []).expect("built-in OAuth registry must be valid")
}

pub const DESCRIPTORS: [OAuthProviderDescriptor; 6] = [
    OAuthProviderDescriptor {
        id: OAuthProviderId::Anthropic,
        display_name: "Claude",
        description: "Claude account OAuth",
        recommended: true,
        broker_strategy: BrokerCredentialStrategy::OAuthAccessToken,
        behavior: ProviderBehavior::Anthropic,
    },
    OAuthProviderDescriptor {
        id: OAuthProviderId::OpenAiCodex,
        display_name: "OpenAI Codex",
        description: "ChatGPT Plus/Pro OAuth",
        recommended: false,
        broker_strategy: BrokerCredentialStrategy::OAuthAccessToken,
        behavior: ProviderBehavior::OpenAiCodex,
    },
    OAuthProviderDescriptor {
        id: OAuthProviderId::Xai,
        display_name: "xAI (Grok)",
        description: "xAI account OAuth",
        recommended: false,
        broker_strategy: BrokerCredentialStrategy::OAuthAccessToken,
        behavior: ProviderBehavior::Xai,
    },
    OAuthProviderDescriptor {
        id: OAuthProviderId::GitHubCopilot,
        display_name: "GitHub Copilot",
        description: "GitHub Copilot device OAuth (experimental)",
        recommended: false,
        // Vends only the short-lived Copilot session token via AccessToken.
        // Long-lived GitHub user token remains in refresh, broker-owned.
        broker_strategy: BrokerCredentialStrategy::OAuthAccessToken,
        behavior: ProviderBehavior::GitHubCopilot,
    },
    OAuthProviderDescriptor {
        id: OAuthProviderId::KimiCode,
        display_name: "Kimi Code",
        description: "Kimi account device OAuth for Kimi Code (experimental)",
        recommended: false,
        // Access tokens are ~15-minute JWTs; the rotating refresh token stays
        // broker-owned and is never vended.
        broker_strategy: BrokerCredentialStrategy::OAuthAccessToken,
        behavior: ProviderBehavior::KimiCode,
    },
    OAuthProviderDescriptor {
        id: OAuthProviderId::Muse,
        display_name: "Meta Muse",
        description: "Meta account device OAuth for Muse Code (experimental)",
        recommended: false,
        // The stored "access token" is the minted Model API key; the Meta
        // OAuth access token that re-mints it stays broker-owned. The remote
        // broker's `/token` refuses Muse explicitly (#216 I2): it is used
        // only through `/proxy`.
        broker_strategy: BrokerCredentialStrategy::OAuthAccessToken,
        behavior: ProviderBehavior::Muse,
    },
];

/// The plain refusal for the removed Gemini Code Assist sign-in.
/// Names the Google AI Studio API-key route; there is no fallback to any
/// other login.
pub const REMOVED_GEMINI_CODE_ASSIST_REFUSAL: &str =
    "Gemini Code Assist sign-in was removed from synaps. For Gemini models use a Google AI \
     Studio API key: run `synaps login --provider google` and paste the key at the prompt \
     (or pipe it on stdin), then pick a `google/...` model.";

/// The provider names the removed Gemini Code Assist sign-in answered to.
/// `google` (AI Studio, API key) is NOT one of them.
const REMOVED_GEMINI_CODE_ASSIST_NAMES: [&str; 4] =
    ["google-gemini", "gemini", "gemini-cli", "gemini-code-assist"];

/// `Some(refusal)` when `value` names the removed Gemini Code Assist
/// sign-in (any case); `None` otherwise. Callers refuse and stop: they never
/// fall back to another login.
pub fn removed_provider_refusal(value: &str) -> Option<&'static str> {
    let lower = value.trim().to_ascii_lowercase();
    REMOVED_GEMINI_CODE_ASSIST_NAMES
        .contains(&lower.as_str())
        .then_some(REMOVED_GEMINI_CODE_ASSIST_REFUSAL)
}

/// CLI-only normalization. Internal callers must carry the canonical typed ID.
pub fn parse_cli_provider(value: &str) -> Result<OAuthProviderId, String> {
    if let Some(refusal) = removed_provider_refusal(value) {
        return Err(refusal.to_string());
    }
    match value.to_ascii_lowercase().as_str() {
        "claude" | "anthropic" => Ok(OAuthProviderId::Anthropic),
        "openai-codex" => Ok(OAuthProviderId::OpenAiCodex),
        "xai-auth" => Ok(OAuthProviderId::Xai),
        // Aliases normalize only at CLI parsing; storage key remains github-copilot.
        "github-copilot" | "copilot" | "gh-copilot" => Ok(OAuthProviderId::GitHubCopilot),
        // `google` is NOT accepted here: the static provider key "google"
        // (Google AI Studio, API-key) owns that CLI token.
        // CLI aliases only; canonical storage key is "kimi-code".
        // `kimi` is NOT accepted here: the static provider key "kimi"
        // (Moonshot platform, API-key) already claims that CLI token and we
        // must not silently redirect it to the Kimi Code OAuth flow.
        "kimi-code" | "kimicode" | "kimi-cli" => Ok(OAuthProviderId::KimiCode),
        // CLI aliases only; canonical storage key is "muse".
        "muse" | "muse-code" | "meta" | "meta-ai" | "meta-muse" => Ok(OAuthProviderId::Muse),
        _ => Err(format!("unknown OAuth provider: {value}")),
    }
}

/// Interactive login into the provider's default slot.
pub async fn login(id: OAuthProviderId) -> Result<OAuthCredentials, String> {
    login_into(&super::account::CredentialRef::default_for(id)).await
}

/// Interactive login persisting ONLY into the addressed slot. A login into a
/// named account never touches the default slot (or any other).
pub async fn login_into(
    cred: &super::account::CredentialRef,
) -> Result<OAuthCredentials, String> {
    login_with_persist(cred.provider, Some(&cred.storage_key())).await
}

/// Interactive login that returns the credential WITHOUT persisting it, so
/// the caller can run pre-persistence checks (duplicate identity) and then
/// store it with `save_credential`.
pub async fn login_unsaved(id: OAuthProviderId) -> Result<OAuthCredentials, String> {
    login_with_persist(id, None).await
}

async fn login_with_persist(
    id: OAuthProviderId,
    persist_key: Option<&str>,
) -> Result<OAuthCredentials, String> {
    match registry()
        .get(id)
        .expect("typed built-in provider")
        .behavior
    {
        ProviderBehavior::Anthropic => super::providers::anthropic::login_into(persist_key).await,
        ProviderBehavior::OpenAiCodex => {
            super::providers::openai_codex::login_into(persist_key).await
        }
        ProviderBehavior::Xai => super::providers::xai::login_into(persist_key).await,
        ProviderBehavior::GitHubCopilot => {
            super::providers::github_copilot::login_into(persist_key).await
        }
        ProviderBehavior::KimiCode => super::providers::kimi_code::login_into(persist_key).await,
        ProviderBehavior::Muse => super::providers::muse::login_into(persist_key).await,
    }
}

/// Overrides for the endpoints a refresh talks to. Empty in production;
/// tests point the Muse key mint and the Anthropic token endpoint at
/// loopback fakes so a broker-level test can never reach the real ones.
#[derive(Debug, Clone, Default)]
pub struct RefreshEndpoints {
    muse_mint_url: Option<String>,
    anthropic_token_url: Option<String>,
    openai_codex_token_url: Option<String>,
}

impl RefreshEndpoints {
    /// Loopback `http://127.0.0.1` / `localhost` mint URL only; anything
    /// else is refused at mint time.
    #[doc(hidden)]
    pub fn with_muse_mint_url_for_tests(mut self, url: impl Into<String>) -> Self {
        self.muse_mint_url = Some(url.into());
        self
    }

    /// Loopback Anthropic token endpoint only; anything else is refused at
    /// refresh time (never a fallback to the real endpoint).
    #[doc(hidden)]
    pub fn with_anthropic_token_url_for_tests(mut self, url: impl Into<String>) -> Self {
        self.anthropic_token_url = Some(url.into());
        self
    }

    /// Loopback Codex token endpoint only, refused like the Anthropic one.
    #[doc(hidden)]
    pub fn with_openai_codex_token_url_for_tests(mut self, url: impl Into<String>) -> Self {
        self.openai_codex_token_url = Some(url.into());
        self
    }
}

/// [`refresh`] through `endpoints`.
pub async fn refresh_via(
    client: &Client,
    id: OAuthProviderId,
    refresh: &str,
    endpoints: &RefreshEndpoints,
) -> Result<OAuthCredentials, super::token::RefreshFailure> {
    if let (Some(url), OAuthProviderId::OpenAiCodex) = (&endpoints.openai_codex_token_url, id) {
        if !super::usage::is_loopback_url(url) {
            return Err(super::token::RefreshFailure::other(
                "test token endpoint must be a loopback URL",
            ));
        }
        return super::openai_codex::refresh_token_at(client, url, refresh).await;
    }
    match (&endpoints.muse_mint_url, &endpoints.anthropic_token_url, id) {
        (Some(url), _, OAuthProviderId::Muse) => {
            super::muse::refresh_token_via_test_mint(url, refresh).await
        }
        (_, Some(url), OAuthProviderId::Anthropic) => {
            if !super::usage::is_loopback_url(url) {
                return Err(super::token::RefreshFailure::other(
                    "test token endpoint must be a loopback URL",
                ));
            }
            super::token::refresh_token_at(client, url, refresh).await
        }
        _ => self::refresh(client, id, refresh).await,
    }
}

pub async fn refresh(
    client: &Client,
    id: OAuthProviderId,
    refresh: &str,
) -> Result<OAuthCredentials, super::token::RefreshFailure> {
    match registry()
        .get(id)
        .expect("typed built-in provider")
        .behavior
    {
        ProviderBehavior::Anthropic => super::providers::anthropic::refresh(client, refresh).await,
        ProviderBehavior::OpenAiCodex => {
            super::providers::openai_codex::refresh(client, refresh).await
        }
        ProviderBehavior::Xai => super::providers::xai::refresh(client, refresh).await,
        ProviderBehavior::GitHubCopilot => {
            super::providers::github_copilot::refresh(client, refresh).await
        }
        ProviderBehavior::KimiCode => super::providers::kimi_code::refresh(client, refresh).await,
        ProviderBehavior::Muse => super::providers::muse::refresh(client, refresh).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicates_and_missing_references() {
        assert!(
            OAuthProviderRegistry::validate([DESCRIPTORS[0], DESCRIPTORS[0]], [])
                .unwrap_err()
                .contains("duplicate")
        );
        assert!(OAuthProviderRegistry::validate(
            [DESCRIPTORS[0]],
            [ProviderReference {
                name: "codex-model",
                oauth_provider: OAuthProviderId::OpenAiCodex
            }]
        )
        .unwrap_err()
        .contains("missing"));
    }

    #[test]
    fn every_descriptor_has_explicit_safe_strategy() {
        for provider in registry().iter() {
            assert_ne!(
                provider.broker_strategy,
                BrokerCredentialStrategy::SameHostStaticKeyCompatibility
            );
        }
    }

    #[test]
    fn claude_is_only_a_cli_alias() {
        assert_eq!(
            parse_cli_provider("ClAuDe").unwrap(),
            OAuthProviderId::Anthropic
        );
        assert!(OAuthProviderId::from_str("claude").is_err());
    }

    /// Every name the removed Gemini Code Assist sign-in answered
    /// to is refused with the plain AI Studio message, in any case, and
    /// resolves to no OAuth provider (no fallback to another login). The
    /// AI Studio key `google` is not refused here and is no OAuth alias.
    #[test]
    fn removed_gemini_code_assist_names_are_refused_with_the_ai_studio_route() {
        for name in [
            "google-gemini",
            "gemini",
            "gemini-cli",
            "gemini-code-assist",
            "Gemini",
            "GEMINI-CLI",
            " Google-Gemini ",
        ] {
            assert_eq!(
                removed_provider_refusal(name),
                Some(REMOVED_GEMINI_CODE_ASSIST_REFUSAL),
                "{name}"
            );
            assert_eq!(
                parse_cli_provider(name).unwrap_err(),
                REMOVED_GEMINI_CODE_ASSIST_REFUSAL,
                "{name}"
            );
            assert!(OAuthProviderId::from_str(name.trim()).is_err(), "{name}");
        }
        assert!(REMOVED_GEMINI_CODE_ASSIST_REFUSAL.contains("synaps login --provider google"));
        assert!(REMOVED_GEMINI_CODE_ASSIST_REFUSAL.contains("AI Studio API key"));
        // `google` stays the AI Studio key's: not refused, not an OAuth alias.
        assert_eq!(removed_provider_refusal("google"), None);
        assert!(parse_cli_provider("google").is_err());
        assert_ne!(
            parse_cli_provider("google").unwrap_err(),
            REMOVED_GEMINI_CODE_ASSIST_REFUSAL
        );
        // No descriptor answers to the removed id.
        assert!(registry().iter().all(|d| d.id.as_str() != "google-gemini"));
        assert_eq!(registry().iter().count(), DESCRIPTORS.len());
    }

    #[test]
    fn github_copilot_canonical_id_and_cli_aliases() {
        assert_eq!(OAuthProviderId::GitHubCopilot.as_str(), "github-copilot");
        assert_eq!(
            OAuthProviderId::from_str("github-copilot").unwrap(),
            OAuthProviderId::GitHubCopilot
        );
        // Aliases are CLI-only — canonical FromStr rejects them.
        assert!(OAuthProviderId::from_str("copilot").is_err());
        assert!(OAuthProviderId::from_str("gh-copilot").is_err());
        assert_eq!(
            parse_cli_provider("copilot").unwrap(),
            OAuthProviderId::GitHubCopilot
        );
        assert_eq!(
            parse_cli_provider("GH-Copilot").unwrap(),
            OAuthProviderId::GitHubCopilot
        );
        assert_eq!(
            parse_cli_provider("github-copilot").unwrap(),
            OAuthProviderId::GitHubCopilot
        );
        let registry = registry();
        let desc = registry
            .get(OAuthProviderId::GitHubCopilot)
            .expect("descriptor");
        assert_eq!(desc.id, OAuthProviderId::GitHubCopilot);
        assert_eq!(
            desc.broker_strategy,
            BrokerCredentialStrategy::OAuthAccessToken
        );
        assert_eq!(desc.behavior, ProviderBehavior::GitHubCopilot);
        assert!(!desc.recommended);
    }

    #[test]
    fn kimi_code_canonical_id_and_cli_aliases() {
        assert_eq!(OAuthProviderId::KimiCode.as_str(), "kimi-code");
        assert_eq!(
            OAuthProviderId::from_str("kimi-code").unwrap(),
            OAuthProviderId::KimiCode
        );
        // Aliases are CLI-only — canonical FromStr rejects them.
        assert!(OAuthProviderId::from_str("kimicode").is_err());
        assert!(OAuthProviderId::from_str("kimi-cli").is_err());
        assert_eq!(
            parse_cli_provider("KimiCode").unwrap(),
            OAuthProviderId::KimiCode
        );
        assert_eq!(
            parse_cli_provider("kimi-cli").unwrap(),
            OAuthProviderId::KimiCode
        );
        assert_eq!(
            parse_cli_provider("kimi-code").unwrap(),
            OAuthProviderId::KimiCode
        );
        // `kimi` MUST remain reserved for the static Moonshot-platform
        // API-key provider; treating it as a Kimi Code OAuth alias would
        // silently redirect existing users' `synaps login --provider kimi`.
        assert!(
            parse_cli_provider("kimi").is_err(),
            "'kimi' must not resolve to kimi-code OAuth"
        );
        let registry = registry();
        let desc = registry.get(OAuthProviderId::KimiCode).expect("descriptor");
        assert_eq!(desc.id, OAuthProviderId::KimiCode);
        // Broker keeps the rotating refresh token; only vends access + expiry.
        assert_eq!(
            desc.broker_strategy,
            BrokerCredentialStrategy::OAuthAccessToken
        );
        assert_eq!(desc.behavior, ProviderBehavior::KimiCode);
        assert!(!desc.recommended, "kimi-code is experimental");
    }

    #[test]
    fn muse_canonical_id_and_cli_aliases() {
        assert_eq!(OAuthProviderId::Muse.as_str(), "muse");
        assert_eq!(
            OAuthProviderId::from_str("muse").unwrap(),
            OAuthProviderId::Muse
        );
        // Aliases are CLI-only — canonical FromStr rejects them.
        for alias in ["meta", "muse-code", "meta-ai", "meta-muse"] {
            assert!(OAuthProviderId::from_str(alias).is_err(), "{alias}");
            assert_eq!(
                parse_cli_provider(alias).unwrap(),
                OAuthProviderId::Muse,
                "{alias}"
            );
        }
        assert_eq!(parse_cli_provider("MUSE").unwrap(), OAuthProviderId::Muse);
        let registry = registry();
        let desc = registry.get(OAuthProviderId::Muse).expect("descriptor");
        assert_eq!(desc.behavior, ProviderBehavior::Muse);
        assert_eq!(
            desc.broker_strategy,
            BrokerCredentialStrategy::OAuthAccessToken
        );
        assert!(!desc.recommended, "muse is experimental");
    }
}

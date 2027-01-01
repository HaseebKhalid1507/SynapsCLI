use super::*;
use crate::runtime::openai::catalog::validation;
use agent_core::reasoning::ReasoningLevel::*;

/// Shape of `GET /v1/language-models`, with one made-up model.
const LANGUAGE_MODELS: &str = r#"{"models":[
  {"id":"grok-4.7","aliases":["grok-4.7-latest"],"created":100,
   "input_modalities":["text","image"],"output_modalities":["text"],
   "capabilities":{"reasoning_effort":["low","medium","high","xhigh"],"default_reasoning_effort":"high"},
   "prompt_text_token_price":20000,"cached_prompt_text_token_price":5000,"completion_text_token_price":60000},
  {"id":"grok-77-nova","aliases":["grok-nova-latest","../../keys","grok-4.7"],"created":200,
   "input_modalities":["text","image"],"output_modalities":["text"],
   "capabilities":{"reasoning_effort":["none","low","ultra-hard","max"],"default_reasoning_effort":"low"},
   "prompt_text_token_price":10000,"cached_prompt_text_token_price":1000,"completion_text_token_price":30000,
   "long_context_threshold":256000,"prompt_text_token_price_long_context":20000,
   "cached_prompt_text_token_price_long_context":2000,"completion_text_token_price_long_context":60000},
  {"id":"grok-77-plain","created":50,"input_modalities":["text"],"output_modalities":["text"]},
  {"id":"grok-77-painter","created":300,"input_modalities":["text"],"output_modalities":["image"]},
  {"id":"grok-77-silent","created":300},
  {"id":"grok 77/../billing","created":300,"input_modalities":["text"],"output_modalities":["text"]},
  {"created":"yesterday"}
]}"#;

const MODELS: &str = r#"{"data":[
  {"id":"grok-4.7","context_length":999},
  {"id":"grok-77-nova","context_length":640000},
  {"id":"grok-77-plain","context_length":0}
]}"#;

fn ids(models: &[CatalogModel]) -> Vec<&str> {
    models.iter().map(|model| model.id.as_str()).collect()
}

// ── Static table ────────────────────────────────────────────────────────────

#[test]
fn static_list_offers_documented_text_models_only() {
    let models = xai_static_catalog_models();
    assert_eq!(
        ids(&models),
        [
            "grok-4.3",
            "grok-4.3-latest",
            "grok-latest",
            "grok-4.20-0309-reasoning",
            "grok-4.20-0309-non-reasoning",
            "grok-4.20-multi-agent-0309",
            "grok-4.5",
            "grok-4.5-latest",
            "grok-4.6",
            "grok-4.7",
        ]
    );
    for model in &models {
        // `grok-latest` has no entry of its own in the docs.
        assert_eq!(
            model.input_modalities.contains(&Modality::Image),
            model.id != "grok-latest",
            "{}",
            model.id
        );
    }
}

#[test]
fn static_windows_agree_with_the_shared_table() {
    for model in XAI_TEXT_MODELS.iter().chain(XAI_UNLISTED_MODELS) {
        assert_eq!(
            model.context_tokens,
            agent_core::models::xai_context_window(model.id),
            "{}",
            model.id
        );
    }
}

#[test]
fn static_effort_capability_is_exact() {
    for (id, supported, default_level, can_disable) in [
        ("grok-5-beta", vec![Low, Medium, High, Max], Some(Medium), false),
        ("grok-4.7", vec![Low, Medium, High, XHigh], Some(High), false),
        ("grok-4.6", vec![Low, Medium, High, XHigh], Some(High), false),
        ("grok-4.5-latest", vec![Low, Medium, High, XHigh], Some(High), false),
        ("grok-4.3", vec![Low, Medium, High, XHigh], Some(Low), true),
        ("grok-4.20-multi-agent-0309", vec![Low, Medium, High, XHigh], None, false),
    ] {
        assert_eq!(
            xai_static_capability(id),
            Some(XaiReasoningCapability::Effort {
                supported,
                default_level,
                can_disable
            }),
            "{id}"
        );
    }
    for id in ["grok-latest", "grok-4.20-0309-reasoning"] {
        assert_eq!(
            xai_static_capability(id),
            Some(XaiReasoningCapability::IntrinsicReasoning),
            "{id}"
        );
    }
    assert_eq!(
        xai_static_capability("grok-4.20-0309-non-reasoning"),
        Some(XaiReasoningCapability::NonReasoning)
    );
    for id in ["grok-5", "grok-4.50", "grok-4.5x", "", "gpt-5.5"] {
        assert_eq!(xai_static_capability(id), None, "{id}");
    }
}

#[test]
fn only_safe_shapes_route() {
    for id in ["grok-5-beta", "grok-77-nova", "grok-4.20-0309-reasoning"] {
        assert!(xai_routable_id(id), "{id}");
    }
    let long = "g".repeat(4096);
    for id in ["", "../keys", "a/b", "grok 5", "grok-5?x=1", "grok\n5", "https://x", &long] {
        assert!(!xai_routable_id(id), "{id:?}");
    }
}

// ── Live list ───────────────────────────────────────────────────────────────

#[test]
fn live_list_keeps_text_models_newest_first_and_drops_the_rest() {
    let live = parse_xai_catalog(LANGUAGE_MODELS, Some(MODELS)).unwrap();
    assert_eq!(ids(&live.models), ["grok-77-nova", "grok-4.7", "grok-77-plain"]);
    let nova = &live.models[0];
    assert_eq!(nova.source, CatalogSource::Live);
    assert_eq!(nova.label.as_deref(), Some("Grok 77 Nova"));
    assert_eq!(nova.context_tokens, Some(640_000));
    assert_eq!(
        nova.input_modalities,
        [Modality::Text, Modality::Image, Modality::File]
    );
    assert_eq!(
        nova.reasoning,
        ReasoningSupport::NamedEffort {
            supported: vec![Off, Low, Max],
            default_level: Some(Low)
        }
    );
    // A known model keeps its own window, a text model gets no pictures.
    assert_eq!(live.models[1].context_tokens, Some(500_000));
    assert_eq!(live.models[2].input_modalities, [Modality::Text]);
    assert_eq!(live.models[2].reasoning, ReasoningSupport::Unknown);
    // Aliases: unsafe ones and those that name a listed model are dropped.
    let mut aliases: Vec<_> = live.aliases.iter().collect();
    aliases.sort();
    assert_eq!(
        aliases,
        [
            (&"grok-4.7-latest".to_string(), &"grok-4.7".to_string()),
            (&"grok-nova-latest".to_string(), &"grok-77-nova".to_string()),
        ]
    );
}

#[test]
fn live_list_works_without_the_window_list() {
    for windows in [None, Some("not json")] {
        let live = parse_xai_catalog(LANGUAGE_MODELS, windows).unwrap();
        assert_eq!(live.models.len(), 3);
        assert_eq!(live.models[0].context_tokens, None);
    }
}

#[test]
fn an_unusable_list_is_an_error_without_its_bytes() {
    for body in [
        "<html>SECRET</html>",
        "{}",
        r#"{"models":[]}"#,
        r#"{"models":[{"id":"SECRET","output_modalities":["video"]}]}"#,
    ] {
        let error = parse_xai_catalog(body, None).unwrap_err();
        assert!(!error.contains("SECRET"), "{error}");
    }
}

#[test]
fn a_listed_model_is_usable_without_a_table_entry() {
    let _guard = test_cache_guard();
    clear_for_tests();
    let model = "xai-auth/grok-77-nova";
    assert!(xai_catalog_row("grok-77-nova").is_none());
    assert!(validation::validate_reasoning_mutation(model, Low).is_err());

    install_for_tests(LANGUAGE_MODELS, Some(MODELS));
    for model in [model, "xai-auth/grok-nova-latest"] {
        assert_eq!(validation::default_level_for_model(model), Some(Low));
        assert_eq!(
            validation::thinking_options_for_model(model),
            ["off", "adaptive", "low", "max"]
        );
        for level in [Off, Adaptive, Low, Max] {
            assert!(validation::validate_reasoning_mutation(model, level).is_ok());
        }
        assert!(validation::validate_reasoning_mutation(model, High).is_err());
        assert_eq!(agent_core::models::context_window_for_model(model), 640_000);
        assert!(agent_core::pricing::has_list_price(model));
    }
    // Nothing stated: provider default only, careful window, unknown price.
    let plain = "xai-auth/grok-77-plain";
    assert_eq!(validation::default_level_for_model(plain), Some(Adaptive));
    assert_eq!(validation::thinking_options_for_model(plain), ["adaptive"]);
    assert_eq!(agent_core::models::context_window_for_model(plain), 200_000);
    assert!(!agent_core::pricing::has_list_price(plain));
    // The known model's own entry still answers, and its alias with it.
    assert_eq!(
        validation::default_level_for_model("xai-auth/grok-4.7-latest"),
        Some(High)
    );
    clear_for_tests();
}

// ── Reading the list through the broker ─────────────────────────────────────

mod broker {
    use super::*;
    use crate::auth::{
        AccessToken, BrokerError, CredentialBroker, ProxyByteStream, ProxyMethod, ProxyRequest,
        ProxyResponse,
    };
    use std::sync::{Arc, Mutex};

    /// Answers each path from a script; any other path is an upstream error.
    struct Lists {
        answers: HashMap<&'static str, &'static str>,
        seen: Mutex<Vec<ProxyRequest>>,
    }

    #[async_trait::async_trait]
    impl CredentialBroker for Lists {
        async fn access_token(
            &self,
            _: crate::auth::OAuthProviderId,
        ) -> Result<AccessToken, BrokerError> {
            unreachable!("the list read never takes a credential out of the broker")
        }
        async fn proxy(&self, request: ProxyRequest) -> Result<ProxyResponse, BrokerError> {
            let answer = self.answers.get(request.path.as_str()).copied();
            self.seen.lock().unwrap().push(request);
            Ok(ProxyResponse {
                status: if answer.is_some() { 200 } else { 503 },
                body: answer.unwrap_or("down").to_string(),
            })
        }
        async fn proxy_stream(&self, _: ProxyRequest) -> Result<ProxyByteStream, BrokerError> {
            unreachable!()
        }
        async fn anthropic_usage(&self) -> Result<serde_json::Value, BrokerError> {
            unreachable!()
        }
        async fn capabilities(&self) -> Result<Vec<agent_core::auth::ProviderStatus>, BrokerError> {
            Ok(vec![])
        }
    }

    fn lists(answers: &[(&'static str, &'static str)]) -> Arc<Lists> {
        Arc::new(Lists {
            answers: answers.iter().copied().collect(),
            seen: Mutex::default(),
        })
    }

    fn block_on<T>(work: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(work)
    }

    fn read(lists: &Arc<Lists>) -> Vec<CatalogModel> {
        let broker: Arc<dyn CredentialBroker> = lists.clone();
        block_on(xai_catalog_or_last_known(&broker))
    }

    #[test]
    fn a_failed_read_keeps_the_last_list_then_the_static_one() {
        let _guard = test_cache_guard();
        clear_for_tests();
        let down = lists(&[]);
        assert_eq!(read(&down), xai_static_catalog_models());

        let up = lists(&[
            (XAI_LANGUAGE_MODELS_PATH, LANGUAGE_MODELS),
            (XAI_MODELS_PATH, MODELS),
        ]);
        let live = read(&up);
        assert_eq!(ids(&live), ["grok-77-nova", "grok-4.7", "grok-77-plain"]);
        for request in up.seen.lock().unwrap().iter() {
            assert_eq!(request.provider, "xai-auth");
            assert_eq!(request.method, ProxyMethod::Get);
            assert!(request.body.is_none());
            assert!(request.validate().is_ok());
        }
        assert_eq!(read(&down), live);
        clear_for_tests();
    }

    #[test]
    fn the_list_is_read_once_and_only_for_an_id_without_an_entry() {
        let _guard = test_cache_guard();
        clear_for_tests();
        super::super::super::XAI_WARMUP.reset();
        let up = lists(&[(XAI_LANGUAGE_MODELS_PATH, LANGUAGE_MODELS)]);
        let broker: Arc<dyn CredentialBroker> = up.clone();
        let ensure = |model: &'static str| {
            block_on(super::super::super::ensure_live_catalog_for(model, &broker));
            up.seen.lock().unwrap().len()
        };
        assert_eq!(ensure("xai-auth/grok-4.7"), 0);
        assert_eq!(ensure("xai-auth/../keys"), 0);
        assert_eq!(ensure("xai-auth/grok-77-nova"), 2);
        assert!(xai_catalog_row("grok-77-nova").is_some());
        assert_eq!(ensure("xai-auth/grok-77-nova"), 2);
        // Still unknown right after a good read: no request per turn.
        assert_eq!(ensure("xai-auth/grok-78"), 2);
        clear_for_tests();
        super::super::super::XAI_WARMUP.reset();
    }
}

//! Offline regression coverage for native Anthropic Claude Opus 5.6 and
//! Sonnet 5.6: exact known native models with adaptive effort thinking and
//! native image/PDF input, but no Max/UltraCode authority.
use agent_core::reasoning::ReasoningLevel::*;
use agent_engine::runtime::openai::{
    catalog::{self, validation, ReasoningSupport},
    resolve_route, AuthPolicy, WireProtocol,
};

const MODELS: [(&str, &str, &str); 2] = [
    ("anthropic/claude-opus-5-6", "claude-opus-5-6", "Opus 5.6"),
    (
        "anthropic/claude-sonnet-5-6",
        "claude-sonnet-5-6",
        "Sonnet 5.6",
    ),
];
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aX1sAAAAASUVORK5CYII=";

fn image_block() -> serde_json::Value {
    serde_json::json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG}})
}

#[test]
fn claude56_models_are_exact_known_native_models_on_the_messages_wire() {
    for (model, wire, label) in MODELS {
        assert!(agent_core::models::KNOWN_MODELS
            .iter()
            .any(|(id, l)| *id == wire && l.starts_with(label)));
        let route = resolve_route(model).expect("native Anthropic route");
        assert_eq!(route.provider, "anthropic");
        assert_eq!(route.model, wire);
        assert_eq!(route.endpoint, "https://api.anthropic.com");
        assert_eq!(
            route.auth,
            AuthPolicy::OAuthAccessToken(agent_core::auth::OAuthProviderId::Anthropic)
        );
        assert_eq!(route.wire, WireProtocol::AnthropicMessages);
    }
    // The default model and the first picker rows are unchanged.
    assert_eq!(agent_core::models::default_model(), "claude-sonnet-5-5");
}

#[test]
fn claude56_read_tool_images_and_pdfs_pass_the_attachment_gate() {
    use base64::Engine as _;
    let pdf = serde_json::json!({"type":"document","title":"spec.pdf","source":{
        "type":"base64","media_type":"application/pdf",
        "data":base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7\n%%EOF\n")
    }});
    for (model, wire, _) in MODELS {
        for m in [model, wire] {
            agent_engine::runtime::attachments::validate_tool_blocks(
                m,
                &[image_block(), pdf.clone()],
            )
            .unwrap_or_else(|e| panic!("{m}: {e}"));
        }
    }
}

#[test]
fn claude56_uses_adaptive_effort_without_special_modes() {
    for (model, wire, _) in MODELS {
        assert_eq!(
            catalog::anthropic_static_capability(wire),
            Some(ReasoningSupport::AnthropicAdaptive { adaptive: true })
        );
        assert!(agent_core::models::model_supports_adaptive_thinking(wire));
        assert!(agent_core::models::model_supports_1m(wire));
        assert_eq!(validation::reasoning_type_for_model(model), "adaptive");
        assert_eq!(
            validation::thinking_options_for_model(model),
            vec!["off", "adaptive", "low", "medium", "high", "xhigh"]
        );
        for level in [Off, Adaptive, Low, Medium, High, XHigh] {
            assert!(
                validation::validate_reasoning_mutation(model, level).is_ok(),
                "{model} {level}"
            );
        }
        assert!(catalog::anthropic_mode_capabilities(model).is_none());
        for level in [Max, Ultra, UltraCode] {
            assert!(
                validation::validate_reasoning_mutation(model, level).is_err(),
                "{model} {level}"
            );
        }
    }
}

#[test]
fn claude56_models_are_authorizable_as_exact_worker_models() {
    for (model, _, _) in MODELS {
        let m = agent_engine::orchestration::validate_user_authorizable_model(model)
            .expect("exact known native Anthropic model");
        assert_eq!(m.as_str(), model);
    }
}

#[test]
fn claude56_does_not_authorize_guessed_aliases() {
    for id in [
        "claude-opus-5.6",
        "claude-opus-5-6-preview",
        "claude-opus-5-6-latest",
        "claude-sonnet-5.6",
        "claude-sonnet-5-6-preview",
        "claude-sonnet-5-60",
    ] {
        let qualified = format!("anthropic/{id}");
        assert!(catalog::anthropic_static_capability(id).is_none(), "{id}");
        assert!(
            agent_engine::runtime::attachments::validate_tool_blocks(&qualified, &[image_block()])
                .is_err(),
            "{id}"
        );
        assert!(
            agent_engine::orchestration::validate_user_authorizable_model(&qualified).is_err(),
            "{id}"
        );
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST provider credential transport: which agents take their key from the
//! environment and which still get it in argv, and the per-agent provider
//! environment of Grok and Muse. Split out of `executor.rs`'s test module to
//! keep that file under the repository's 1 MiB file limit.

use super::*;

#[test]
#[serial_test::parallel(env)]
fn every_agent_software_has_an_explicit_credential_transport_category() {
    let complete: HashSet<_> = AgentSoftware::all()
        .iter()
        .copied()
        .filter(|agent| {
            rest_provider_credential_transport(agent)
                == RestProviderCredentialTransport::EnvironmentComplete
        })
        .collect();
    assert_eq!(
        complete,
        HashSet::from([
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Copilot,
            AgentSoftware::Gemini,
            AgentSoftware::Amp,
            AgentSoftware::Opencode,
            AgentSoftware::Goose,
            AgentSoftware::Qwen,
            AgentSoftware::Grok,
            AgentSoftware::Muse,
            AgentSoftware::CursorCli,
            AgentSoftware::AntiGravity,
            AgentSoftware::MinimaxCode,
        ])
    );
    let compatibility: HashSet<_> = AgentSoftware::all()
        .iter()
        .copied()
        .filter(|agent| {
            rest_provider_credential_transport(agent)
                == RestProviderCredentialTransport::CompatibilityArgv
        })
        .collect();
    assert_eq!(
        compatibility,
        HashSet::from([
            // ZCode's REST launch contract arrives with its campaign's M19.
            AgentSoftware::Zcode,
            AgentSoftware::Cursor,
            AgentSoftware::Antigravity,
            AgentSoftware::Acp,
            AgentSoftware::CloudCodex,
            AgentSoftware::CloudCopilot,
            AgentSoftware::CloudCursor,
            AgentSoftware::CloudJules,
        ])
    );
    assert_eq!(
        complete.len() + compatibility.len(),
        AgentSoftware::all().len()
    );

    let provider = test_llm_provider(Some("transport-model"));
    for agent in AgentSoftware::all() {
        let mut args = vec!["--existing".to_string(), "value".to_string()];
        append_rest_provider_cli_args(agent, &provider, &mut args);

        assert_eq!(
            &args[..4],
            [
                "--existing",
                "value",
                "--llm-api",
                provider.base_url.as_str()
            ]
        );
        let key_positions: Vec<_> = args
            .iter()
            .enumerate()
            .filter_map(|(index, arg)| (arg == "--llm-api-key").then_some(index))
            .collect();
        match rest_provider_credential_transport(agent) {
            RestProviderCredentialTransport::EnvironmentComplete => {
                assert!(
                    key_positions.is_empty(),
                    "complete {agent:?} transport must keep its credential out of argv: {args:?}"
                );
                assert_eq!(args.len(), 4);
            }
            RestProviderCredentialTransport::CompatibilityArgv => {
                assert_eq!(
                    key_positions,
                    vec![4],
                    "compatibility {agent:?} transport must append one scoped credential flag: {args:?}"
                );
                assert_eq!(args.get(5), Some(&provider.api_key));
                assert_eq!(args.len(), 6);
            }
        }
    }
}

#[test]
#[serial_test::parallel(env)]
fn grok_llm_provider_env_uses_grok_proxy_vars() {
    let provider = test_llm_provider(Some("grok-composer-2.5-fast"));
    let mut env_vars = Vec::new();

    configure_llm_provider_env_vars(&AgentSoftware::Grok, &provider, &mut env_vars)
        .expect("configure Grok provider environment");

    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("GROK_CLI_CHAT_PROXY_BASE_URL").map(String::as_str),
        Some(provider.base_url.as_str()),
        "Grok headless launches must use the CLI-chat proxy env route"
    );
    assert_eq!(
        env.get("GROK_API_BASE_URL").map(String::as_str),
        Some(provider.base_url.as_str()),
        "Grok headless launches must route Responses API calls through the local proxy"
    );
    assert_eq!(
        env.get("GROK_MODELS_BASE_URL").map(String::as_str),
        Some(provider.base_url.as_str()),
        "Grok headless launches must use the documented model endpoint override"
    );
    assert_eq!(env.get("XAI_API_KEY").map(String::as_str), Some("test-key"));
    assert!(
        !env.contains_key("OPENAI_BASE_URL"),
        "plain Grok launches should not rely on the generic OpenAI base URL fallback"
    );
}

/// Muse campaign M4: a REST launch hands Muse its key as `META_API_KEY`
/// and never in argv; the endpoint is the launcher's `--llm-api` (Muse
/// has no endpoint variable), and no generic OpenAI name is published. A
/// placeholder defers to the operator's own exported key.
#[test]
#[serial_test::parallel(env)]
fn muse_llm_provider_env_uses_meta_api_key_and_keeps_it_out_of_argv() {
    let provider = test_llm_provider(Some("muse-scenario-model"));
    let mut env_vars = Vec::new();
    let released = configure_llm_provider_env_vars(&AgentSoftware::Muse, &provider, &mut env_vars)
        .expect("configure Muse provider environment");
    assert!(released, "a configured key is a released credential");
    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("META_API_KEY").map(String::as_str),
        Some("test-key")
    );
    for name in ["OPENAI_BASE_URL", "OPENAI_API_KEY", "OPENAI_API_BASE"] {
        assert!(
            !env.contains_key(name),
            "Muse reads no OpenAI variable; {name} must not be published: {env:?}"
        );
    }

    let mut args = Vec::new();
    append_rest_provider_cli_args(&AgentSoftware::Muse, &provider, &mut args);
    assert_eq!(args, ["--llm-api", provider.base_url.as_str()]);
    assert!(
        !args.iter().any(|arg| arg.contains("test-key")),
        "the Muse key must never reach argv: {args:?}"
    );

    // A placeholder never displaces the operator's own exported key.
    let placeholder = test_placeholder_provider(None);
    let mut env_vars = vec![(
        "META_API_KEY".to_string(),
        "operator-invented-meta-key".to_string(),
    )];
    let released =
        configure_llm_provider_env_vars(&AgentSoftware::Muse, &placeholder, &mut env_vars)
            .expect("configure Muse placeholder environment");
    assert!(
        released,
        "the operator's own key is released to the session"
    );
    let resolved: Vec<_> = env_vars
        .iter()
        .filter(|(key, _)| key == "META_API_KEY")
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(
        resolved.last().copied(),
        Some("operator-invented-meta-key"),
        "a placeholder must defer to the operator's META_API_KEY: {resolved:?}"
    );
}

/// MiniMax Code campaign M19: the REST provider key reaches MiniMax Code as
/// `MCODE_PROVIDER_API_KEY` in the environment, never in argv; the endpoint is
/// the launcher's `--llm-api` (the adapter writes it into `config.yaml`), and
/// no generic OpenAI name is published. A placeholder defers to the
/// operator's own exported key.
#[test]
#[serial_test::parallel(env)]
fn minimax_code_llm_provider_env_uses_its_key_and_keeps_it_out_of_argv() {
    let provider = test_llm_provider(Some("MiniMax-M3"));
    let mut env_vars = Vec::new();
    let released =
        configure_llm_provider_env_vars(&AgentSoftware::MinimaxCode, &provider, &mut env_vars)
            .expect("configure MiniMax Code provider environment");
    assert!(released, "a configured key is a released credential");
    let env: HashMap<_, _> = env_vars.into_iter().collect();
    assert_eq!(
        env.get("MCODE_PROVIDER_API_KEY").map(String::as_str),
        Some("test-key")
    );
    for name in ["OPENAI_BASE_URL", "OPENAI_API_KEY", "OPENAI_API_BASE"] {
        assert!(
            !env.contains_key(name),
            "MiniMax Code reads no OpenAI variable; {name} must not be published: {env:?}"
        );
    }

    let mut args = Vec::new();
    append_rest_provider_cli_args(&AgentSoftware::MinimaxCode, &provider, &mut args);
    assert_eq!(args, ["--llm-api", provider.base_url.as_str()]);

    let placeholder = test_placeholder_provider(None);
    let mut env_vars = vec![(
        "MCODE_PROVIDER_API_KEY".to_string(),
        "operator-invented-minimax-key".to_string(),
    )];
    let released =
        configure_llm_provider_env_vars(&AgentSoftware::MinimaxCode, &placeholder, &mut env_vars)
            .expect("configure MiniMax Code placeholder environment");
    assert!(
        released,
        "the operator's own key is released to the session"
    );
    let resolved: Vec<_> = env_vars
        .iter()
        .filter(|(key, _)| key == "MCODE_PROVIDER_API_KEY")
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(
        resolved.last().copied(),
        Some("operator-invented-minimax-key"),
        "a placeholder must defer to the operator's MCODE_PROVIDER_API_KEY: {resolved:?}"
    );
}

/// CVA-AREQ2 (`specs/Cloud-VM-Adapters.md`): a cloud VM guest gets the
/// session's own provider key, mapped as a launch on this host maps it, and
/// never a value from the operator's environment. The operator's exported
/// key is set here (serially, under `EnvVarGuard`) so a mapping that
/// consulted it would show it.
#[test]
#[serial_test::serial(env)]
fn cloud_guest_env_carries_only_the_session_key() {
    let _operator = EnvVarGuard::set("ANTHROPIC_API_KEY", "operator-exported-key");
    let _operator_openai = EnvVarGuard::set("OPENAI_API_KEY", "operator-exported-openai-key");
    let provider = LlmProviderConfig {
        api_key: "session-key".to_string(),
        ..test_llm_provider(None)
    };

    let env = cloud_guest_llm_provider_env(&AgentSoftware::Claude, &provider)
        .expect("a configured key is carried");
    let env: BTreeMap<_, _> = env.into_iter().collect();
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("session-key")
    );
    assert_eq!(
        env.get("ANTHROPIC_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:18081")
    );
    assert!(
        env.values().all(|value| !value.starts_with("operator-exported")),
        "no operator value: {env:?}"
    );

    let env = cloud_guest_llm_provider_env(&AgentSoftware::Codex, &provider)
        .expect("a configured key is carried");
    assert!(env.iter().any(|(k, v)| k == "OPENAI_API_KEY" && v == "session-key"));
    assert!(env.iter().all(|(_, v)| !v.starts_with("operator-exported")));
}

/// CVA-AREQ2: what cannot be carried is refused with the reason, so the
/// route refuses before anything boots: a placeholder (which on this host
/// resolves to the operator's own key, here exported), a key not in hand, an
/// agent whose key travels only in argv, Muse, Cursor CLI and MiniMax Code,
/// whose endpoint does, and `agy`, which reads no provider endpoint or key.
#[test]
#[serial_test::serial(env)]
fn cloud_guest_env_refuses_what_it_cannot_carry() {
    let _operator = EnvVarGuard::set("ANTHROPIC_API_KEY", "operator-exported-key");
    let refusal = |agent: AgentSoftware, provider: &LlmProviderConfig| {
        format!(
            "{:#}",
            cloud_guest_llm_provider_env(&agent, provider).expect_err("refused")
        )
    };
    let placeholder = refusal(AgentSoftware::Claude, &test_placeholder_provider(None));
    assert!(
        placeholder.contains("placeholder for the operator's own credential"),
        "{placeholder}"
    );
    assert!(!placeholder.contains("operator-exported-key"));

    let not_retained = LlmProviderConfig {
        api_key: String::new(),
        ..test_llm_provider(None)
    };
    assert!(refusal(AgentSoftware::Claude, &not_retained).contains("key is not in hand"));

    let argv_only = refusal(AgentSoftware::Cursor, &test_llm_provider(None));
    assert!(argv_only.contains("`--llm-api-key`"), "{argv_only}");

    for endpoint_on_argv in [
        AgentSoftware::Muse,
        AgentSoftware::CursorCli,
        AgentSoftware::MinimaxCode,
    ] {
        let refused = refusal(endpoint_on_argv, &test_llm_provider(None));
        assert!(refused.contains("`--llm-api`"), "{refused}");
    }

    let agy = refusal(AgentSoftware::AntiGravity, &test_llm_provider(None));
    assert!(agy.contains("own stored login"), "{agy}");
}

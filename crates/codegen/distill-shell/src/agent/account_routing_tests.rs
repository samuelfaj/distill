use super::*;
use crate::accounts::AutoRouting;
use distill_test_support::EnvGuard;
use std::future::IntoFuture;

/// Re-exec like spawn_runtime_containment_tests: home is process-cached and actor futures need the session-size stack.
pub(crate) fn isolated(test: &str, body: impl FnOnce()) {
    const CHILD: &str = "DISTILL_ACCOUNT_ROUTING_TEST_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(test) {
        body();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, test)
        .env("RUST_MIN_STACK", "16777216")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("XAI_API_KEY")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated account test failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "exact filter matched no test"
    );
}

pub(crate) struct NamedAccounts {
    pub store: AccountStore,
    pub models: IndexMap<String, ModelEntry>,
    _home: tempfile::TempDir,
    _env: Vec<EnvGuard>,
}
impl NamedAccounts {
    pub(crate) fn new(endpoint: &str) -> Self {
        use base64::Engine;
        let home = tempfile::tempdir().unwrap();
        let env = vec![
            EnvGuard::set("GROK_HOME", home.path()),
            EnvGuard::set("DISTILL_HOME", home.path()),
            EnvGuard::unset("OPENAI_API_KEY"),
            EnvGuard::unset("OPENROUTER_API_KEY"),
            EnvGuard::unset("XAI_API_KEY"),
            EnvGuard::set(crate::codex_auth::CODEX_INFERENCE_BASE_URL_ENV, endpoint),
            EnvGuard::set("GROK_CODEX_BACKEND_BASE_URL", endpoint),
        ];
        let store = AccountStore::new(home.path().to_owned());
        let mut models = IndexMap::new();
        for id in ["gpt-6.1-sol", "gpt-6-luna"] {
            let mut entry =
                ModelEntry::fallback(id, &super::super::config::EndpointsConfig::default());
            entry.info.base_url = endpoint.into();
            entry.info.api_backend = distill_sampling_types::ApiBackend::Responses;
            entry.info.max_retries = Some(0);
            entry.info.context_window = std::num::NonZeroU64::new(262_144).unwrap();
            entry.info.max_completion_tokens = Some(4096);
            models.insert(id.into(), entry);
        }
        for id in ["one", "two", "three"] {
            store.add(id, Provider::Chatgpt, id).unwrap();
            let path = store.credential_path(id).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&serde_json::json!({
                "exp": Utc::now().timestamp()+3600,
                "https://api.openai.com/auth": {"chatgpt_account_id": format!("wire-{id}"), "chatgpt_user_id": format!("user-{id}")}
            })).unwrap());
            std::fs::write(
                path,
                serde_json::to_vec(&crate::codex_auth::CodexAuthStore {
                    auth_mode: Some("chatgpt".into()),
                    openai_api_key: None,
                    tokens: Some(crate::codex_auth::CodexTokenData {
                        id_token: format!("e30.{payload}.signature"),
                        access_token: format!("{id}-token"),
                        refresh_token: format!("{id}-refresh"),
                        account_id: Some(format!("wire-{id}")),
                    }),
                    last_refresh: Some(Utc::now()),
                })
                .unwrap(),
            )
            .unwrap();
        }
        let result = Self {
            store,
            models,
            _home: home,
            _env: env,
        };
        for id in ["one", "two", "three"] {
            result.quota(id, Some(50.0));
        }
        result.routing(AutoStrategy::OrderedFirst, true);
        result
    }
    pub(crate) fn quota(&self, id: &str, remaining: Option<f64>) {
        let snapshot = QuotaSnapshot {
            account_id: id.into(),
            checked_at: Utc::now(),
            fetched_at: remaining.map(|_| Utc::now()),
            status: if remaining.is_some() {
                QuotaStatus::Available
            } else {
                QuotaStatus::Unsupported
            },
            remaining_percent: remaining,
            detail: None,
        };
        std::fs::write(
            self._home
                .path()
                .join("accounts")
                .join(id)
                .join("quota.json"),
            serde_json::to_vec(&snapshot).unwrap(),
        )
        .unwrap();
    }
    pub(crate) fn routing(&self, strategy: AutoStrategy, enabled: bool) {
        self.store
            .save_routing(&AutoRouting {
                enabled,
                strategy,
                options: ["one", "two", "three"]
                    .into_iter()
                    .map(|id| AutoOption {
                        id: id.into(),
                        account_id: id.into(),
                        main_model: if id == "one" {
                            "gpt-6.1-sol"
                        } else {
                            "gpt-6-luna"
                        }
                        .into(),
                        worker_fallback_model: None,
                        worker_model: Some(
                            if id == "one" {
                                "gpt-6-luna"
                            } else {
                                "gpt-6.1-sol"
                            }
                            .into(),
                        ),
                    })
                    .collect(),
            })
            .unwrap();
    }
    pub(crate) fn add_expired_claude(&mut self) {
        self.store
            .add("expired", Provider::Claude, "Expired Claude")
            .unwrap();
        let path = self.store.credential_path("expired").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec(&crate::claude_auth::ClaudeAuthStore {
                access_token: "expired-access".into(),
                refresh_token: String::new(),
                expires_at: Utc::now() - Duration::hours(1),
                scopes: Vec::new(),
                account_uuid: Some("expired-account".into()),
                email: None,
                organization_uuid: None,
            })
            .unwrap(),
        )
        .unwrap();
        self.quota("expired", None);
        let mut claude = self.models["gpt-6.1-sol"].clone();
        claude.info.model = "claude-opus-5-5".into();
        claude.info.base_url = "https://api.anthropic.com".into();
        self.models.insert("claude/claude-opus-5-5".into(), claude);
        let mut routing = self.store.load_routing().unwrap();
        routing.options.insert(
            0,
            AutoOption {
                id: "expired".into(),
                account_id: "expired".into(),
                main_model: "claude/claude-opus-5-5".into(),
                worker_fallback_model: None,
                worker_model: None,
            },
        );
        self.store.save_routing(&routing).unwrap();
    }
    pub(crate) fn base(&self) -> SamplerConfig {
        SamplerConfig {
            model: "gpt-6.1-sol".into(),
            base_url: crate::codex_auth::inference_base_url(),
            api_backend: distill_sampling_types::ApiBackend::Responses,
            context_window: 262_144,
            ..Default::default()
        }
    }
}

#[test]
#[serial_test::serial]
fn account_routing_readmits_only_the_same_worker_effort_variant() {
    isolated(
        "agent::account_routing::tests::account_routing_readmits_only_the_same_worker_effort_variant",
        || {
            use crate::agent::config::ModelVariant;
            use distill_sampling_types::{ApiBackend, ReasoningEffortOption};

            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                let mut fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                let mut routing = fixture.store.load_routing().unwrap();
                for option in &mut routing.options {
                    option.main_model = "gpt-6.1-sol".into();
                    option.worker_model = Some("gpt-6-luna".into());
                }
                fixture.store.save_routing(&routing).unwrap();
                let first = route_for_option(&routing.options[0], true);
                let second = route_for_option(&routing.options[1], true);
                let mut unavailable = first.clone();
                unavailable.account_id = "missing-account".into();

                for model_owned in [false, true] {
                    let model = fixture.models.get_mut("gpt-6-luna").unwrap();
                    model.info.supports_reasoning_effort = true;
                    model.info.variants = vec![ModelVariant {
                        effort: ReasoningEffort::Low,
                        model_id: "luna-low".into(),
                    }];
                    if model_owned {
                        // Models with the legacy effort flag have no explicit menu.
                        model.info.reasoning_efforts.clear();
                        model.info.base_url = "https://worker.invalid/v1".into();
                        model.api_key = Some("fixture-worker-key".into());
                    } else {
                        // Account authentication canonicalizes this trusted catalog URL.
                        model.info.base_url = format!(
                            "{}/",
                            crate::codex_auth::CODEX_INFERENCE_BASE_URL.trim_end_matches('/')
                        );
                        model.info.reasoning_efforts = vec![ReasoningEffortOption {
                            id: "low".into(),
                            value: ReasoningEffort::Low,
                            label: "Low".into(),
                            description: None,
                            default: false,
                        }];
                    }
                    let mut previous =
                        config_for_route(&fixture.store, &fixture.models, &fixture.base(), &first)
                            .await
                            .unwrap();
                    previous.model = "luna-low".into();
                    previous.reasoning_effort = Some(ReasoningEffort::Low);

                    let readmitted = config_for_routes(
                        &fixture.store,
                        &fixture.models,
                        &previous,
                        std::slice::from_ref(&first),
                    )
                    .await
                    .unwrap();
                    assert_eq!(readmitted.model, "luna-low");
                    assert_eq!(readmitted.reasoning_effort, Some(ReasoningEffort::Low));
                    assert_eq!(readmitted.base_url, previous.base_url);
                    let admitted = AccountRoute::read(&readmitted.extra_headers)
                        .unwrap()
                        .unwrap();
                    assert_eq!(admitted.option_id, first.option_id);
                    assert_eq!(admitted.account_id, "one");
                    assert!(admitted.is_unpinned_auto_worker());
                    assert!(!readmitted.extra_headers.contains_key(PIN_HEADER));
                    assert!(
                        !readmitted
                            .extra_headers
                            .contains_key("x-distill-worker-pin")
                    );

                    let fallback = config_for_routes(
                        &fixture.store,
                        &fixture.models,
                        &previous,
                        &[unavailable.clone(), second.clone()],
                    )
                    .await
                    .unwrap();
                    assert_eq!(fallback.model, "gpt-6-luna");
                    assert_eq!(fallback.reasoning_effort, None);
                    let fallback_route = AccountRoute::read(&fallback.extra_headers)
                        .unwrap()
                        .unwrap();
                    assert_eq!(fallback_route.account_id, "two");
                    assert!(fallback_route.is_unpinned_auto_worker());
                    assert!(!fallback.extra_headers.contains_key(PIN_HEADER));
                    assert!(!fallback.extra_headers.contains_key("x-distill-worker-pin"));
                    if model_owned {
                        assert_eq!(admitted.worker_credential, WorkerCredential::Model);
                        assert_eq!(fallback_route.worker_credential, WorkerCredential::Model);
                        assert_eq!(readmitted.api_key.as_deref(), Some("fixture-worker-key"));
                        assert_eq!(fallback.api_key.as_deref(), Some("fixture-worker-key"));
                        let mut reconstructed = readmitted.clone();
                        reconstructed.api_key = None;
                        restore_credentials(&fixture.store, &fixture.models, &mut reconstructed)
                            .await
                            .unwrap();
                        assert_eq!(reconstructed.api_key.as_deref(), Some("fixture-worker-key"));
                        for (wire, endpoint, backend) in [
                            (
                                "foreign-model",
                                reconstructed.base_url.as_str(),
                                ApiBackend::Responses,
                            ),
                            (
                                "luna-low",
                                "https://foreign.invalid/v1",
                                ApiBackend::Responses,
                            ),
                            (
                                "luna-low",
                                reconstructed.base_url.as_str(),
                                ApiBackend::Messages,
                            ),
                        ] {
                            let mut foreign = SamplerConfig {
                                model: wire.into(),
                                base_url: endpoint.into(),
                                api_backend: backend,
                                api_key: None,
                                ..reconstructed.clone()
                            };
                            assert!(
                                restore_credentials(&fixture.store, &fixture.models, &mut foreign)
                                    .await
                                    .is_err()
                            );
                            assert!(foreign.api_key.is_none());
                        }
                    } else {
                        assert_eq!(
                            readmitted
                                .bearer_resolver
                                .unwrap()
                                .current_bearer()
                                .as_deref(),
                            Some("one-token"),
                        );
                        assert_eq!(
                            fallback
                                .bearer_resolver
                                .unwrap()
                                .current_bearer()
                                .as_deref(),
                            Some("two-token"),
                        );
                    }
                }
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn account_routing_order_unknown_highest_and_disabled_account_selection() {
    crate::agent::account_routing::tests::isolated(
        "agent::account_routing::tests::account_routing_order_unknown_highest_and_disabled_account_selection",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                // Legacy model resolution recognizes the canonical endpoint; fresh
                // credentials and quota snapshots keep this selector-only test offline.
                let fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                fixture.quota("one", None);
                fixture.quota("two", Some(30.0));
                fixture.quota("three", Some(80.0));
                fixture
                    .store
                    .add("offline", Provider::Claude, "Offline Claude")
                    .unwrap();
                let mut routing = fixture.store.load_routing().unwrap();
                routing.options.insert(
                    0,
                    AutoOption {
                        id: "offline".into(),
                        account_id: "offline".into(),
                        main_model: "claude/unavailable-catalog-model".into(),
                        worker_fallback_model: None,
                        worker_model: None,
                    },
                );
                fixture.store.save_routing(&routing).unwrap();
                let ordered =
                    routes_for_turn(&fixture.store, &fixture.models, &fixture.base(), true)
                        .await
                        .unwrap();
                assert_eq!(
                    ordered
                        .iter()
                        .map(|r| r.account_id.as_str())
                        .collect::<Vec<_>>(),
                    ["one", "two", "three"]
                );
                fixture.routing(AutoStrategy::HighestRemaining, true);
                let highest = select_startup_config(&fixture.base(), &fixture.models, false)
                    .await
                    .unwrap();
                assert_eq!(
                    AccountRoute::read(&highest.extra_headers)
                        .unwrap()
                        .unwrap()
                        .account_id,
                    "three"
                );
                assert_eq!(
                    highest
                        .bearer_resolver
                        .as_ref()
                        .unwrap()
                        .current_bearer()
                        .as_deref(),
                    Some("three-token")
                );
                fixture.routing(AutoStrategy::HighestRemaining, false);
                let disabled = select_startup_config(&fixture.base(), &fixture.models, false)
                    .await
                    .unwrap();
                assert_eq!(
                    disabled.model, "gpt-6.1-sol",
                    "Auto disabled keeps model choice"
                );
                assert_eq!(
                    disabled
                        .bearer_resolver
                        .unwrap()
                        .current_bearer()
                        .as_deref(),
                    Some("three-token")
                );
                let legacy_path = fixture.store.credential_path("legacy-chatgpt").unwrap();
                std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
                std::fs::copy(fixture.store.credential_path("one").unwrap(), legacy_path).unwrap();
                std::fs::create_dir_all(fixture._home.path().join("accounts/legacy-chatgpt"))
                    .unwrap();
                fixture.quota("legacy-chatgpt", None);
                let subscription = &fixture.models["gpt-6.1-sol"];
                let legacy = crate::agent::config::sampling_config_for_model(
                    subscription,
                    crate::agent::config::resolve_credentials(subscription, None),
                    None,
                    None,
                    None,
                    None,
                );
                assert!(legacy.api_key.is_none());
                assert!(
                    !legacy
                        .extra_headers
                        .contains_key(CREDENTIAL_AUTHORITY_HEADER)
                );
                assert_eq!(
                    legacy
                        .bearer_resolver
                        .as_ref()
                        .unwrap()
                        .current_bearer()
                        .as_deref(),
                    Some("one-token")
                );
                let ranked = select_startup_config(&legacy, &fixture.models, true)
                    .await
                    .unwrap();
                assert_eq!(
                    AccountRoute::read(&ranked.extra_headers)
                        .unwrap()
                        .unwrap()
                        .account_id,
                    "three"
                );
                assert_eq!(
                    ranked.bearer_resolver.unwrap().current_bearer().as_deref(),
                    Some("three-token")
                );

                // The earlier subscription entry and the later BYOK alias share a wire slug.
                let mut byok_models = fixture.models.clone();
                let mut alias = subscription.clone();
                alias.info.id = Some("my-byok".into());
                alias.api_key = Some("explicit-key".into());
                alias
                    .info
                    .extra_headers
                    .insert("Authorization".into(), "Bearer explicit-key".into());
                alias
                    .info
                    .env_http_headers
                    .insert("x-api-key".into(), "MY_PROVIDER_KEY".into());
                byok_models.insert("my-byok".into(), alias);
                let alias = &byok_models["my-byok"];
                let byok = crate::agent::config::sampling_config_for_model(
                    alias,
                    crate::agent::config::resolve_credentials(alias, None),
                    None,
                    None,
                    None,
                    None,
                );
                assert_eq!(byok.model, "gpt-6.1-sol");
                assert!(
                    find_model_by_id(&byok_models, &byok.model)
                        .unwrap()
                        .api_key
                        .is_none()
                );
                let unchanged = select_startup_config(&byok, &byok_models, false)
                    .await
                    .unwrap();
                assert_eq!(unchanged.api_key, byok.api_key);
                assert_eq!(unchanged.extra_headers, byok.extra_headers);
                assert_eq!(unchanged.env_http_headers, byok.env_http_headers);
                assert!(unchanged.bearer_resolver.is_none());
                fixture.routing(AutoStrategy::OrderedFirst, true);
                let manual = select_startup_config(&byok, &byok_models, true)
                    .await
                    .unwrap();
                assert_eq!(manual.api_key, byok.api_key);
                assert!(AccountRoute::read(&manual.extra_headers).unwrap().is_none());
                let explicit_auto = explicit_auto_config(&byok, &byok_models).await.unwrap();
                assert!(explicit_auto.api_key.is_none());
                assert_eq!(
                    AccountRoute::read(&explicit_auto.extra_headers)
                        .unwrap()
                        .unwrap()
                        .account_id,
                    "one"
                );
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn account_routing_startup_skips_auto_account_that_cannot_authenticate() {
    isolated(
        "agent::account_routing::tests::account_routing_startup_skips_auto_account_that_cannot_authenticate",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                let mut fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                fixture.quota("one", Some(0.0));
                fixture.add_expired_claude();
                let routing = fixture.store.load_routing().unwrap();
                assert!(fixture.store.status("expired", None).unwrap().connected);
                let routes =
                    routes_for_turn(&fixture.store, &fixture.models, &fixture.base(), true)
                        .await
                        .unwrap();
                assert_eq!(routes[0].account_id, "expired");
                assert!(
                    config_for_route(&fixture.store, &fixture.models, &fixture.base(), &routes[0])
                        .await
                        .is_err()
                );

                let selected = explicit_auto_config(&fixture.base(), &fixture.models)
                    .await
                    .expect("Auto must try the next configured account after authentication fails");
                let route = AccountRoute::read(&selected.extra_headers)
                    .unwrap()
                    .unwrap();
                assert_eq!(route.account_id, "two");
                assert_eq!(route.worker_model, "gpt-6.1-sol");
                let mut prepared =
                    config_for_routes(&fixture.store, &fixture.models, &selected, &routes)
                        .await
                        .expect(
                            "turn preparation must also skip the account that cannot authenticate",
                        );
                reresolve_or_block(&fixture.store, &fixture.models, &mut prepared, true).await;
                assert_eq!(
                    AccountRoute::read(&prepared.extra_headers)
                        .unwrap()
                        .unwrap()
                        .account_id,
                    "two"
                );
                assert!(
                    !prepared
                        .extra_headers
                        .contains_key("x-distill-account-unavailable")
                );
                assert_eq!(
                    selected
                        .bearer_resolver
                        .unwrap()
                        .current_bearer()
                        .as_deref(),
                    Some("two-token")
                );
                assert_eq!(fixture.store.load_routing().unwrap(), routing);

                let pinned = SamplerConfig {
                    model: "claude/claude-opus-5-5".into(),
                    base_url: "https://api.anthropic.com".into(),
                    ..fixture.base()
                };
                let pinned = select_startup_config(&pinned, &fixture.models, true).await;
                assert!(
                    pinned.is_err(),
                    "an explicitly selected account must still fail closed"
                );
                fixture.quota("two", Some(0.0));
                fixture.quota("three", Some(0.0));
                assert!(
                    explicit_auto_config(&fixture.base(), &fixture.models)
                        .await
                        .is_err(),
                    "Auto must fail closed when no configured account can authenticate"
                );
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn account_routing_refreshes_missing_quota_and_reuses_fresh_cache() {
    crate::agent::account_routing::tests::isolated(
        "agent::account_routing::tests::account_routing_refreshes_missing_quota_and_reuses_fresh_cache",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
    use axum::{Json, Router, http::HeaderMap, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(axum::serve(listener, Router::new()
        .route("/wham/usage", get(move |headers: HeaderMap| { let calls = count.clone(); async move {
            calls.fetch_add(1, Ordering::Relaxed);
            let used = if headers.get("chatgpt-account-id").unwrap() == "wire-three" { 10 } else { 90 };
            Json(serde_json::json!({"rate_limit":{"primary_window":{"used_percent":used,"limit_window_seconds":3600,"reset_after_seconds":3600,"reset_at":Utc::now().timestamp()+3600},"secondary_window":{"used_percent":0,"limit_window_seconds":604800,"reset_after_seconds":604800,"reset_at":Utc::now().timestamp()+604800}}}))
        }})).route("/wham/profiles/me", get(|| async { Json(serde_json::json!({})) }))).into_future());
    let fixture = NamedAccounts::new(&format!("{url}/v1"));
    let _backend = EnvGuard::set("GROK_CODEX_BACKEND_BASE_URL", &url);
    for id in ["one", "two", "three"] {
        std::fs::remove_file(
            fixture
                ._home
                .path()
                .join("accounts")
                .join(id)
                .join("quota.json"),
        )
        .unwrap();
    }
    fixture.routing(AutoStrategy::HighestRemaining, true);
    let selected = select_startup_config(&fixture.base(), &fixture.models, false)
        .await
        .unwrap();
    assert_eq!(
        AccountRoute::read(&selected.extra_headers)
            .unwrap()
            .unwrap()
            .account_id,
        "three"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    let _ = select_startup_config(&fixture.base(), &fixture.models, false)
        .await
        .unwrap();
    assert_eq!(
        calls.load(Ordering::Relaxed),
        3,
        "fresh cache avoids quota fetch per round"
    );
    task.abort();

        });
        },
    );
}

#[test]
#[serial_test::serial]
fn auto_uses_the_other_accounts_when_one_option_cannot_serve() {
    // WHY: on 2026-12-23 ChatGPT's model list did not load. Its option then failed every Auto session with
    // "No available account route", although three Claude accounts had quota left.
    isolated(
        "agent::account_routing::tests::auto_uses_the_other_accounts_when_one_option_cannot_serve",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                let mut fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                fixture.models.shift_remove("gpt-6.1-sol");
                // "one" runs gpt-6.1-sol; the workers of the others name it too, which is not fatal either.
                let selected = explicit_auto_config(&fixture.base(), &fixture.models)
                    .await
                    .expect("the accounts whose model is known must serve");
                let route = AccountRoute::read(&selected.extra_headers)
                    .unwrap()
                    .unwrap();
                assert_eq!(route.account_id, "two");
                let turn = routes_for_turn(&fixture.store, &fixture.models, &selected, true)
                    .await
                    .unwrap();
                assert!(turn.iter().all(|route| route.account_id != "one"));

                // An account whose saved files are damaged is one unusable option, not a broken Auto.
                std::fs::write(
                    fixture
                        .store
                        .credential_path("two")
                        .unwrap()
                        .with_file_name("quota.json"),
                    "not json",
                )
                .unwrap();
                let selected = explicit_auto_config(&fixture.base(), &fixture.models)
                    .await
                    .unwrap();
                let route = AccountRoute::read(&selected.extra_headers)
                    .unwrap()
                    .unwrap();
                assert_eq!(route.account_id, "three");
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn auto_names_the_reason_of_each_account_and_never_repeats_provider_text() {
    // WHY: "Authentication required: No available account route" sent people to sign in again, which
    // cannot fix a spent quota or a model list that did not load.
    isolated(
        "agent::account_routing::tests::auto_names_the_reason_of_each_account_and_never_repeats_provider_text",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                let mut fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                fixture.add_expired_claude();
                fixture.models.shift_remove("gpt-6.1-sol");
                fixture.quota("three", Some(0.0));
                fixture.store.logout("two", None).await.unwrap();
                let error = explicit_auto_config(&fixture.base(), &fixture.models)
                    .await
                    .expect_err("no account can serve");
                let shown = no_route_error("No available account route for this session", &error);
                assert_eq!(
                    shown.data.unwrap().as_str().unwrap(),
                    "No available account route for this session: \
                     Expired Claude: it could not be reached or its sign-in could not be renewed; \
                     one: gpt-6.1-sol is not available right now; \
                     two: signed out; \
                     three: quota used up"
                );
                let foreign = anyhow!("refresh failed: {{\"secret\":\"body\"}}");
                assert_eq!(
                    no_route_error("Saved account route is unavailable", &foreign)
                        .data
                        .unwrap(),
                    "Saved account route is unavailable"
                );
            });
        },
    );
}

#[test]
fn quota_reset_is_the_last_used_up_window() {
    let weekly = 1_798_326_015;
    let chatgpt = serde_json::json!({"rate_limit": {
        "primary_window": {"used_percent": 0.0, "reset_at": 1_798_056_113},
        "secondary_window": {"used_percent": 100.0, "reset_at": weekly},
    }});
    assert_eq!(quota_reset(&chatgpt, &[]).unwrap().timestamp(), weekly);
    let claude = serde_json::json!({
        "five_hour": {"utilization": 100.0, "resets_at": "2026-12-23T17:00:00Z"},
        "seven_day": {"utilization": 44.0, "resets_at": "2026-12-27T14:00:00Z"},
        "seven_day_opus": null,
        "seven_day_sonnet": {"utilization": 100.0, "resets_at": "2026-12-28T14:00:00Z"},
    });
    // The Sonnet window says nothing about an account that runs Opus.
    assert_eq!(
        quota_reset(&claude, &["claude-opus-5-5".to_owned()])
            .unwrap()
            .to_rfc3339(),
        "2026-12-23T17:00:00+00:00"
    );
    assert_eq!(
        quota_reset(&claude, &["claude-sonnet-5-5".to_owned()])
            .unwrap()
            .to_rfc3339(),
        "2026-12-28T14:00:00+00:00"
    );
    assert!(quota_reset(&serde_json::json!({"usage": 1}), &[]).is_none());
}

#[test]
#[serial_test::serial]
fn a_model_list_that_cannot_be_loaded_keeps_the_last_one_of_the_same_login() {
    // WHY: MacCode starts a new process per conversation, and a new process knew no ChatGPT model at all
    // while the list could not be loaded.
    isolated(
        "agent::account_routing::tests::a_model_list_that_cannot_be_loaded_keeps_the_last_one_of_the_same_login",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let fixture = NamedAccounts::new("http://127.0.0.1:9");
                let store = &fixture.store;
                let identity = |id: &str| {
                    let path = store.credential_path(id).unwrap();
                    crate::codex_auth::load_credentials_at(&path).unwrap().unwrap().identity()
                };
                let list = |id: &str| crate::accounts::SavedModelList {
                    identity: identity(id),
                    body: serde_json::json!({"models": [{"slug": "gpt-6.2-sol", "visibility": "list"}]}),
                };
                // A list of another login must not leak into this account.
                store.save_model_list("one", &list("two")).unwrap();
                assert!(!crate::codex_models::restore_saved());
                assert!(crate::codex_models::refresh().await.is_err());
                assert!(crate::codex_models::cached_models().is_empty());

                store.save_model_list("one", &list("one")).unwrap();
                assert!(crate::codex_models::refresh().await.is_err());
                assert!(crate::codex_models::cached_models().contains_key("chatgpt/gpt-6.2-sol"));

                store.logout("one", None).await.unwrap();
                assert!(store.saved_model_list("one", &identity("two")).is_none());
                assert!(!store.credential_path("one").unwrap().with_file_name("models.json").exists());
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn a_remembered_model_list_is_only_for_a_provider_that_cannot_be_asked() {
    // WHY: with the list of an account ChatGPT just refused, Auto would pick that account while others have quota.
    // With the list ignored because a sign-in could not be renewed offline, its models would look retired.
    isolated(
        "agent::account_routing::tests::a_remembered_model_list_is_only_for_a_provider_that_cannot_be_asked",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                use axum::{
                    Router,
                    http::{HeaderMap, StatusCode},
                    routing::get,
                };
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}", listener.local_addr().unwrap());
                let server = tokio::spawn(
                    axum::serve(
                        listener,
                        Router::new().route(
                            "/models",
                            get(|headers: HeaderMap| async move {
                                if headers["chatgpt-account-id"] == "wire-three" {
                                    StatusCode::SERVICE_UNAVAILABLE
                                } else {
                                    StatusCode::UNAUTHORIZED
                                }
                            }),
                        ),
                    )
                    .into_future(),
                );
                let fixture = NamedAccounts::new(&url);
                let store = &fixture.store;
                let save = |id: &str, slug: &str| {
                    let path = store.credential_path(id).unwrap();
                    let identity = crate::codex_auth::load_credentials_at(&path)
                        .unwrap()
                        .unwrap()
                        .identity();
                    let body =
                        serde_json::json!({"models": [{"slug": slug, "visibility": "list"}]});
                    store
                        .save_model_list(id, &crate::accounts::SavedModelList { identity, body })
                        .unwrap();
                };
                save("one", "of-one");
                save("two", "of-two");
                assert!(crate::codex_models::restore_saved());
                assert!(crate::codex_models::cached_models().contains_key("chatgpt/of-one"));
                assert!(crate::codex_models::refresh().await.is_err());
                assert!(
                    crate::codex_models::cached_models().is_empty(),
                    "both logins were refused"
                );
                save("three", "of-three");
                assert!(crate::codex_models::refresh().await.is_err());
                assert!(
                    crate::codex_models::cached_models().contains_key("chatgpt/of-three"),
                    "a failing server refuses nobody"
                );
                server.abort();

                store.logout("three", None).await.unwrap();
                for id in ["one", "two"] {
                    let path = store.credential_path(id).unwrap();
                    let mut stale: serde_json::Value =
                        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    stale["last_refresh"] = serde_json::Value::Null;
                    std::fs::write(path, serde_json::to_vec(&stale).unwrap()).unwrap();
                }
                let _offline = EnvGuard::set("GROK_CODEX_AUTH_BASE_URL", "http://127.0.0.1:9");
                assert!(crate::codex_models::refresh().await.is_err());
                assert!(crate::codex_models::cached_models().contains_key("chatgpt/of-one"));
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn a_saved_model_list_answers_before_the_provider_does() {
    // WHY: every conversation is a new process, and each one kept its client waiting for two providers before
    // it answered `initialize`. A session still needs the provider's answer to tell a retired model.
    isolated(
        "agent::account_routing::tests::a_saved_model_list_answers_before_the_provider_does",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}", listener.local_addr().unwrap());
                let answer = std::sync::Arc::new(tokio::sync::Notify::new());
                let list = |slug: &str| {
                    serde_json::json!({"models": [{"slug": slug, "visibility": "list"}]})
                };
                let (gate, fresh) = (answer.clone(), list("fresh"));
                let server = tokio::spawn(
                    axum::serve(
                        listener,
                        axum::Router::new().route(
                            "/models",
                            axum::routing::get(move || async move {
                                gate.notified().await;
                                axum::Json(fresh)
                            }),
                        ),
                    )
                    .into_future(),
                );
                let fixture = NamedAccounts::new(&url);
                let path = fixture.store.credential_path("one").unwrap();
                let identity = crate::codex_auth::load_credentials_at(&path)
                    .unwrap()
                    .unwrap()
                    .identity();
                let saved = crate::accounts::SavedModelList {
                    identity,
                    body: list("saved"),
                };
                fixture.store.save_model_list("one", &saved).unwrap();

                let manager = crate::agent::remote_config::ModelsManager::default();
                manager.load_subscription_models().await;
                assert!(manager.models().contains_key("chatgpt/saved"));

                let mut settled = std::pin::pin!(manager.subscription_models_settled());
                assert!(
                    futures::poll!(settled.as_mut()).is_pending(),
                    "a session must not decide on the old list"
                );
                answer.notify_one();
                settled.await;
                assert!(manager.models().contains_key("chatgpt/fresh"));
                assert!(!manager.models().contains_key("chatgpt/saved"));
                server.abort();
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn one_usable_account_is_still_checked_for_quota_when_the_user_has_more() {
    // WHY: the others were just left out, so a spent account would be picked blindly and fail on the first message.
    isolated(
        "agent::account_routing::tests::one_usable_account_is_still_checked_for_quota_when_the_user_has_more",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                use axum::{Json, Router, routing::get};
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}", listener.local_addr().unwrap());
                let server = tokio::spawn(axum::serve(listener, Router::new()
                    .route("/wham/usage", get(|| async { Json(serde_json::json!({"rate_limit": {"primary_window": {
                        "used_percent": 100, "limit_window_seconds": 3600, "reset_after_seconds": 3600,
                        "reset_at": Utc::now().timestamp() + 3600}}})) }))
                    .route("/wham/profiles/me", get(|| async { Json(serde_json::json!({})) }))).into_future());
                let mut fixture = NamedAccounts::new(&format!("{url}/v1"));
                let _backend = EnvGuard::set("GROK_CODEX_BACKEND_BASE_URL", &url);
                fixture.models.shift_remove("gpt-6.1-sol");
                fixture.store.logout("two", None).await.unwrap();
                std::fs::remove_file(fixture.store.credential_path("three").unwrap().with_file_name("quota.json")).unwrap();
                let error = select_startup_config(&fixture.base(), &fixture.models, false).await.expect_err("spent");
                assert!(no_route_text("x", &error).contains("three: quota used up, resets "), "{error}");
                server.abort();
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn a_model_the_user_put_in_auto_is_known_while_its_list_is_missing() {
    // WHY: a session asked for by that name must stop with a reason, not start on another account.
    isolated(
        "agent::account_routing::tests::a_model_the_user_put_in_auto_is_known_while_its_list_is_missing",
        || {
            let fixture = NamedAccounts::new("http://127.0.0.1:9");
            assert!(names_auto_model("gpt-6.1-sol"));
            assert!(!names_auto_model("retired-model"));
            fixture.routing(AutoStrategy::OrderedFirst, false);
            assert!(!names_auto_model("gpt-6.1-sol"));
        },
    );
}

#[test]
fn account_routing_claude_pair_quota_and_provider_specific_402() {
    let mut models = IndexMap::new();
    models.insert(
        "main".into(),
        ModelEntry::fallback(
            "claude-sonnet-5-5",
            &super::super::config::EndpointsConfig::default(),
        ),
    );
    models.insert(
        "worker".into(),
        ModelEntry::fallback(
            "claude-opus-5-5",
            &super::super::config::EndpointsConfig::default(),
        ),
    );
    let route = AccountRoute {
        account_id: "claude".into(),
        option_id: Some("pair".into()),
        main_model: "main".into(),
        worker_model: "worker".into(),
        worker: false,
        pinned: false,
        operation_id: None,
        worker_fallback_model: None,
        using_worker_fallback: false,
        worker_credential: Default::default(),
        failed_options: vec![],
    };
    let mut candidates = vec![(
        route,
        Some(QuotaSnapshot {
            account_id: "claude".into(),
            checked_at: Utc::now(),
            fetched_at: Some(Utc::now()),
            status: QuotaStatus::Available,
            remaining_percent: Some(80.0),
            detail: Some(serde_json::json!({"seven_day_opus":{"utilization":100}})),
        }),
    )];
    apply_model_quotas(&mut candidates, &models);
    assert!(
        rank_routes(candidates, AutoStrategy::OrderedFirst).is_empty(),
        "known zero Opus worker excludes the whole pair"
    );
    let mut info =
        distill_sampler::SamplingErrorInfo::from(&distill_sampling_types::SamplingError::Api {
            status: reqwest::StatusCode::PAYMENT_REQUIRED,
            message: "insufficient credits".into(),
            model_metadata: None,
            retry_after_secs: None,
            should_retry: None,
            error_code: None,
        });
    assert!(quota_fallback_eligible(&info, Provider::Openrouter));
    assert!(!quota_fallback_eligible(&info, Provider::Chatgpt));
    info.should_retry = Some(false);
    assert!(
        !quota_fallback_eligible(&info, Provider::Openrouter),
        "output veto wins over 402"
    );
    info.should_retry = None;
    info.status_code = Some(403);
    assert!(!quota_fallback_eligible(&info, Provider::Openrouter));
}

#[test]
#[serial_test::serial]
fn account_routing_reresolves_auto_route_after_identity_change() {
    crate::agent::account_routing::tests::isolated(
        "agent::account_routing::tests::account_routing_reresolves_auto_route_after_identity_change",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                let fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                let selected = select_startup_config(&fixture.base(), &fixture.models, false)
                    .await
                    .unwrap();
                // The account was signed in again: its stored anchor no longer matches.
                let mut stale = selected.clone();
                stale.extra_headers.insert(
                    "x-distill-codex-account-anchor".into(),
                    "old-identity".into(),
                );
                assert!(
                    restore_credentials(&fixture.store, &fixture.models, &mut stale.clone())
                        .await
                        .is_err()
                );

                // Auto must pick a route again instead of failing every retry.
                let mut auto = stale.clone();
                reresolve_or_block(&fixture.store, &fixture.models, &mut auto, true).await;
                assert!(
                    !auto
                        .extra_headers
                        .contains_key("x-distill-account-unavailable")
                );
                assert_eq!(
                    AccountRoute::read(&auto.extra_headers)
                        .unwrap()
                        .unwrap()
                        .account_id,
                    "one"
                );
                assert_ne!(
                    auto.extra_headers.get("x-distill-codex-account-anchor"),
                    Some(&"old-identity".to_string())
                );
                assert!(account_history_needs_portability(
                    &distill_sampling_types::SamplingConfig {
                        model: stale.model.clone(),
                        base_url: stale.base_url.clone(),
                        api_backend: stale.api_backend.clone(),
                        extra_headers: stale.extra_headers.clone(),
                        ..Default::default()
                    },
                    &auto
                ));

                // An explicit account choice keeps failing closed.
                let mut pinned = stale.clone();
                let mut route = AccountRoute::read(&pinned.extra_headers).unwrap().unwrap();
                route.pinned = true;
                route.write(&mut pinned).unwrap();
                reresolve_or_block(&fixture.store, &fixture.models, &mut pinned, true).await;
                assert!(
                    pinned
                        .extra_headers
                        .contains_key("x-distill-account-unavailable")
                );

                // A routing-locked delegate does not pick a new account either.
                let mut locked = stale.clone();
                reresolve_or_block(&fixture.store, &fixture.models, &mut locked, false).await;
                assert!(
                    locked
                        .extra_headers
                        .contains_key("x-distill-account-unavailable")
                );
            });
        },
    );
}

#[test]
#[serial_test::serial]
fn account_routing_resume_reselects_auto_when_saved_account_is_gone() {
    isolated(
        "agent::account_routing::tests::account_routing_resume_reselects_auto_when_saved_account_is_gone",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            tokio::task::LocalSet::new().block_on(&runtime, async {
                let fixture = NamedAccounts::new(crate::codex_auth::CODEX_INFERENCE_BASE_URL);
                let cwd = tempfile::tempdir().unwrap();
                let info = crate::session::info::Info {
                    id: agent_client_protocol::SessionId::new("resume-auto-route"),
                    cwd: cwd.path().to_string_lossy().into_owned(),
                };
                let auto = explicit_auto_config(&fixture.base(), &fixture.models)
                    .await
                    .unwrap();
                assert_eq!(
                    AccountRoute::read(&auto.extra_headers)
                        .unwrap()
                        .unwrap()
                        .account_id,
                    "one"
                );
                save_session_config(&info, &auto).unwrap();
                // A guest/remote Distill home loses the saved account's sign-in.
                std::fs::remove_file(fixture.store.credential_path("one").unwrap()).unwrap();
                assert!(load_session_config(&info, &fixture.models).await.is_err());

                let resumed = restore_session_config(&info, &fixture.base(), &fixture.models)
                    .await
                    .expect(
                        "a resumed Auto session must pick another Auto account, not fail the load",
                    )
                    .unwrap();
                let route = AccountRoute::read(&resumed.extra_headers).unwrap().unwrap();
                assert_eq!(route.account_id, "two");
                assert!(!route.pinned);
                assert_eq!(
                    resumed.bearer_resolver.unwrap().current_bearer().as_deref(),
                    Some("two-token")
                );

                // An explicitly chosen account keeps failing closed.
                let pinned = select_startup_config(
                    &SamplerConfig {
                        model: "gpt-6-luna".into(),
                        ..fixture.base()
                    },
                    &fixture.models,
                    true,
                )
                .await
                .unwrap();
                save_session_config(&info, &pinned).unwrap();
                let pinned_account = AccountRoute::read(&pinned.extra_headers)
                    .unwrap()
                    .unwrap()
                    .account_id;
                std::fs::remove_file(fixture.store.credential_path(&pinned_account).unwrap())
                    .unwrap();
                assert!(
                    restore_session_config(&info, &fixture.base(), &fixture.models)
                        .await
                        .is_err(),
                    "an explicit account never silently moves to another account"
                );
            });
        },
    );
}

// Modified for Distill by Samuel Fajreldines, 2026.
//! The signed-in ChatGPT account's model catalog and per-model effort menus.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::Context;
use distill_sampling_types::{
    ApiBackend, ReasoningEffort, ReasoningEffortOption, ReasoningSummary,
};
use indexmap::IndexMap;
use parking_lot::RwLock;
use serde::Deserialize;

use crate::accounts::{AccountStore, SavedModelList};
use crate::agent::config::{ModelEntry, ModelInfo};
use crate::codex_auth::{self, CodexAuthIdentity};

struct Catalog {
    identity: CodexAuthIdentity,
    base_url: String,
    /// `None` for a list restored from an earlier process: it stands only until the provider has been asked.
    fetched_at: Option<Instant>,
    models: IndexMap<String, ModelEntry>,
}

static CATALOG: LazyLock<RwLock<Option<Catalog>>> = LazyLock::new(|| RwLock::new(None));
static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn catalog_accounts(store: &AccountStore) -> anyhow::Result<Vec<(String, std::path::PathBuf)>> {
    Ok(store
        .list()?
        .into_iter()
        .filter(|account| account.provider == crate::accounts::Provider::Chatgpt)
        .filter_map(|account| {
            let path = store.credential_path(&account.id).ok()?;
            Some((account.id, path))
        })
        .collect())
}

pub(crate) fn cached_models() -> IndexMap<String, ModelEntry> {
    let accounts = catalog_accounts(&AccountStore::default()).unwrap_or_default();
    CATALOG
        .read()
        .as_ref()
        .filter(|catalog| {
            catalog.base_url == codex_auth::inference_base_url()
                && accounts.iter().any(|(_, path)| {
                    codex_auth::load_credentials_at(path)
                        .ok()
                        .flatten()
                        .is_some_and(|credentials| catalog.identity == credentials.identity())
                })
        })
        .map(|catalog| catalog.models.clone())
        .unwrap_or_default()
}

/// Offers the list the first signed-in account returned to an earlier process, without asking the provider.
/// `false` when an account is signed in and no such list exists, so only [`refresh`] can tell its models.
pub(crate) fn restore_saved() -> bool {
    if !cached_models().is_empty() {
        return true;
    }
    let store = AccountStore::default();
    let Ok(accounts) = catalog_accounts(&store) else {
        return false;
    };
    let signed_in = accounts.iter().find_map(|(id, path)| {
        let credentials = codex_auth::load_credentials_at(path).ok().flatten()?;
        Some((id, credentials.identity()))
    });
    let Some((id, identity)) = signed_in else {
        return true;
    };
    let base_url = codex_auth::inference_base_url();
    let Some(models) = store
        .saved_model_list(id, &identity)
        .and_then(|body| convert_list(body, &base_url).ok())
        .filter(|models| !models.is_empty())
    else {
        return false;
    };
    *CATALOG.write() = Some(Catalog {
        identity,
        base_url,
        fetched_at: None,
        models,
    });
    true
}

/// Account-scoped, short-lived memory cache. Never writes into the Grok catalog. When the provider cannot be
/// asked, a still-connected account keeps the last list it returned; one the provider refused does not.
pub(crate) async fn refresh() -> anyhow::Result<()> {
    let _refresh = REFRESH.lock().await;
    let base_url = codex_auth::inference_base_url();
    let store = AccountStore::default();
    let accounts = catalog_accounts(&store)?;
    let mut last_error = None;
    let mut refused = Vec::new();
    for (id, path) in &accounts {
        let credentials = match codex_auth::fresh_credentials_at(path).await {
            Ok(Some(credentials)) => credentials,
            Ok(None) => continue,
            Err(error) => {
                let unreachable = crate::claude_models::provider_unreachable(&error);
                last_error = Some(error);
                if unreachable {
                    break;
                }
                refused.push(id);
                continue;
            }
        };
        let identity = credentials.identity();
        if CATALOG.read().as_ref().is_some_and(|catalog| {
            catalog.identity == identity
                && catalog.base_url == base_url
                && catalog
                    .fetched_at
                    .is_some_and(|at| at.elapsed() < Duration::from_secs(300))
        }) {
            return Ok(());
        }
        let (models, body) = match fetch_models(&base_url, &credentials).await {
            Ok(list) => list,
            Err(error) => {
                let unreachable = crate::claude_models::provider_unreachable(&error);
                if crate::claude_models::login_refused(&error) {
                    refused.push(id);
                }
                last_error = Some(error);
                if unreachable {
                    break;
                }
                continue;
            }
        };
        // A login/logout during discovery must not publish another account's models.
        if codex_auth::load_credentials_at(path)
            .ok()
            .flatten()
            .is_some_and(|current| current.identity() == identity)
            && base_url == codex_auth::inference_base_url()
        {
            if identity.names_account() && !models.is_empty() {
                let identity = identity.clone();
                let _ = store.save_model_list(id, &SavedModelList { identity, body });
            }
            *CATALOG.write() = Some(Catalog {
                identity,
                base_url,
                fetched_at: Some(Instant::now()),
                models,
            });
            return Ok(());
        }
    }
    let mut unanswered = accounts
        .iter()
        .filter(|(id, _)| last_error.is_some() && !refused.contains(&id))
        .filter_map(|(id, path)| {
            let credentials = codex_auth::load_credentials_at(path).ok().flatten()?;
            Some((id, credentials.identity()))
        });
    let in_memory = CATALOG
        .read()
        .as_ref()
        .filter(|catalog| catalog.base_url == base_url && catalog.fetched_at.is_some())
        .map(|catalog| catalog.identity.clone());
    if !unanswered
        .clone()
        .any(|(_, identity)| Some(identity) == in_memory)
        && let Some((identity, models)) = unanswered.find_map(|(id, identity)| {
            let body = store.saved_model_list(id, &identity)?;
            Some((identity, convert_list(body, &base_url).ok()?))
        })
    {
        *CATALOG.write() = Some(Catalog {
            identity,
            base_url,
            fetched_at: Some(Instant::now()),
            models,
        });
    }
    if let Some(error) = last_error {
        CATALOG
            .write()
            .take_if(|catalog| catalog.fetched_at.is_none());
        return Err(error);
    }
    *CATALOG.write() = None;
    Ok(())
}

/// The account's models and the list as received.
async fn fetch_models(
    base_url: &str,
    credentials: &codex_auth::CodexCredentials,
) -> anyhow::Result<(IndexMap<String, ModelEntry>, serde_json::Value)> {
    let version = codex_auth::codex_client_version();
    let mut request = reqwest::Client::new()
        .get(format!("{}/models", base_url.trim_end_matches('/')))
        .query(&[("client_version", &version)])
        .timeout(Duration::from_secs(5))
        .bearer_auth(&credentials.access_token)
        .header("originator", codex_auth::CODEX_ORIGINATOR)
        .header("version", &version)
        .header(
            reqwest::header::USER_AGENT,
            format!("{}/{version}", codex_auth::CODEX_ORIGINATOR),
        );
    if let Some(account_id) = &credentials.account_id {
        request = request.header("ChatGPT-Account-ID", account_id);
    }
    if credentials.account_is_fedramp {
        request = request.header("X-OpenAI-Fedramp", "true");
    }
    let response = request
        .send()
        .await
        .context("Could not load ChatGPT models")?;
    let status = response.status();
    let body: serde_json::Value = response
        .error_for_status()
        .with_context(|| format!("ChatGPT models returned {status}"))?
        .json()
        .await
        .context("Invalid ChatGPT model catalog")?;
    Ok((convert_list(body.clone(), base_url)?, body))
}

fn convert_list(
    body: serde_json::Value,
    base_url: &str,
) -> anyhow::Result<IndexMap<String, ModelEntry>> {
    serde_json::from_value(body)
        .map(|wire| convert_models(wire, base_url))
        .context("Invalid ChatGPT model catalog")
}

#[derive(Deserialize)]
struct ModelsResponse {
    models: Vec<WireModel>,
}

#[derive(Deserialize)]
struct WireModel {
    slug: String,
    #[serde(default)]
    display_name: String,
    description: Option<String>,
    visibility: String,
    #[serde(default)]
    priority: i64,
    context_window: Option<u64>,
    max_context_window: Option<u64>,
    auto_compact_token_limit: Option<u64>,
    effective_context_window_percent: Option<u8>,
    default_reasoning_level: Option<ReasoningEffort>,
    #[serde(default)]
    supported_reasoning_levels: Vec<WireEffort>,
    default_reasoning_summary: Option<ReasoningSummary>,
}

#[derive(Deserialize)]
struct WireEffort {
    effort: String,
    description: Option<String>,
}

/// Split a `gpt-<version>-<family>` slug into its family and numeric version.
fn family_and_version(slug: &str) -> Option<(&str, Vec<u64>)> {
    let (version, family) = slug.strip_prefix("gpt-")?.rsplit_once('-')?;
    if family.is_empty() || !family.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    let version = version
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some((family, version))
}

fn version_is_newer(candidate: &[u64], current: &[u64]) -> bool {
    let len = candidate.len().max(current.len());
    for index in 0..len {
        let candidate = candidate.get(index).copied().unwrap_or(0);
        let current = current.get(index).copied().unwrap_or(0);
        if candidate != current {
            return candidate > current;
        }
    }
    false
}

fn convert_models(mut response: ModelsResponse, base_url: &str) -> IndexMap<String, ModelEntry> {
    response.models.sort_by_key(|model| model.priority);
    let mut models: IndexMap<String, ModelEntry> = response
        .models
        .into_iter()
        .filter(|model| !model.slug.trim().is_empty())
        .map(|model| {
            let key = format!("chatgpt/{}", model.slug);
            let mut efforts: Vec<ReasoningEffortOption> = model
                .supported_reasoning_levels
                .into_iter()
                .filter_map(|level| {
                    let value = level.effort.parse().ok()?;
                    Some(ReasoningEffortOption {
                        id: level.effort.clone(),
                        value,
                        label: level.effort,
                        description: level.description,
                        default: Some(value) == model.default_reasoning_level,
                    })
                })
                .collect();
            if !efforts.iter().any(|option| option.default)
                && let Some(first) = efforts.first_mut()
            {
                first.default = true;
            }
            let name = if model.display_name.trim().is_empty() {
                &model.slug
            } else {
                &model.display_name
            };
            let mut info = ModelInfo {
                id: Some(key.clone()),
                model: model.slug.clone(),
                name: Some(format!("{name} (ChatGPT)")),
                description: model.description,
                base_url: base_url.to_owned(),
                api_backend: ApiBackend::Responses,
                hidden: model.visibility != "list",
                supports_reasoning_effort: !efforts.is_empty(),
                reasoning_effort: efforts
                    .iter()
                    .find(|option| option.default)
                    .map(|option| option.value),
                reasoning_efforts: efforts,
                reasoning_summary: model.default_reasoning_summary,
                ..Default::default()
            };
            // The account catalog distinguishes the default window from the
            // maximum supported override. Use the latter without guessing from
            // a model name or the public API catalog.
            if let Some(window) = model
                .max_context_window
                .and_then(std::num::NonZeroU64::new)
                .or_else(|| model.context_window.and_then(std::num::NonZeroU64::new))
            {
                info.context_window = window;
                // Codex compacts at at most 90% of the configured window. Honor
                // a smaller provider threshold and usable-input margin as well.
                let percent = model.effective_context_window_percent.unwrap_or(95).min(90);
                info.auto_compact_threshold_percent =
                    Some(model.auto_compact_token_limit.map_or(percent, |limit| {
                        (limit.saturating_mul(100) / window.get()).min(u64::from(percent)) as u8
                    }));
            }
            (
                key,
                ModelEntry {
                    info,
                    mtls_cert_dir: None,
                    api_key: None,
                    env_key: None,
                    auth_provider: None,
                    api_base_url: None,
                },
            )
        })
        .collect();

    // One `chatgpt/<family>-latest` alias per family, pointing at the newest
    // listed version so configs follow new releases without edits.
    let mut newest: HashMap<String, (Vec<u64>, ModelEntry)> = HashMap::new();
    for (key, entry) in &models {
        if entry.info.hidden {
            continue;
        }
        let Some(slug) = key.strip_prefix("chatgpt/") else {
            continue;
        };
        let Some((family, version)) = family_and_version(slug) else {
            continue;
        };
        let replace = newest
            .get(family)
            .is_none_or(|(current, _)| version_is_newer(&version, current));
        if replace {
            newest.insert(family.to_owned(), (version, entry.clone()));
        }
    }
    for (family, (_, mut entry)) in newest {
        let alias = format!("chatgpt/{family}-latest");
        if models.contains_key(&alias) {
            continue;
        }
        entry.info.id = Some(alias.clone());
        let original_name = entry
            .info
            .name
            .clone()
            .unwrap_or_else(|| entry.info.model.clone());
        entry.info.name = Some(format!("{original_name} (latest {family})"));
        entry.info.hidden = false;
        models.insert(alias, entry);
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::serial]
    fn account_catalog_skips_unusable_accounts_and_keeps_selected_identity() {
        crate::agent::account_routing::tests::isolated(
            "codex_models::tests::account_catalog_skips_unusable_accounts_and_keeps_selected_identity",
            || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        use axum::{Json, Router, http::HeaderMap, routing::get};
                        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                        let url = format!("http://{}", listener.local_addr().unwrap());
                        let server = tokio::spawn(async move {
                            axum::serve(listener, Router::new().route("/models", get(|headers: HeaderMap| async move {
                                assert_eq!(headers["authorization"], "Bearer three-token");
                                assert_eq!(headers["chatgpt-account-id"], "wire-three");
                                Json(serde_json::json!({"models": [{"slug": "healthy", "visibility": "list"}]}))
                            }))).await.unwrap();
                        });
                        let fixture = crate::agent::account_routing::tests::NamedAccounts::new(&url);
                        std::fs::write(fixture.store.credential_path("one").unwrap(), "unreadable JSON").unwrap();
                        let expired_path = fixture.store.credential_path("two").unwrap();
                        let mut expired: serde_json::Value = serde_json::from_slice(&std::fs::read(&expired_path).unwrap()).unwrap();
                        expired["last_refresh"] = serde_json::Value::Null;
                        expired["tokens"]["refresh_token"] = serde_json::json!("");
                        std::fs::write(expired_path, serde_json::to_vec(&expired).unwrap()).unwrap();

                        refresh().await.unwrap();
                        assert!(cached_models().contains_key("chatgpt/healthy"));
                        fixture.store.logout("three", None).await.unwrap();
                        assert!(cached_models().is_empty(), "cache must remain bound to its live account");
                        server.abort();
                    });
            },
        );
    }

    #[test]
    fn account_catalog_preserves_visibility_routing_and_per_model_efforts() {
        let response = serde_json::from_value(serde_json::json!({"models": [
            {"slug":"gpt-test", "display_name":"GPT Test", "visibility":"list", "context_window":272000,
             "default_reasoning_level":"medium", "default_reasoning_summary":"none",
             "supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"max"},{"effort":"ultra"}]},
            {"slug":"internal-review", "visibility":"hide", "supported_reasoning_levels":[{"effort":"high"}]}
        ]})).unwrap();
        let models = convert_models(response, codex_auth::CODEX_INFERENCE_BASE_URL);
        let model = &models["chatgpt/gpt-test"].info;
        assert!(!model.hidden);
        assert_eq!(model.model, "gpt-test");
        assert_eq!(model.api_backend, ApiBackend::Responses);
        assert_eq!(model.context_window.get(), 272000);
        assert_eq!(model.reasoning_effort, Some(ReasoningEffort::Medium));
        assert_eq!(model.reasoning_summary, Some(ReasoningSummary::None));
        assert_eq!(
            model
                .reasoning_efforts
                .iter()
                .map(|option| option.value)
                .collect::<Vec<_>>(),
            vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::Max,
                ReasoningEffort::Ultra
            ]
        );
        assert!(models["chatgpt/internal-review"].info.hidden);
        assert_eq!(
            models["chatgpt/internal-review"]
                .info
                .reasoning_efforts
                .len(),
            1
        );
    }

    #[test]
    fn account_catalog_exposes_newest_listed_family_aliases() {
        let response = serde_json::from_value(serde_json::json!({"models": [
            {"slug":"gpt-6-astra", "visibility":"list"},
            {"slug":"gpt-6.2-astra", "visibility":"list"},
            {"slug":"gpt-6.3-astra", "visibility":"list"},
            {"slug":"gpt-6.2-sol", "visibility":"list"},
            {"slug":"gpt-6-luna", "visibility":"list"},
            {"slug":"gpt-6.4-astra", "visibility":"hide"}
        ]}))
        .unwrap();
        let models = convert_models(response, codex_auth::CODEX_INFERENCE_BASE_URL);

        assert_eq!(models["chatgpt/astra-latest"].info.model, "gpt-6.3-astra");
        assert_eq!(
            models["chatgpt/astra-latest"].info.id.as_deref(),
            Some("chatgpt/astra-latest")
        );
        assert_eq!(models["chatgpt/sol-latest"].info.model, "gpt-6.2-sol");
        assert_eq!(models["chatgpt/luna-latest"].info.model, "gpt-6-luna");
    }

    #[test]
    fn account_catalog_preserves_new_codex_model_ids() {
        let response = serde_json::from_value(serde_json::json!({"models": [
            {"slug":"gpt-6.2-sol", "visibility":"list"},
            {"slug":"gpt-6.2-astra", "visibility":"list"},
            {"slug":"gpt-6.3-astra", "visibility":"list"}
        ]}))
        .unwrap();
        let models = convert_models(response, codex_auth::CODEX_INFERENCE_BASE_URL);

        assert!(models.contains_key("chatgpt/gpt-6.2-sol"));
        assert!(models.contains_key("chatgpt/gpt-6.2-astra"));
        assert!(models.contains_key("chatgpt/gpt-6.3-astra"));
        assert_eq!(models["chatgpt/gpt-6.2-sol"].info.model, "gpt-6.2-sol");
        assert_eq!(models["chatgpt/gpt-6.2-astra"].info.model, "gpt-6.2-astra");
        assert_eq!(models["chatgpt/gpt-6.3-astra"].info.model, "gpt-6.3-astra");
    }

    #[test]
    fn account_catalog_uses_supported_maximum_and_codex_compaction_margin() {
        let response = serde_json::from_value(serde_json::json!({"models": [
            {"slug":"large", "visibility":"list", "context_window":272000,
             "max_context_window":872000, "effective_context_window_percent":95},
            {"slug":"standard", "visibility":"list", "context_window":272000},
            {"slug":"limited", "visibility":"list", "context_window":400000,
             "max_context_window":0, "auto_compact_token_limit":320000}
        ]}))
        .unwrap();
        let models = convert_models(response, codex_auth::CODEX_INFERENCE_BASE_URL);
        for (name, window, threshold) in [
            ("large", 872_000, 90),
            ("standard", 272_000, 90),
            ("limited", 400_000, 80),
        ] {
            let info = &models[&format!("chatgpt/{name}")].info;
            assert_eq!(info.context_window.get(), window);
            assert_eq!(info.auto_compact_threshold_percent, Some(threshold));
        }
    }
}

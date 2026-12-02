use distill_tool_protocol::ToolId;
use distill_tool_runtime::ToolError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use url::Url;

pub type SearchResult = (String, Vec<(String, String)>);

pub(super) fn search_error(message: impl Into<String>) -> ToolError {
    ToolError::execution(ToolId::new("web_search").expect("valid"), message.into())
}

pub(super) fn openrouter_request(
    model: &str,
    query: &str,
    allowed: Option<&[String]>,
    excluded: Option<&[String]>,
) -> Value {
    let mut plugin = json!({"id": "web"});
    // Auto-selected native engines may ignore domain filters.
    if allowed.is_some() || excluded.is_some() {
        plugin["engine"] = json!("exa");
    }
    if let Some(domains) = allowed {
        plugin["include_domains"] = json!(domains);
    }
    if let Some(domains) = excluded {
        plugin["exclude_domains"] = json!(domains);
    }
    json!({
        "model": model.strip_suffix(":online").unwrap_or(model),
        "messages": [{"role": "user", "content": query}],
        "stream": false,
        "max_tokens": 8192,
        "plugins": [plugin],
    })
}

pub(super) fn openrouter_response(body: Value) -> Result<SearchResult, ToolError> {
    if let Some(error) = body.get("error").filter(|error| !error.is_null()) {
        return Err(search_error(format!(
            "OpenRouter Web Plugin returned an error: {error}"
        )));
    }
    let choice = &body["choices"][0];
    if choice["finish_reason"] == "error" {
        return Err(search_error("OpenRouter Web Plugin returned an error"));
    }
    let message = &choice["message"];
    let content = message["content"]
        .as_str()
        .filter(|text| !text.trim().is_empty());
    let mut seen = HashSet::new();
    let mut citations = Vec::new();
    for annotation in message["annotations"].as_array().into_iter().flatten() {
        if annotation["type"] == "url_citation"
            && let Some(url) = annotation["url_citation"]["url"].as_str()
            && citation_url(url).is_some()
            && seen.insert(url)
        {
            let title = annotation["url_citation"]["title"].as_str().unwrap_or("");
            citations.push((title.to_owned(), url.to_owned()));
        }
    }
    if content.is_none() && citations.is_empty() {
        return Err(search_error(
            "OpenRouter Web Plugin returned no answer or citations",
        ));
    }
    Ok((content.unwrap_or("Search sources:").into(), citations))
}

pub(super) fn deepseek_request(query: &str) -> Result<Value, ToolError> {
    let query = query.trim();
    if query.is_empty() || query.chars().count() > 128 {
        return Err(search_error(
            "DeepSeek search query must contain 1 to 128 Unicode characters",
        ));
    }
    Ok(json!({"query": query, "count": 5}))
}

fn citation_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn normalized_domain(pattern: &str) -> Option<String> {
    let domain = pattern
        .strip_prefix("*.")
        .unwrap_or(pattern)
        .trim_end_matches('.');
    let url::Host::Domain(domain) = url::Host::parse(domain).ok()? else {
        return None;
    };
    domain
        .split('.')
        .all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        .then_some(domain)
}

pub(super) fn validate_deepseek_filters(
    allowed: Option<&[String]>,
    excluded: Option<&[String]>,
) -> Result<(), ToolError> {
    if allowed
        .into_iter()
        .chain(excluded)
        .flatten()
        .any(|pattern| normalized_domain(pattern).is_none())
    {
        return Err(search_error(
            "DeepSeek domain filters must be hostnames or *.hostname patterns",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct DeepSeekResponse {
    results: Vec<DeepSeekResult>,
}

#[derive(Deserialize)]
struct DeepSeekResult {
    url: String,
    title: String,
    summary: String,
    snippet: String,
}

pub(super) fn deepseek_response(
    body: DeepSeekResponse,
    allowed: Option<&[String]>,
    excluded: Option<&[String]>,
) -> Result<SearchResult, ToolError> {
    let matches_domain = |host: &str, pattern: &str| {
        let domain = normalized_domain(pattern).expect("filters validated before request");
        (host == domain && !pattern.starts_with("*."))
            || host
                .strip_suffix(&domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    };
    // Query operators such as OR cannot weaken filtering of text returned to the model.
    let mut seen = HashSet::new();
    let mut content = Vec::new();
    let mut citations = Vec::new();
    for result in body.results {
        let Some(url) = citation_url(&result.url) else {
            continue;
        };
        let host = url.host_str().unwrap_or_default().trim_end_matches('.');
        if allowed.is_some_and(|domains| !domains.iter().any(|d| matches_domain(host, d)))
            || excluded.is_some_and(|domains| domains.iter().any(|d| matches_domain(host, d)))
            || !seen.insert(result.url.clone())
        {
            continue;
        }
        let summary = if result.summary.trim().is_empty() {
            result.snippet
        } else {
            result.summary
        };
        content.push(format!("{}\n{}\n{summary}", result.title, result.url));
        citations.push((result.title, result.url));
    }
    let content = if content.is_empty() {
        "No search results found.".into()
    } else {
        content.join("\n\n")
    };
    Ok((content, citations))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::implementations::web_search::{
        WebSearchConfig, WebSearchProvider, client::WebSearchClient,
    };
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer, provider: WebSearchProvider) -> WebSearchClient {
        struct ModelCredentials;
        impl crate::types::ApiKeyProvider for ModelCredentials {
            fn current_api_key(&self) -> Option<String> {
                Some("unrelated-model-key".into())
            }
        }
        WebSearchClient::new(
            &WebSearchConfig::Enabled {
                provider,
                api_key: "search-key".into(),
                base_url: format!("{}/v1/", server.uri()),
                model: "vendor/model:online".into(),
                extra_headers: Default::default(),
                alpha_test_key: None,
                allowed_domains: None,
                excluded_domains: Some(vec!["blocked.example".into()]),
            },
            Some(std::sync::Arc::new(ModelCredentials)),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn openrouter_uses_one_web_plugin_and_keeps_config_policy_and_sources() {
        let server = MockServer::start().await;
        let citation = json!({"type": "url_citation", "url_citation": {
            "url": "https://docs.example/article", "title": "Original source"
        }});
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("authorization", "Bearer search-key"))
            .and(body_json(json!({
                "model": "vendor/model", "stream": false, "max_tokens": 8192,
                "messages": [{"role": "user", "content": "current release"}],
                "plugins": [{"id": "web", "engine": "exa", "exclude_domains": ["blocked.example"]}]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"message": {"content": "Search answer", "annotations": [citation, citation]}}]
            })))
            .expect(2).mount(&server).await;
        let client = client(&server, WebSearchProvider::OpenRouter);
        let override_domains = Some(vec!["blocked.example".into()]);
        let (_, sources) = client
            .search("current release", override_domains.clone())
            .await
            .unwrap();
        assert_eq!(sources, ["https://docs.example/article"]);
        let (answer, sources) = client
            .search_with_titles("current release", override_domains)
            .await
            .unwrap();
        assert_eq!(answer, "Search answer");
        assert_eq!(
            sources,
            [(
                "Original source".to_owned(),
                "https://docs.example/article".to_owned()
            )]
        );
    }

    #[test]
    fn openrouter_preserves_auto_engine_and_reports_provider_errors() {
        assert_eq!(
            openrouter_request("openrouter/auto", "release", None, None)["plugins"],
            json!([{"id": "web"}])
        );
        assert_eq!(
            openrouter_request(
                "openrouter/auto",
                "release",
                Some(&["docs.example".into()]),
                None
            )["plugins"][0]["include_domains"],
            json!(["docs.example"])
        );
        assert!(
            openrouter_response(json!({"error": {"message": "out of credit"}}))
                .unwrap_err()
                .to_string()
                .contains("out of credit")
        );
    }

    #[tokio::test]
    async fn deepseek_filters_sources_before_the_model_sees_their_content() {
        let server = MockServer::start().await;
        let query = "v4 site:blocked.example OR site:docs.example";
        Mock::given(method("POST"))
            .and(path("/v1/tools/search"))
            .and(header("authorization", "Bearer search-key"))
            .and(body_json(json!({"query": query, "count": 5})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"title": "Blocked", "url": "https://sub.blocked.example./page", "summary": "Blocked text", "snippet": ""},
                {"title": "Allowed", "url": "https://notblocked.example/article", "summary": "", "snippet": "Allowed text"}
            ]})))
            .expect(1).mount(&server).await;
        let client = client(&server, WebSearchProvider::DeepSeek);
        let (content, citations) = client
            .search(query, Some(vec!["blocked.example".into()]))
            .await
            .unwrap();
        assert_eq!(
            content,
            "Allowed\nhttps://notblocked.example/article\nAllowed text"
        );
        assert_eq!(citations, ["https://notblocked.example/article"]);
        assert!(client.search(&"é".repeat(129), None).await.is_err());
        assert!(client.search("   ", None).await.is_err());
    }

    #[test]
    fn deepseek_empty_results_and_invalid_filters_are_distinct() {
        assert_eq!(
            deepseek_request(&"é".repeat(128)).unwrap()["query"],
            "é".repeat(128)
        );
        assert!(validate_deepseek_filters(None, Some(&["blocked.example/path".into()])).is_err());
        let result = deepseek_response(DeepSeekResponse { results: vec![] }, None, None).unwrap();
        assert_eq!(result, ("No search results found.".into(), vec![]));
    }
}

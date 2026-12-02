use serde::Deserialize;
use serde_json::json;
use url::Url;

use super::error::WebFetchError;

pub(super) const ENDPOINT: &str = "https://api.deepseek.com/v1/tools/fetch";
pub(super) const MAX_URL_LENGTH: usize = 8192;

pub(super) async fn fetch(
    client: &reqwest::Client,
    endpoint: &str,
    key: &str,
    url: &Url,
    max_bytes: usize,
) -> Result<Vec<u8>, WebFetchError> {
    #[derive(Deserialize)]
    struct Page {
        content: String,
    }

    let mut response = client
        .post(endpoint)
        .bearer_auth(key)
        .json(&json!({"url": url.as_str()}))
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        return Err(WebFetchError::DeepSeek(format!("HTTP {status}")));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(WebFetchError::ResponseTooLarge { max: max_bytes });
        }
        bytes.extend_from_slice(&chunk);
    }
    let page: Page = serde_json::from_slice(&bytes)
        .map_err(|e| WebFetchError::DeepSeek(format!("invalid response: {e}")))?;
    if page.content.trim().is_empty() {
        return Err(WebFetchError::DeepSeek("no page content returned".into()));
    }
    Ok(page.content.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn deepseek_fetch_reports_http_error_instead_of_rendering_it_as_a_page() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(403).set_body_json(json!({"error": {"message": "blocked"}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let url = Url::parse("https://docs.example/page").unwrap();
        let error = fetch(&reqwest::Client::new(), &server.uri(), "key", &url, 1024)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("403"));
    }
}

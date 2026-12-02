# Web search and page fetching

Distill's `web_search` and `web_fetch` tools can use external providers independently of the model used for the conversation. Provider changes apply to new sessions. Without a provider setting, Distill keeps its existing behavior.

## OpenRouter Web Plugin

In your Distill `config.toml`:

```toml
[toolset.web_search]
provider = "openrouter"
# model = "openrouter/auto"  # Default; replace with an OpenRouter model ID if needed.
```

Set `OPENROUTER_API_KEY` or run `distill login --openrouter`. Distill sends each tool query to OpenRouter with the `web` plugin and returns the answer and citation URLs. When `allowed_domains` or `excluded_domains` is set, Distill uses the Exa engine so the plugin honors the filters. OpenRouter charges for web search even on free models. See the [OpenRouter Web Plugin guide](https://openrouter.ai/docs/guides/features/plugins/web-search).

## DeepSeek Search & Fetch

In your Distill `config.toml`, select either or both tools:

```toml
[toolset.web_search]
provider = "deepseek"

[features]
web_fetch = true

[toolset.web_fetch]
provider = "deepseek"
```

Set `DEEPSEEK_API_KEY`. Search sends queries of up to 128 Unicode characters and returns up to five results with links. Native DeepSeek query operators such as `site:` work. Distill applies configured `allowed_domains` or `excluded_domains` to the returned results before showing them to the model, so filters can reduce the result count. These lists accept hostnames or `*.hostname` patterns.

Fetch uses the existing `features.web_fetch` gate. It sends public page URLs of up to 8,192 characters to DeepSeek and returns Markdown. URL fragments are removed before sending. It does not use local addresses or a configured `web_fetch` egress proxy. DeepSeek may follow redirects without reporting the final URL, so Distill does not preapprove these requests using the normal fetch allowlist. The existing permission mode still applies. Set `GROK_WEB_FETCH=0` to disable page fetching. The global web-search kill switch still disables both tools.

DeepSeek charges for successful requests that return results. See the [DeepSeek Search & Fetch guide](https://api-docs.deepseek.com/guides/search/).

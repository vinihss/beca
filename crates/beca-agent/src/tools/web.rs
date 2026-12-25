use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::truncate;
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_FETCH_BYTES: u64 = 512 * 1024;
const MAX_FETCH_TEXT: usize = 24 * 1024;
const MAX_SNIPPET_CHARS: usize = 400;

pub struct WebFetchTool {
    pub timeout_secs: u64,
}

impl Tool for WebFetchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_fetch".into(),
            description: "Fetches a URL over HTTP(S) and returns its readable text (truncated)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "HTTP(S) URL"}
                },
                "required": ["url"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(url) = args
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
        else {
            return ToolOutput::error(
                "missing or invalid url (must start with http:// or https://)",
            );
        };
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(self.timeout_secs.clamp(5, 120)))
            .build();
        let response = match agent
            .get(url)
            .set(
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64) beca-agent/0.1",
            )
            .call()
        {
            Ok(response) => response,
            Err(error) => return ToolOutput::error(format!("fetch failed: {error}")),
        };
        let status = response.status();
        let content_type = response.header("content-type").unwrap_or("").to_string();
        let mut body = String::new();
        let mut reader = response.into_reader().take(MAX_FETCH_BYTES);
        let mut bytes = Vec::new();
        if let Err(error) = reader.read_to_end(&mut bytes) {
            return ToolOutput::error(format!("read failed: {error}"));
        }
        body.push_str(&String::from_utf8_lossy(&bytes));
        let text = if content_type.contains("html") || body.trim_start().starts_with('<') {
            html_to_text(&body)
        } else {
            body.trim().to_string()
        };
        let text = truncate(&text, MAX_FETCH_TEXT);
        ToolOutput::ok(format!("status: {status}\n\n{text}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Provider {
    Firecrawl,
    Brave,
    Tavily,
    Searxng,
    DuckDuckGo,
}

impl Provider {
    fn label(self) -> &'static str {
        match self {
            Provider::Firecrawl => "firecrawl",
            Provider::Brave => "brave",
            Provider::Tavily => "tavily",
            Provider::Searxng => "searxng",
            Provider::DuckDuckGo => "duckduckgo",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SearchHit {
    title: String,
    url: String,
    snippet: String,
}

pub struct WebSearchTool {
    pub timeout_secs: u64,
    provider: Provider,
    api_key: String,
    searxng_url: String,
    max_results: usize,
}

impl WebSearchTool {
    pub fn from_config(cfg: &beca_core::config::AiToolsConfig) -> Self {
        let explicit_key = resolve_secret(
            &cfg.web_search_api_key,
            &cfg.web_search_api_key_env,
            &cfg.web_search_api_key_file,
        );
        let requested = cfg.web_search_provider.trim().to_lowercase();
        let provider = match requested.as_str() {
            "firecrawl" => Provider::Firecrawl,
            "brave" => Provider::Brave,
            "tavily" => Provider::Tavily,
            "searxng" => Provider::Searxng,
            "duckduckgo" | "ddg" => Provider::DuckDuckGo,
            _ => {
                if !cfg.firecrawl_api_key.trim().is_empty()
                    || env_nonempty("FIRECRAWL_API_KEY").is_some()
                {
                    Provider::Firecrawl
                } else if !cfg.searxng_url.trim().is_empty() {
                    Provider::Searxng
                } else if env_nonempty("BRAVE_API_KEY").is_some() {
                    Provider::Brave
                } else if env_nonempty("TAVILY_API_KEY").is_some() {
                    Provider::Tavily
                } else if !explicit_key.is_empty() {
                    Provider::Firecrawl
                } else {
                    Provider::DuckDuckGo
                }
            }
        };
        let key = if !explicit_key.is_empty() {
            explicit_key
        } else {
            match provider {
                Provider::Firecrawl => {
                    let legacy = cfg.firecrawl_api_key.trim();
                    if legacy.is_empty() {
                        env_nonempty("FIRECRAWL_API_KEY").unwrap_or_default()
                    } else {
                        legacy.to_string()
                    }
                }
                Provider::Brave => env_nonempty("BRAVE_API_KEY").unwrap_or_default(),
                Provider::Tavily => env_nonempty("TAVILY_API_KEY").unwrap_or_default(),
                Provider::Searxng | Provider::DuckDuckGo => String::new(),
            }
        };
        Self {
            timeout_secs: cfg.shell_timeout_secs.clamp(5, 120),
            provider,
            api_key: key,
            searxng_url: cfg.searxng_url.trim().trim_end_matches('/').to_string(),
            max_results: cfg.web_max_results.clamp(1, 10),
        }
    }

    fn agent(&self) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(self.timeout_secs.clamp(5, 120)))
            .build()
    }

    fn search(&self, query: &str) -> Result<String, String> {
        let hits = match self.provider {
            Provider::Firecrawl => self.search_firecrawl(query)?,
            Provider::Brave => self.search_brave(query)?,
            Provider::Tavily => self.search_tavily(query)?,
            Provider::Searxng => self.search_searxng(query)?,
            Provider::DuckDuckGo => self.search_duckduckgo(query)?,
        };
        if hits.is_empty() {
            return Ok(format!(
                "No results for {query:?} (provider: {}).",
                self.provider.label()
            ));
        }
        let mut out = format!("provider: {}\n", self.provider.label());
        for (index, hit) in hits.iter().take(self.max_results).enumerate() {
            out.push_str(&format!(
                "{}. {}\n   {}\n",
                index + 1,
                hit.title.trim(),
                hit.url.trim()
            ));
            let snippet = hit.snippet.trim();
            if !snippet.is_empty() {
                out.push_str(&format!("   {snippet}\n"));
            }
        }
        Ok(out.trim_end().to_string())
    }

    fn require_key(&self, env_name: &str) -> Result<(), String> {
        if self.api_key.trim().is_empty() {
            return Err(format!(
                "web_search provider {} requires an API key (configure modules.ai.tools.web_search_api_key, web_search_api_key_env/file or {env_name})",
                self.provider.label()
            ));
        }
        Ok(())
    }

    fn search_firecrawl(&self, query: &str) -> Result<Vec<SearchHit>, String> {
        self.require_key("FIRECRAWL_API_KEY")?;
        let response = self
            .agent()
            .post("https://api.firecrawl.dev/v1/search")
            .set("Authorization", &format!("Bearer {}", self.api_key.trim()))
            .set("Content-Type", "application/json")
            .send_string(&json!({"query": query, "limit": self.max_results}).to_string())
            .map_err(|error| format!("firecrawl search failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("firecrawl read failed: {error}"))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("firecrawl invalid JSON: {error}"))?;
        Ok(parse_firecrawl(&value, self.max_results))
    }

    fn search_brave(&self, query: &str) -> Result<Vec<SearchHit>, String> {
        self.require_key("BRAVE_API_KEY")?;
        let response = self
            .agent()
            .get("https://api.search.brave.com/res/v1/web/search")
            .query("q", query)
            .query("count", &self.max_results.to_string())
            .set("Accept", "application/json")
            .set("X-Subscription-Token", self.api_key.trim())
            .call()
            .map_err(|error| format!("brave search failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("brave read failed: {error}"))?;
        let value: Value =
            serde_json::from_str(&text).map_err(|error| format!("brave invalid JSON: {error}"))?;
        Ok(parse_brave(&value, self.max_results))
    }

    fn search_tavily(&self, query: &str) -> Result<Vec<SearchHit>, String> {
        self.require_key("TAVILY_API_KEY")?;
        let response = self
            .agent()
            .post("https://api.tavily.com/search")
            .set("Authorization", &format!("Bearer {}", self.api_key.trim()))
            .set("Content-Type", "application/json")
            .send_string(
                &json!({
                    "query": query,
                    "max_results": self.max_results,
                    "search_depth": "basic"
                })
                .to_string(),
            )
            .map_err(|error| format!("tavily search failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("tavily read failed: {error}"))?;
        let value: Value =
            serde_json::from_str(&text).map_err(|error| format!("tavily invalid JSON: {error}"))?;
        Ok(parse_tavily(&value, self.max_results))
    }

    fn search_searxng(&self, query: &str) -> Result<Vec<SearchHit>, String> {
        if self.searxng_url.is_empty() {
            return Err("web_search provider searxng requires modules.ai.tools.searxng_url".into());
        }
        let url = format!("{}/search", self.searxng_url);
        let response = self
            .agent()
            .get(&url)
            .query("q", query)
            .query("format", "json")
            .set("User-Agent", "beca-agent/0.1")
            .call()
            .map_err(|error| format!("searxng search failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("searxng read failed: {error}"))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("searxng invalid JSON: {error}"))?;
        Ok(parse_searxng(&value, self.max_results))
    }

    fn search_duckduckgo(&self, query: &str) -> Result<Vec<SearchHit>, String> {
        let html_result = self.search_ddg_html(query);
        match html_result {
            Ok(hits) if !hits.is_empty() => Ok(hits),
            other => {
                if let Err(error) = &other {
                    eprintln!("[agent] duckduckgo html search failed: {error}");
                }
                let instant = self.search_ddg_instant(query)?;
                if instant.is_empty() && other.is_err() {
                    return Err(other.err().unwrap_or_default());
                }
                Ok(instant)
            }
        }
    }

    fn search_ddg_html(&self, query: &str) -> Result<Vec<SearchHit>, String> {
        let response = self
            .agent()
            .post("https://html.duckduckgo.com/html/")
            .set(
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) beca-agent/0.1",
            )
            .send_form(&[("q", query)])
            .map_err(|error| format!("duckduckgo search failed: {error}"))?;
        let html = response
            .into_string()
            .map_err(|error| format!("duckduckgo read failed: {error}"))?;
        Ok(parse_ddg_html(&html, self.max_results))
    }

    fn search_ddg_instant(&self, query: &str) -> Result<Vec<SearchHit>, String> {
        let response = self
            .agent()
            .get("https://api.duckduckgo.com/")
            .query("q", query)
            .query("format", "json")
            .query("no_html", "1")
            .query("skip_disambig", "1")
            .set("User-Agent", "beca-agent/0.1")
            .call()
            .map_err(|error| format!("duckduckgo instant-answer failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("duckduckgo instant-answer read failed: {error}"))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("duckduckgo invalid JSON: {error}"))?;
        let mut hits = Vec::new();
        if let Some(abstract_text) = value.get("AbstractText").and_then(Value::as_str)
            && !abstract_text.trim().is_empty()
        {
            let url = value
                .get("AbstractURL")
                .and_then(Value::as_str)
                .unwrap_or("");
            let title = value
                .get("Heading")
                .and_then(Value::as_str)
                .filter(|heading| !heading.trim().is_empty())
                .unwrap_or("DuckDuckGo");
            hits.push(SearchHit {
                title: title.to_string(),
                url: url.to_string(),
                snippet: abstract_text.trim().to_string(),
            });
        }
        if let Some(items) = value.get("RelatedTopics").and_then(Value::as_array) {
            for item in items {
                if let Some(text) = item.get("Text").and_then(Value::as_str) {
                    let url = item.get("FirstURL").and_then(Value::as_str).unwrap_or("");
                    hits.push(SearchHit {
                        title: text.split(" - ").next().unwrap_or(text).trim().to_string(),
                        url: url.to_string(),
                        snippet: text.trim().to_string(),
                    });
                } else if let Some(nested) = item.get("Topics").and_then(Value::as_array) {
                    for topic in nested {
                        if let Some(text) = topic.get("Text").and_then(Value::as_str) {
                            let url = topic.get("FirstURL").and_then(Value::as_str).unwrap_or("");
                            hits.push(SearchHit {
                                title: text.split(" - ").next().unwrap_or(text).trim().to_string(),
                                url: url.to_string(),
                                snippet: text.trim().to_string(),
                            });
                        }
                    }
                }
                if hits.len() >= self.max_results {
                    break;
                }
            }
        }
        Ok(hits)
    }
}

fn resolve_secret(explicit: &str, env_name: &str, file: &str) -> String {
    if !explicit.trim().is_empty() {
        return explicit.trim().to_string();
    }
    if !env_name.trim().is_empty()
        && let Some(value) = env_nonempty(env_name.trim())
    {
        return value;
    }
    if !file.trim().is_empty() {
        let raw = file.trim();
        let path = if let Some(rest) = raw.strip_prefix("~/") {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(rest))
        } else {
            Some(PathBuf::from(raw))
        };
        if let Some(path) = path
            && let Ok(value) = std::fs::read_to_string(path)
            && !value.trim().is_empty()
        {
            return value.trim().to_string();
        }
    }
    String::new()
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl Tool for WebSearchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_search".into(),
            description:
                "Searches the web and returns ranked results with titles, URLs and snippets.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query"}
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(query) = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|query| !query.is_empty())
        else {
            return ToolOutput::error("missing required argument: query");
        };
        match self.search(query) {
            Ok(content) => ToolOutput::ok(content),
            Err(error) => ToolOutput::error(error),
        }
    }
}

fn clean_snippet(text: &str) -> String {
    let cleaned = html_to_text(&text.replace("&amp;", "&"));
    let mut chars = cleaned.chars();
    let short: String = chars.by_ref().take(MAX_SNIPPET_CHARS).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

fn parse_firecrawl(value: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(items) = value.get("data").and_then(Value::as_array) {
        for item in items {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let url = item.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let snippet = item
                .get("description")
                .and_then(Value::as_str)
                .or_else(|| item.get("snippet").and_then(Value::as_str))
                .unwrap_or("");
            if url.is_empty() && title.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                title: title.to_string(),
                url: url.to_string(),
                snippet: clean_snippet(snippet),
            });
            if hits.len() >= limit {
                break;
            }
        }
    }
    hits
}

fn parse_brave(value: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(items) = value
        .get("web")
        .and_then(|web| web.get("results"))
        .and_then(Value::as_array)
    {
        for item in items {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let url = item.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let snippet = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            if url.is_empty() && title.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                title: title.to_string(),
                url: url.to_string(),
                snippet: clean_snippet(snippet),
            });
            if hits.len() >= limit {
                break;
            }
        }
    }
    hits
}

fn parse_tavily(value: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(items) = value.get("results").and_then(Value::as_array) {
        for item in items {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let url = item.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let snippet = item
                .get("content")
                .and_then(Value::as_str)
                .or_else(|| item.get("snippet").and_then(Value::as_str))
                .unwrap_or("");
            if url.is_empty() && title.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                title: title.to_string(),
                url: url.to_string(),
                snippet: clean_snippet(snippet),
            });
            if hits.len() >= limit {
                break;
            }
        }
    }
    hits
}

fn parse_searxng(value: &Value, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if let Some(items) = value.get("results").and_then(Value::as_array) {
        for item in items {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let url = item.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let snippet = item
                .get("content")
                .and_then(Value::as_str)
                .or_else(|| item.get("snippet").and_then(Value::as_str))
                .unwrap_or("");
            if url.is_empty() && title.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                title: title.to_string(),
                url: url.to_string(),
                snippet: clean_snippet(snippet),
            });
            if hits.len() >= limit {
                break;
            }
        }
    }
    hits
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(decode_entities(&rest[..end]))
}

fn decode_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(if bytes[index] == b'+' {
            b' '
        } else {
            bytes[index]
        });
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unwrap_ddg_url(raw: &str) -> String {
    let decoded = decode_entities(raw);
    let candidate = if let Some(rest) = decoded.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        decoded
    };
    if let Some(pos) = candidate.find("uddg=") {
        let rest = &candidate[pos + 5..];
        let encoded = rest.split('&').next().unwrap_or(rest);
        return percent_decode(encoded);
    }
    candidate
}

fn parse_ddg_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut cursor = 0usize;
    while hits.len() < limit {
        let Some(rel) = html[cursor..].find("result__a") else {
            break;
        };
        let class_pos = cursor + rel;
        let Some(tag_start_rel) = html[..class_pos].rfind("<a") else {
            cursor = class_pos + "result__a".len();
            continue;
        };
        let Some(tag_end_rel) = html[class_pos..].find('>') else {
            break;
        };
        let tag_end = class_pos + tag_end_rel;
        let tag = &html[tag_start_rel..=tag_end];
        let href = extract_attr(tag, "href").unwrap_or_default();
        let title_start = tag_end + 1;
        let Some(title_end_rel) = html[title_start..].find("</a>") else {
            break;
        };
        let title_end = title_start + title_end_rel;
        let title = html_to_text(&html[title_start..title_end]);
        let after_anchor = title_end + 4;
        let mut snippet = String::new();
        if let Some(snippet_rel) = html[after_anchor..].find("result__snippet") {
            let snippet_pos = after_anchor + snippet_rel;
            if let Some(open_start_rel) = html[..snippet_pos].rfind('<') {
                if let Some(open_end_rel) = html[snippet_pos..].find('>') {
                    let body_start = snippet_pos + open_end_rel + 1;
                    if let Some(close_rel) = html[body_start..].find("</a>") {
                        snippet = html_to_text(&html[body_start..body_start + close_rel]);
                    }
                }
                let _ = open_start_rel;
            }
        }
        let url = unwrap_ddg_url(&href);
        if !url.is_empty() && !title.is_empty() {
            hits.push(SearchHit {
                title,
                url,
                snippet: clean_snippet(&snippet),
            });
        }
        cursor = after_anchor;
    }
    hits
}

/// Remove `<script>`/`<style>` blocks, tags and collapse whitespace.
fn html_to_text(html: &str) -> String {
    let mut without_blocks = String::with_capacity(html.len());
    let lower = html.to_lowercase();
    let mut index = 0usize;
    while index < html.len() {
        let rest = &lower[index..];
        if rest.starts_with("<script") || rest.starts_with("<style") {
            let tag = if rest.starts_with("<script") {
                "</script>"
            } else {
                "</style>"
            };
            if let Some(end) = rest.find(tag) {
                index += end + tag.len();
                without_blocks.push(' ');
                continue;
            }
            break;
        }
        let Some(ch) = html[index..].chars().next() else {
            break;
        };
        without_blocks.push(ch);
        index += ch.len_utf8();
    }
    let mut out = String::with_capacity(without_blocks.len());
    let mut in_tag = false;
    for ch in without_blocks.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let unescaped = decode_entities(&out);
    unescaped.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Decision, ToolPolicy};
    use beca_core::config::AiToolsConfig;

    #[test]
    fn html_to_text_strips_tags_scripts_and_collapses_space() {
        let html = "<html><head><style>body{color:red}</style><script>alert(1)</script></head>\
                    <body><h1>Olá</h1><p>mundo &amp; <b>tudo</b></p></body></html>";
        let text = html_to_text(html);
        assert!(!text.contains("alert"));
        assert!(!text.contains("color:red"));
        assert!(text.contains("Olá"));
        assert!(text.contains("mundo & tudo"));
    }

    #[test]
    fn web_fetch_rejects_non_http_urls() {
        let tool = WebFetchTool { timeout_secs: 5 };
        assert!(tool.execute(&json!({"url": "file:///etc/passwd"})).is_error);
        assert!(tool.execute(&json!({})).is_error);
    }

    #[test]
    fn web_search_requires_query() {
        let tool = WebSearchTool::from_config(&AiToolsConfig::default());
        assert!(tool.execute(&json!({"query": "  "})).is_error);
        assert_eq!(
            tool.decision(
                &json!({"query": "x"}),
                &ToolPolicy::new("/tmp".into(), "home", vec![], vec![])
            ),
            Decision::Allow
        );
    }

    #[test]
    fn parses_provider_payloads() {
        let firecrawl =
            json!({"data":[{"title":"A","url":"https://a","description":"<b>desc</b> A"}]});
        let hits = parse_firecrawl(&firecrawl, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://a");
        assert_eq!(hits[0].snippet, "desc A");

        let brave =
            json!({"web":{"results":[{"title":"B","url":"https://b","description":"desc B"}]}});
        let hits = parse_brave(&brave, 5);
        assert_eq!(hits[0].title, "B");

        let tavily = json!({"results":[{"title":"T","url":"https://t","content":"desc T"}]});
        let hits = parse_tavily(&tavily, 5);
        assert_eq!(hits[0].snippet, "desc T");

        let searx = json!({"results":[{"title":"S","url":"https://s","content":"desc S"}]});
        let hits = parse_searxng(&searx, 5);
        assert_eq!(hits[0].url, "https://s");
    }

    #[test]
    fn parses_duckduckgo_html_results() {
        let html = r##"
<div class="result results_links">
  <h2 class="result__title">
    <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fpage%3Fx%3D1&amp;rut=abc">Example <b>Title</b></a>
  </h2>
  <a class="result__snippet" href="#">A <b>nice</b> snippet &amp; more</a>
</div>
<div class="result results_links">
  <h2 class="result__title">
    <a rel="nofollow" class="result__a" href="https://direct.example/">Second</a>
  </h2>
  <a class="result__snippet" href="#">Second snippet</a>
</div>
"##;
        let hits = parse_ddg_html(html, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "Example Title");
        assert_eq!(hits[0].url, "https://example.com/page?x=1");
        assert_eq!(hits[0].snippet, "A nice snippet & more");
        assert_eq!(hits[1].url, "https://direct.example/");
        assert_eq!(hits[1].snippet, "Second snippet");
    }

    #[test]
    fn auto_provider_falls_back_to_duckduckgo_without_keys() {
        let prev = std::env::var("FIRECRAWL_API_KEY").ok();
        let prev_brave = std::env::var("BRAVE_API_KEY").ok();
        let prev_tavily = std::env::var("TAVILY_API_KEY").ok();
        unsafe {
            std::env::remove_var("FIRECRAWL_API_KEY");
            std::env::remove_var("BRAVE_API_KEY");
            std::env::remove_var("TAVILY_API_KEY");
        }
        let tool = WebSearchTool::from_config(&AiToolsConfig::default());
        assert_eq!(tool.provider, Provider::DuckDuckGo);
        unsafe {
            if let Some(value) = prev {
                std::env::set_var("FIRECRAWL_API_KEY", value);
            }
            if let Some(value) = prev_brave {
                std::env::set_var("BRAVE_API_KEY", value);
            }
            if let Some(value) = prev_tavily {
                std::env::set_var("TAVILY_API_KEY", value);
            }
        }
    }
}

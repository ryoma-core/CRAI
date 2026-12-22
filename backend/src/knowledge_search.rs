use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    time::Duration,
};
use uuid::Uuid;

const MAX_SEARCH_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct SearchCandidate {
    pub candidate_id: String,
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engine: Option<String>,
    pub published_at: Option<String>,
    pub domain: String,
    pub relevance_score: i64,
}

pub trait KnowledgeSearchProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SearchCandidate>, String>> + Send + 'a>>;
}

#[derive(Debug, Clone)]
pub struct SearxngProvider {
    endpoint: String,
}

impl SearxngProvider {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
        }
    }
}

impl KnowledgeSearchProvider for SearxngProvider {
    fn provider_name(&self) -> &'static str {
        "searxng"
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SearchCandidate>, String>> + Send + 'a>> {
        Box::pin(search_searxng(&self.endpoint, query, limit))
    }
}

#[derive(Debug, Deserialize)]
struct SearxngResponse {
    #[serde(default)]
    results: Vec<SearxngResult>,
}

#[derive(Debug, Deserialize)]
struct SearxngResult {
    title: Option<String>,
    url: Option<String>,
    content: Option<String>,
    engine: Option<String>,
    #[serde(rename = "publishedDate")]
    published_date: Option<String>,
}

pub async fn search_searxng(
    endpoint: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchCandidate>, String> {
    let mut url =
        Url::parse(endpoint).map_err(|error| format!("Search endpoint URL is invalid: {error}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| "Search endpoint must contain a hostname".to_string())?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let local_endpoint = host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("::1")
        || host == "127.0.0.1";
    if url.scheme() != "https" && !(url.scheme() == "http" && local_endpoint) {
        return Err(
            "Search endpoint must use HTTPS (HTTP is allowed only for localhost)".to_string(),
        );
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Search endpoint must not contain embedded credentials".to_string());
    }

    // A remote HTTPS endpoint is still an SSRF boundary: HTTPS alone does not
    // prevent access to loopback, private networks, link-local metadata services,
    // or DNS-rebinding targets. Resolve once, reject mixed public/private answers,
    // then pin the validated addresses into reqwest.
    let pinned_addresses: Option<Vec<SocketAddr>> = if local_endpoint {
        None
    } else {
        let port = url.port().unwrap_or(443);
        let addresses: Vec<SocketAddr> = if let Ok(address) = host.parse::<IpAddr>() {
            vec![SocketAddr::new(address, port)]
        } else {
            tokio::net::lookup_host((host.as_str(), port))
                .await
                .map_err(|error| format!("Search endpoint DNS resolution failed: {error}"))?
                .collect()
        };
        if addresses.is_empty() {
            return Err("Search endpoint resolved to no addresses".to_string());
        }
        if addresses
            .iter()
            .any(|address| crate::knowledge_acquisition::is_non_public_address(address.ip()))
        {
            return Err(
                "Search endpoint resolves to a private, loopback, link-local, or reserved address"
                    .to_string(),
            );
        }
        Some(addresses)
    };
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("format", "json");

    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(5));
    if let Some(addresses) = pinned_addresses.as_ref() {
        builder = builder.resolve_to_addrs(&host, addresses);
    }
    let client = builder
        .build()
        .map_err(|error| format!("Search client could not be initialized: {error}"))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("Search provider request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Search provider returned HTTP {}",
            response.status()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_SEARCH_RESPONSE_BYTES as u64)
    {
        return Err("Search provider response exceeds the 2 MiB limit".to_string());
    }
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Search provider response could not be read: {error}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_SEARCH_RESPONSE_BYTES {
            return Err("Search provider response exceeds the 2 MiB limit".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }
    let payload: SearxngResponse = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Search provider returned invalid JSON: {error}"))?;

    let query_terms = tokenize_query_terms(query);
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for result in payload.results {
        let Some(raw_url) = result.url else { continue };
        let Some((canonical, domain)) = canonical_search_result_url(&raw_url) else {
            continue;
        };
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let title = result.title.unwrap_or_default().trim().to_string();
        if title.is_empty() {
            continue;
        }
        let snippet = result.content.unwrap_or_default();
        let score = candidate_score_with_terms(&query_terms, &domain, &title, &snippet);
        candidates.push(SearchCandidate {
            candidate_id: Uuid::new_v4().to_string(),
            title,
            url: canonical,
            snippet: snippet.chars().take(1200).collect(),
            engine: result.engine,
            published_at: result.published_date,
            domain,
            relevance_score: score,
        });
    }
    // Stable tie-breakers make retrieval ordering reproducible across runs.
    sort_candidates(&mut candidates);
    candidates.truncate(limit.clamp(1, 50));
    Ok(candidates)
}

fn canonical_search_result_url(raw_url: &str) -> Option<(String, String)> {
    let mut parsed = Url::parse(raw_url).ok()?;
    let (_, after_scheme) = raw_url.split_once("://")?;
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || authority.contains('@')
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    parsed.set_fragment(None);
    let domain = parsed.host_str()?.to_ascii_lowercase();
    Some((parsed.to_string(), domain))
}

fn sort_candidates(candidates: &mut [SearchCandidate]) {
    candidates.sort_by(|left, right| {
        right
            .relevance_score
            .cmp(&left.relevance_score)
            .then_with(|| left.domain.cmp(&right.domain))
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.url.cmp(&right.url))
    });
}

const OFFICIAL_DOCUMENTATION_DOMAINS: &[&str] = &[
    "learn.microsoft.com",
    "docs.microsoft.com",
    "doc.rust-lang.org",
    "docs.rs",
    "kernel.org",
    "man7.org",
    "docs.python.org",
    "developer.mozilla.org",
    "docs.oracle.com",
    "docs.aws.amazon.com",
    "cloud.google.com",
    "kubernetes.io",
    "go.dev",
    "pkg.go.dev",
    "docs.github.com",
    "git-scm.com",
    "support.apple.com",
];

fn tokenize_query_terms(query: &str) -> std::collections::HashSet<String> {
    query
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|term| term.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect()
}

fn candidate_score_with_terms(
    query_terms: &std::collections::HashSet<String>,
    domain: &str,
    title: &str,
    snippet: &str,
) -> i64 {
    let is_official = OFFICIAL_DOCUMENTATION_DOMAINS.iter().any(|official| {
        domain == *official
            || domain
                .strip_suffix(official)
                .is_some_and(|prefix| prefix.ends_with('.'))
    });
    let domain_score = if is_official {
        100
    } else if domain.starts_with("docs.")
        || domain.starts_with("learn.")
        || domain.starts_with("developer.")
        || domain.starts_with("support.")
    {
        20
    } else {
        0
    };
    let title_lower = title.to_lowercase();
    let snippet_lower = snippet.to_lowercase();
    let term_score: i64 = query_terms
        .iter()
        .map(|term| {
            let title_hits = title_lower.matches(term).count() as i64;
            let snippet_hits = snippet_lower.matches(term).count() as i64;
            title_hits * 8 + snippet_hits * 2
        })
        .sum();
    domain_score + term_score
}

#[cfg(test)]
fn candidate_score(query: &str, domain: &str, title: &str, snippet: &str) -> i64 {
    candidate_score_with_terms(&tokenize_query_terms(query), domain, title, snippet)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_result_urls_reject_credentials_and_non_https_schemes() {
        assert!(canonical_search_result_url("http://example.com/docs").is_none());
        assert!(canonical_search_result_url("https://user@example.com/docs").is_none());
        assert!(canonical_search_result_url("https://user:secret@example.com/docs").is_none());
        assert!(canonical_search_result_url("https://@example.com/docs").is_none());
        let (url, domain) =
            canonical_search_result_url("https://Example.com/docs#section").unwrap();
        assert_eq!(url, "https://example.com/docs");
        assert_eq!(domain, "example.com");
    }

    #[test]
    fn equal_scoring_candidates_have_a_stable_tie_break_order() {
        let candidate = |domain: &str, title: &str, url: &str| SearchCandidate {
            candidate_id: "test-id".into(),
            title: title.into(),
            url: url.into(),
            snippet: String::new(),
            engine: None,
            published_at: None,
            domain: domain.into(),
            relevance_score: 10,
        };
        let mut values = vec![
            candidate("z.example", "Alpha", "https://z.example/a"),
            candidate("a.example", "Zulu", "https://a.example/z"),
            candidate("a.example", "Alpha", "https://a.example/z"),
            candidate("a.example", "Alpha", "https://a.example/a"),
        ];
        sort_candidates(&mut values);
        assert_eq!(
            values
                .iter()
                .map(|item| item.url.as_str())
                .collect::<Vec<_>>(),
            vec![
                "https://a.example/a",
                "https://a.example/z",
                "https://a.example/z",
                "https://z.example/a"
            ]
        );
    }

    #[test]
    fn candidate_scoring_rewards_query_matches() {
        assert!(
            candidate_score(
                "Kerberos ticket",
                "example.com",
                "Kerberos",
                "ticket handling"
            ) > candidate_score(
                "Kerberos ticket",
                "example.com",
                "Unrelated",
                "generic documentation"
            )
        );
    }

    #[test]
    fn candidate_scoring_prefers_documentation_subdomains() {
        assert!(
            candidate_score("API", "docs.example.com", "Reference", "API details")
                > candidate_score("API", "example.com", "Reference", "API details")
        );
    }
}

//! `POST /v1/alpha/search` — the endpoint Nanocodex's `web_search` tool calls.
//!
//! The tool posts OpenAI's proprietary `web.run` command envelope and expects a
//! response whose entire payload is `{"output": "<text>"}`. The request side is
//! elaborate (search, open, click, find, finance, weather, sports, time); the
//! response side is one string. That asymmetry is what makes this practical:
//! implement the two commands that matter for research — `search_query` and
//! `open` — answer everything else with a plain explanation, and the model's
//! native web search works against a local backend with no agent changes.
//!
//! Without this the tool posts into the void and gets a 404 on every call,
//! which is worse than having no tool at all: the model tries, fails, and burns
//! turns discovering that.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{Json, extract::State, response::{IntoResponse as _, Response}};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{AppState, error::ShimError};

/// Results kept per process so `open` can resolve a `ref_id` from an earlier
/// search, the way the hosted tool does.
#[derive(Clone, Debug, Default)]
pub struct RefStore {
    entries: Arc<Mutex<HashMap<String, String>>>,
}

impl RefStore {
    fn remember(&self, id: &str, url: &str) {
        if let Ok(mut entries) = self.entries.lock() {
            // Bound it: a long session should not accumulate every result ever.
            if entries.len() > 512 {
                entries.clear();
            }
            entries.insert(id.to_owned(), url.to_owned());
        }
    }

    fn resolve(&self, reference: &str) -> Option<String> {
        if reference.starts_with("http://") || reference.starts_with("https://") {
            return Some(reference.to_owned());
        }
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(reference).cloned())
    }
}

/// The subset of the `web.run` envelope this shim acts on.
#[derive(Debug, Default, Deserialize)]
pub struct SearchRequest {
    #[serde(default)]
    commands: Commands,
}

#[derive(Debug, Default, Deserialize)]
struct Commands {
    #[serde(default)]
    search_query: Option<Vec<Query>>,
    #[serde(default)]
    open: Option<Vec<Open>>,
    #[serde(default)]
    find: Option<Vec<Find>>,
    #[serde(flatten)]
    other: HashMap<String, Value>,
}

#[derive(Debug, Deserialize)]
struct Query {
    q: String,
}

#[derive(Debug, Deserialize)]
struct Open {
    ref_id: String,
    #[serde(default)]
    lineno: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct Find {
    ref_id: String,
    pattern: String,
}

/// Answers the search tool.
pub async fn search(
    State(state): State<AppState>,
    Json(request): Json<SearchRequest>,
) -> Result<Response, ShimError> {
    let mut sections = Vec::new();

    if let Some(queries) = &request.commands.search_query {
        for (index, query) in queries.iter().enumerate() {
            tracing::info!(query = %query.q, "web search");
            match run_query(&state, &query.q, index).await {
                Ok(text) => sections.push(text),
                Err(error) => sections.push(format!("search for {:?} failed: {error}", query.q)),
            }
        }
    }

    for open in request.commands.open.iter().flatten() {
        match fetch_page(&state, &open.ref_id, open.lineno).await {
            Ok(text) => sections.push(text),
            Err(error) => sections.push(format!("open {:?} failed: {error}", open.ref_id)),
        }
    }

    for find in request.commands.find.iter().flatten() {
        match find_in_page(&state, &find.ref_id, &find.pattern).await {
            Ok(text) => sections.push(text),
            Err(error) => sections.push(format!("find in {:?} failed: {error}", find.ref_id)),
        }
    }

    if !request.commands.other.is_empty() {
        let names = request.commands.other.keys().cloned().collect::<Vec<_>>();
        sections.push(format!(
            "These commands are not implemented by this local backend: {}. \
             Only search_query, open, and find are available. For anything else, \
             use the shell to query an API directly.",
            names.join(", ")
        ));
    }

    if sections.is_empty() {
        sections.push(String::from(
            "No supported command was supplied. Use search_query, open, or find.",
        ));
    }

    Ok(Json(json!({ "output": sections.join("\n\n"), "results": [] })).into_response())
}

/// Runs one query against the configured provider and formats the hits.
async fn run_query(state: &AppState, query: &str, turn: usize) -> Result<String, String> {
    let response = state
        .client
        .post(&state.search_url)
        .header(
            "user-agent",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124 Safari/537.36",
        )
        .form(&[("q", query)])
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body = response.text().await.map_err(|error| error.to_string())?;

    // A free endpoint rate-limits, and it does so with a 200-ish page rather
    // than an error status: DuckDuckGo answers 202 with a challenge page. Left
    // undetected that parses to zero hits and reads to the model as "this topic
    // has no coverage", which is a far more damaging thing to tell an agent
    // than "the search failed".
    let blocked = status.as_u16() == 202
        || ["captcha", "unusual traffic", "anomaly"]
            .iter()
            .any(|marker| body.to_lowercase().contains(marker));
    if blocked {
        tracing::warn!(%status, query, "search provider refused the request");
        return Err(String::from(
            "the search provider refused this request (rate limited or challenged).              This is a transport failure, not an absence of results: do not conclude              anything about the topic from it. Retry later, fetch a URL directly with              the shell, or set SHIM_SEARCH_URL to a provider with an API key.",
        ));
    }
    if !status.is_success() {
        return Err(format!("search provider returned {status}"));
    }

    let hits = parse_results(&body);
    if hits.is_empty() {
        return Ok(format!(
            "No results parsed for {query:?}. The provider answered normally, so this              is most likely genuinely empty -- but if it repeats across unrelated              queries, suspect the response format changed."
        ));
    }
    let mut out = format!("Search results for {query:?}:\n");
    for (index, (url, title, snippet)) in hits.iter().take(10).enumerate() {
        let reference = format!("turn{turn}search{index}");
        state.refs.remember(&reference, url);
        out.push_str(&format!("\n[{reference}] {title}\n{url}\n"));
        if !snippet.is_empty() {
            out.push_str(snippet);
            out.push('\n');
        }
    }
    out.push_str("\nOpen any result with {\"open\":[{\"ref_id\":\"turn0search0\"}]}.");
    Ok(out)
}

/// Extracts (url, title, snippet) triples from a DuckDuckGo lite page.
///
/// Deliberately not a DOM parse: the lite endpoint is a fixed server-rendered
/// table, and this keeps the shim free of an HTML dependency. It notes the
/// single-quoted class attributes that page actually emits.
fn parse_results(html: &str) -> Vec<(String, String, String)> {
    let mut links = Vec::new();
    for chunk in html.split("<a rel=\"nofollow\" href=\"").skip(1) {
        let Some((url, rest)) = chunk.split_once('"') else {
            continue;
        };
        if !rest.contains("result-link") {
            continue;
        }
        let title = rest
            .split_once('>')
            .and_then(|(_, tail)| tail.split_once("</a>"))
            .map(|(text, _)| strip_tags(text))
            .unwrap_or_default();
        links.push((url.to_owned(), title));
    }

    let mut snippets = Vec::new();
    for chunk in html.split("class='result-snippet'>").skip(1) {
        let text = chunk.split_once("</td>").map_or("", |(text, _)| text);
        snippets.push(strip_tags(text));
    }

    links
        .into_iter()
        .enumerate()
        .map(|(index, (url, title))| {
            let snippet = snippets.get(index).cloned().unwrap_or_default();
            (url, title, snippet)
        })
        .collect()
}

/// Fetches a page and returns it as numbered plain text.
async fn fetch_page(
    state: &AppState,
    reference: &str,
    lineno: Option<usize>,
) -> Result<String, String> {
    let url = state
        .refs
        .resolve(reference)
        .ok_or_else(|| format!("unknown ref_id {reference:?}; run a search first"))?;
    let body = get_text(state, &url).await?;
    let lines: Vec<&str> = body.lines().collect();
    let start = lineno.unwrap_or(0).min(lines.len());
    let window: Vec<String> = lines
        .iter()
        .enumerate()
        .skip(start)
        .take(400)
        .map(|(index, line)| format!("L{}: {line}", index + 1))
        .collect();
    Ok(format!(
        "Contents of {url} (lines {}-{} of {}):\n{}",
        start + 1,
        start + window.len(),
        lines.len(),
        window.join("\n")
    ))
}

/// Reports the lines of a page containing a pattern.
async fn find_in_page(
    state: &AppState,
    reference: &str,
    pattern: &str,
) -> Result<String, String> {
    let url = state
        .refs
        .resolve(reference)
        .ok_or_else(|| format!("unknown ref_id {reference:?}; run a search first"))?;
    let body = get_text(state, &url).await?;
    let needle = pattern.to_lowercase();
    let mut hits = Vec::new();
    for (index, line) in body.lines().enumerate() {
        if line.to_lowercase().contains(&needle) {
            hits.push(format!("L{}: {line}", index + 1));
        }
        if hits.len() >= 40 {
            break;
        }
    }
    if hits.is_empty() {
        return Ok(format!("No match for {pattern:?} in {url}."));
    }
    Ok(format!("Matches for {pattern:?} in {url}:\n{}", hits.join("\n")))
}

async fn get_text(state: &AppState, url: &str) -> Result<String, String> {
    let response = state
        .client
        .get(url)
        .header("user-agent", "Mozilla/5.0 (X11; Linux x86_64)")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("{} returned {}", url, response.status()));
    }
    let body = response.text().await.map_err(|error| error.to_string())?;
    Ok(to_plain_text(&body))
}

/// Collapses an HTML document into readable lines.
///
/// Line structure is preserved on purpose: `open` reports line numbers and
/// `find` reports the lines it matched, so flattening to one string would make
/// both useless.
fn to_plain_text(html: &str) -> String {
    let mut current = html.to_owned();
    for tag in ["script", "style", "head", "svg", "noscript"] {
        current = drop_element(&current, tag);
    }
    // Turn block boundaries into line breaks before dropping the tags.
    for tag in ["</p>", "</div>", "<br>", "<br/>", "<br />", "</li>", "</tr>",
                "</h1>", "</h2>", "</h3>", "</h4>", "</section>"] {
        current = current.replace(tag, "\n");
    }
    let mut out = String::with_capacity(current.len());
    let mut inside = false;
    for character in current.chars() {
        match character {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(character),
            _ => {}
        }
    }
    out.lines()
        .map(|line| decode_entities(line).split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Removes an element and everything inside it.
fn drop_element(input: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let lower = input.to_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find(&open) {
        let start = cursor + offset;
        out.push_str(&input[cursor..start]);
        match lower[start..].find(&close) {
            Some(end) => cursor = start + end + close.len(),
            None => {
                cursor = input.len();
                break;
            }
        }
    }
    out.push_str(&input[cursor..]);
    out
}

/// Removes tags and collapses to a single line. For titles and snippets.
fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut inside = false;
    for character in input.chars() {
        match character {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(character),
            _ => {}
        }
    }
    decode_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Decodes the handful of entities that actually show up.
fn decode_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

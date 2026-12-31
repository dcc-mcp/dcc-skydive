//! Persistent multi-turn session memory and fast in-process read-only web
//! search for the unified Skydive-class brain.
//!
//! Eliminates per-utterance amnesia ("继续", "不是，我是让你先搜再总结") and
//! lets information queries ("今天深圳天气", "总结 DCC-MCP 特点写到屏幕上")
//! complete in ~1–2s without brittle multi-window browser traps.

use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::VecDeque,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const MAX_SESSION_TURNS: usize = 12;
const MAX_PROMPT_TURNS: usize = 5;
const WEB_SEARCH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct SessionTurn {
    pub utterance: String,
    pub app: String,
    pub goal: String,
    pub outcome: String,
    pub ok: bool,
    pub at: Instant,
}

static MEMORY: OnceLock<Mutex<VecDeque<SessionTurn>>> = OnceLock::new();
static WEB_HTTP: OnceLock<reqwest::Client> = OnceLock::new();

fn store() -> &'static Mutex<VecDeque<SessionTurn>> {
    MEMORY.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_SESSION_TURNS)))
}

fn web_http() -> &'static reqwest::Client {
    WEB_HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(WEB_SEARCH_TIMEOUT)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .expect("web reqwest client")
    })
}

/// Record a completed or interrupted turn into persistent in-process session memory.
pub fn record_turn(utterance: &str, app: &str, goal: &str, outcome: &str, ok: bool) {
    let utt = utterance.trim();
    if utt.is_empty() && goal.trim().is_empty() {
        return;
    }
    if let Ok(mut q) = store().lock() {
        if q.len() >= MAX_SESSION_TURNS {
            q.pop_front();
        }
        q.push_back(SessionTurn {
            utterance: truncate(utt, 120),
            app: app.trim().to_owned(),
            goal: truncate(goal.trim(), 160),
            outcome: truncate(outcome.trim(), 180),
            ok,
            at: Instant::now(),
        });
    }
}

/// Return the most recent session turn (within the last 15 minutes).
pub fn last_turn() -> Option<SessionTurn> {
    store().lock().ok().and_then(|q| {
        q.back()
            .filter(|t| t.at.elapsed() <= Duration::from_secs(900))
            .cloned()
    })
}

/// Format a compact multi-turn memory header for the unified brain prompt.
pub fn format_prompt_block() -> Option<String> {
    let guard = store().lock().ok()?;
    let recent: Vec<&SessionTurn> = guard
        .iter()
        .rev()
        .filter(|t| t.at.elapsed() <= Duration::from_secs(900))
        .take(MAX_PROMPT_TURNS)
        .collect();
    if recent.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(recent.len());
    for turn in recent.into_iter().rev() {
        let status = if turn.ok { "ok" } else { "stopped" };
        let app = if turn.app.is_empty() {
            "desktop"
        } else {
            &turn.app
        };
        lines.push(format!(
            "- user=\"{}\" | app={} | status={} | result=\"{}\"",
            turn.utterance, app, status, turn.outcome
        ));
    }
    Some(format!(
        "RECENT_SESSION_MEMORY (maintain full continuity on follow-ups like \"continue\" / corrections):\n{}",
        lines.join("\n")
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebSearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Fast read-only in-process web search (zero shell / zero external browser
/// dependency) returning top search titles, URLs, and snippets.
pub async fn web_search(query: &str) -> Result<String> {
    let clean = query.trim();
    ensure!(
        !clean.is_empty() && clean.chars().count() <= 200,
        "empty or overly long web search query"
    );
    let encoded = url_encode(clean);
    let endpoints = [
        format!("https://cn.bing.com/search?q={encoded}&setlang=zh-Hans"),
        format!("https://www.bing.com/search?q={encoded}"),
        format!("https://html.duckduckgo.com/html/?q={encoded}"),
    ];
    let mut last_err = String::new();
    for url in endpoints {
        match fetch_and_parse_search(&url).await {
            Ok(hits) if !hits.is_empty() => {
                let formatted = format_search_hits(clean, &hits);
                crate::diag::record(
                    "web_search.ok",
                    serde_json::json!({
                        "query": crate::diag::preview(clean, 80),
                        "hits": hits.len(),
                    }),
                );
                return Ok(formatted);
            }
            Ok(_) => last_err = "no search results extracted".into(),
            Err(err) => last_err = format!("{err:#}"),
        }
    }
    bail!("web_search failed: {last_err}")
}

async fn fetch_and_parse_search(url: &str) -> Result<Vec<WebSearchHit>> {
    let resp = web_http()
        .get(url)
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .send()
        .await
        .context("HTTP GET search endpoint")?;
    ensure!(resp.status().is_success(), "HTTP {}", resp.status());
    let html = resp.text().await.context("read search HTML")?;
    let mut hits = parse_bing_html(&html);
    if hits.is_empty() {
        hits = parse_ddg_html(&html);
    }
    Ok(hits)
}

pub fn format_search_hits(query: &str, hits: &[WebSearchHit]) -> String {
    let mut out = format!("WEB_SEARCH_RESULTS for \"{query}\":\n");
    for (idx, h) in hits.iter().take(6).enumerate() {
        out.push_str(&format!("{}. {} ({})\n", idx + 1, h.title, h.url));
        if !h.snippet.is_empty() {
            out.push_str(&format!("   {}\n", h.snippet));
        }
    }
    out
}

pub fn parse_bing_html(html: &str) -> Vec<WebSearchHit> {
    let mut hits = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("class=\"b_algo\"") {
        rest = &rest[pos + 14..];
        let block_end = rest
            .find("class=\"b_algo\"")
            .unwrap_or(rest.len().min(4500));
        let block = &rest[..block_end.min(4500)];
        let Some(h2_start) = block.find("<h2") else {
            continue;
        };
        let h2_slice = &block[h2_start..];
        let Some(a_start) = h2_slice.find("<a ") else {
            continue;
        };
        let a_slice = &h2_slice[a_start..];
        let Some(href_pos) = a_slice.find("href=\"") else {
            continue;
        };
        let after_href = &a_slice[href_pos + 6..];
        let Some(href_end) = after_href.find('"') else {
            continue;
        };
        let url = decode_entities(&after_href[..href_end]);
        let Some(a_gt) = a_slice.find('>') else {
            continue;
        };
        let Some(a_close) = a_slice[a_gt + 1..].find("</a>") else {
            continue;
        };
        let title = clean_html_text(&a_slice[a_gt + 1..a_gt + 1 + a_close]);
        let snippet = block
            .find("<p")
            .and_then(|p_idx| {
                let ps = &block[p_idx..];
                let gt = ps.find('>')?;
                let end = ps[gt + 1..].find("</p>")?;
                Some(clean_html_text(&ps[gt + 1..gt + 1 + end]))
            })
            .unwrap_or_default();
        if !title.is_empty() && (url.starts_with("http://") || url.starts_with("https://")) {
            hits.push(WebSearchHit {
                title: truncate(&title, 96),
                url: truncate(&url, 160),
                snippet: truncate(&snippet, 200),
            });
            if hits.len() >= 6 {
                break;
            }
        }
    }
    hits
}

pub fn parse_ddg_html(html: &str) -> Vec<WebSearchHit> {
    let mut hits = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("result__a") {
        rest = &rest[pos + 9..];
        let block = &rest[..rest.len().min(2500)];
        let url = block
            .find("href=\"")
            .and_then(|h| {
                let s = &block[h + 6..];
                let e = s.find('"')?;
                Some(decode_entities(&s[..e]))
            })
            .unwrap_or_default();
        let title = block
            .find('>')
            .and_then(|gt| {
                let s = &block[gt + 1..];
                let e = s.find("</a>")?;
                Some(clean_html_text(&s[..e]))
            })
            .unwrap_or_default();
        let snippet = block
            .find("result__snippet")
            .and_then(|sp| {
                let s = &block[sp..];
                let gt = s.find('>')?;
                let e = s[gt + 1..].find("</")?;
                Some(clean_html_text(&s[gt + 1..gt + 1 + e]))
            })
            .unwrap_or_default();
        if !title.is_empty() {
            hits.push(WebSearchHit {
                title: truncate(&title, 96),
                url: truncate(&url, 160),
                snippet: truncate(&snippet, 200),
            });
            if hits.len() >= 6 {
                break;
            }
        }
    }
    hits
}

fn clean_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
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
    let decoded = decode_entities(&out);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

pub fn url_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else if *b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bing_search_result_cards_cleanly() {
        let sample = r#"
            <li class="b_algo">
                <h2><a href="https://github.com/dcc-mcp/dcc-mcp-core">DCC-MCP Core &amp; Ecosystem</a></h2>
                <p>Unified Model Context Protocol bridge for <strong>Maya</strong> and Blender.</p>
            </li>
        "#;
        let hits = parse_bing_html(sample);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "DCC-MCP Core & Ecosystem");
        assert_eq!(hits[0].url, "https://github.com/dcc-mcp/dcc-mcp-core");
        assert_eq!(
            hits[0].snippet,
            "Unified Model Context Protocol bridge for Maya and Blender."
        );
    }

    #[test]
    fn url_encode_handles_utf8_and_spaces() {
        assert_eq!(url_encode("DCC MCP"), "DCC+MCP");
        assert!(url_encode("\u{6DF1}\u{5733}\u{5929}\u{6C14}").starts_with('%'));
    }

    #[test]
    fn session_memory_records_and_formats_recent_turns() {
        record_turn(
            "search dcc-mcp",
            "chrome",
            "search dcc-mcp and summarize",
            "Summarized DCC-MCP on screen",
            true,
        );
        let last = last_turn().unwrap();
        assert_eq!(last.app, "chrome");
        let block = format_prompt_block().unwrap();
        assert!(block.contains("RECENT_SESSION_MEMORY"));
        assert!(block.contains("search dcc-mcp"));
    }
}

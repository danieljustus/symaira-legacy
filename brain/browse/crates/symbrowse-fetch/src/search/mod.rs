//! Keyless search sources: result-page parsing, challenge detection and RRF merge.
//!
//! Every source is fetched through the session's own transport (a browser
//! engine renders the HTML result page, the static pipeline fetches a keyless
//! JSON API), so this module never opens a network connection itself. It turns
//! the fetched body into ranked hits and detects a bot challenge page, which
//! the daemon reports per source instead of pretending the source had no
//! results.

pub mod antibot;
pub mod challenge;
mod parse;

use url::{Url, form_urlencoded};

pub use antibot::Locale;
pub use challenge::Challenge;

/// Default number of merged results.
pub const DEFAULT_LIMIT: usize = 10;
/// Upper bound for `--limit`; keeps one search from fetching unbounded pages.
pub const MAX_LIMIT: usize = 50;
/// Reciprocal-rank-fusion constant of the original RRF paper (Cormack et al.).
pub const RRF_K: f64 = 60.0;

/// How a source is fetched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceKind {
    /// A rendered HTML result page (needs a browser-backed engine).
    Html,
    /// A keyless JSON API (fetched by the static pipeline).
    Json,
}

/// One keyless search source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Source {
    pub name: &'static str,
    pub kind: SourceKind,
    /// Result page or endpoint; the query is appended by [`search_url`].
    pub endpoint: &'static str,
}

/// Sources in default merge order.
pub const SOURCES: [Source; 3] = [
    Source {
        name: "duckduckgo",
        kind: SourceKind::Html,
        endpoint: "https://html.duckduckgo.com/html/",
    },
    Source {
        name: "mojeek",
        kind: SourceKind::Html,
        endpoint: "https://www.mojeek.com/search",
    },
    Source {
        name: "wikipedia",
        kind: SourceKind::Json,
        endpoint: "https://en.wikipedia.org/w/api.php",
    },
];

/// A single hit as the source ranked it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// A hit after reciprocal-rank fusion.
#[derive(Clone, Debug, PartialEq)]
pub struct Merged {
    pub title: String,
    pub url: String,
    pub snippet: String,
    /// Source that contributed the best (lowest) rank for this URL.
    pub source: String,
    /// Fused score; only comparable within one search.
    pub score: f64,
}

#[must_use]
pub fn sources() -> &'static [Source] {
    &SOURCES
}

#[must_use]
pub fn source(name: &str) -> Option<&'static Source> {
    SOURCES.iter().find(|source| source.name == name)
}

#[must_use]
pub fn source_names() -> Vec<&'static str> {
    SOURCES.iter().map(|source| source.name).collect()
}

/// Result page or API URL for `query`.
#[must_use]
pub fn search_url(source: &Source, query: &str, limit: usize) -> String {
    search_url_with_locale(source, query, limit, None)
}

/// Result page or API URL for `query`, asking for `locale` where the source
/// accepts it.
///
/// Only the keyless JSON API has a language parameter (`uselang`); the rendered
/// result pages take their language from the browser, which inherits the
/// person's locale from the daemon process. A locale whose base language is
/// `en` adds nothing, so an English system keeps byte-identical URLs.
#[must_use]
pub fn search_url_with_locale(
    source: &Source,
    query: &str,
    limit: usize,
    locale: Option<&Locale>,
) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    match source.kind {
        SourceKind::Html => {
            serializer.append_pair("q", query);
        }
        SourceKind::Json => {
            serializer.append_pair("action", "query");
            serializer.append_pair("list", "search");
            serializer.append_pair("srsearch", query);
            serializer.append_pair("srlimit", &limit.to_string());
            serializer.append_pair("srprop", "snippet");
            serializer.append_pair("format", "json");
            serializer.append_pair("utf8", "1");
            if let Some(locale) = locale
                && locale.base_language() != "en"
            {
                serializer.append_pair("uselang", locale.base_language());
            }
        }
    }
    let query = serializer.finish();
    let separator = if source.endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    format!("{}{separator}{query}", source.endpoint)
}

/// Parses a fetched body into ranked hits (document order = source rank).
#[must_use]
pub fn parse(source: &Source, body: &str, base: &str, limit: usize) -> Vec<Hit> {
    let mut hits = match source.kind {
        SourceKind::Html => match source.name {
            "duckduckgo" => parse::duckduckgo(body, base),
            "mojeek" => parse::mojeek(body, base),
            _ => Vec::new(),
        },
        SourceKind::Json => match source.name {
            "wikipedia" => parse::wikipedia(body),
            _ => Vec::new(),
        },
    };
    hits.retain(|hit| !hit.url.is_empty() && (!hit.title.is_empty() || !hit.snippet.is_empty()));
    hits.truncate(limit);
    hits
}

/// Stable normal form used for de-duplication across sources.
///
/// The key (never the displayed URL) uses `https` for both web schemes, drops
/// `www.`, the fragment and tracking parameters, and trims a trailing slash, so
/// the same page from two sources collapses into one result.
#[must_use]
pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return trimmed.to_ascii_lowercase();
    };
    parsed.set_fragment(None);
    if matches!(parsed.scheme(), "http" | "https") {
        let _ = parsed.set_scheme("https");
    }
    if let Some(host) = parsed.host_str().map(str::to_owned) {
        let bare = host.strip_prefix("www.").unwrap_or(&host).to_owned();
        if bare != host {
            let _ = parsed.set_host(Some(&bare));
        }
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| !is_tracking(key))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        let mut serializer = form_urlencoded::Serializer::new(String::new());
        for (key, value) in kept {
            serializer.append_pair(&key, &value);
        }
        parsed.set_query(Some(&serializer.finish()));
    }
    let path = parsed.path().to_owned();
    if path.len() > 1 && path.ends_with('/') {
        parsed.set_path(path.trim_end_matches('/'));
    }
    parsed.to_string()
}

fn is_tracking(key: &str) -> bool {
    let lowered = key.to_ascii_lowercase();
    lowered.starts_with("utm_")
        || matches!(
            lowered.as_str(),
            "fbclid" | "gclid" | "mc_cid" | "mc_eid" | "ref" | "ref_src" | "rut" | "spm"
        )
}

/// Reciprocal-rank fusion over per-source hit lists.
///
/// A URL keeps the title and snippet of the source that ranked it best, gains
/// `1 / (RRF_K + rank)` per contributing source and is returned best-first.
#[must_use]
pub fn merge(per_source: &[(String, Vec<Hit>)], limit: usize) -> Vec<Merged> {
    struct Entry {
        merged: Merged,
        key: String,
        best_rank: usize,
        best_source: usize,
        first_seen: usize,
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut order = 0usize;
    for (source_index, (name, hits)) in per_source.iter().enumerate() {
        for (position, hit) in hits.iter().enumerate() {
            let rank = position + 1;
            let normalized = normalize_url(&hit.url);
            if normalized.is_empty() {
                continue;
            }
            let score = 1.0 / (RRF_K + rank as f64);
            order += 1;
            match entries.iter_mut().find(|entry| entry.key == normalized) {
                Some(entry) => {
                    entry.merged.score += score;
                    if rank < entry.best_rank {
                        entry.best_rank = rank;
                        entry.best_source = source_index;
                        entry.merged.title = hit.title.clone();
                        entry.merged.snippet = hit.snippet.clone();
                        entry.merged.source = name.clone();
                    }
                }
                None => entries.push(Entry {
                    merged: Merged {
                        title: hit.title.clone(),
                        url: hit.url.clone(),
                        snippet: hit.snippet.clone(),
                        source: name.clone(),
                        score,
                    },
                    key: normalized,
                    best_rank: rank,
                    best_source: source_index,
                    first_seen: order,
                }),
            }
        }
    }
    entries.sort_by(|left, right| {
        right
            .merged
            .score
            .partial_cmp(&left.merged.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.best_source.cmp(&right.best_source))
            .then_with(|| left.best_rank.cmp(&right.best_rank))
            .then_with(|| left.first_seen.cmp(&right.first_seen))
    });
    entries
        .into_iter()
        .take(limit)
        .map(|entry| entry.merged)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(title: &str, url: &str) -> Hit {
        Hit {
            title: title.to_owned(),
            url: url.to_owned(),
            snippet: String::new(),
        }
    }

    #[test]
    fn normalize_collapses_www_fragment_trailing_slash_and_tracking() {
        let base = normalize_url("https://example.org/docs/page/");
        for variant in [
            "https://www.example.org/docs/page",
            "https://EXAMPLE.org/docs/page#section",
            "https://example.org/docs/page?utm_source=x&utm_medium=y",
            "http://example.org/docs/page/?fbclid=1",
        ] {
            assert_eq!(
                normalize_url(variant),
                "https://example.org/docs/page",
                "{variant}"
            );
        }
        assert_eq!(
            normalize_url("https://example.org/"),
            "https://example.org/"
        );
        assert_eq!(base, "https://example.org/docs/page");
    }

    #[test]
    fn normalize_keeps_meaningful_query_parameters() {
        assert_eq!(
            normalize_url("https://example.org/view?id=7"),
            "https://example.org/view?id=7"
        );
    }

    #[test]
    fn merge_keeps_the_seen_url_when_only_the_scheme_differs() {
        // The normalized key is scheme-insensitive, the shown URL is not: a page
        // that only a source offered over `http` must not be linked as `https`.
        let per_source = vec![(
            "mojeek".to_owned(),
            vec![hit("Plain", "http://example.org/plain")],
        )];
        let merged = merge(&per_source, 10);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].url, "http://example.org/plain");
    }

    #[test]
    fn merge_dedupes_and_fuses_reciprocal_ranks() {
        let per_source = vec![
            (
                "duckduckgo".to_owned(),
                vec![
                    hit("Shared", "https://example.org/shared/"),
                    hit("Only DDG", "https://example.org/ddg"),
                ],
            ),
            (
                "mojeek".to_owned(),
                vec![hit("Shared again", "https://www.example.org/shared")],
            ),
        ];
        let merged = merge(&per_source, 10);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].url, "https://example.org/shared/");
        assert_eq!(merged[0].title, "Shared");
        assert_eq!(merged[0].source, "duckduckgo");
        let expected = 1.0 / (RRF_K + 1.0) + 1.0 / (RRF_K + 1.0);
        assert!((merged[0].score - expected).abs() < 1e-12);
        assert_eq!(merged[1].title, "Only DDG");
    }

    #[test]
    fn merge_prefers_the_source_with_the_better_rank_for_the_shown_hit() {
        let per_source = vec![
            (
                "duckduckgo".to_owned(),
                vec![
                    hit("Other", "https://example.org/other"),
                    hit("Low", "https://example.org/target"),
                ],
            ),
            (
                "mojeek".to_owned(),
                vec![hit("Best", "https://example.org/target")],
            ),
        ];
        let merged = merge(&per_source, 10);
        assert_eq!(merged[0].url, "https://example.org/target");
        assert_eq!(merged[0].title, "Best");
        assert_eq!(merged[0].source, "mojeek");
    }

    #[test]
    fn merge_honours_the_limit_and_source_order_ties() {
        let per_source = vec![
            (
                "duckduckgo".to_owned(),
                vec![hit("A", "https://a.example/")],
            ),
            ("mojeek".to_owned(), vec![hit("B", "https://b.example/")]),
        ];
        let merged = merge(&per_source, 1);
        assert_eq!(merged.len(), 1);
        // Equal score: the earlier source wins the tie.
        assert_eq!(merged[0].source, "duckduckgo");
    }

    #[test]
    fn search_urls_encode_the_query_per_source() {
        let duckduckgo = source("duckduckgo").expect("duckduckgo");
        assert_eq!(
            search_url(duckduckgo, "rust async", 10),
            "https://html.duckduckgo.com/html/?q=rust+async"
        );
        let mojeek = source("mojeek").expect("mojeek");
        assert_eq!(
            search_url(mojeek, "a&b", 10),
            "https://www.mojeek.com/search?q=a%26b"
        );
        let wikipedia = source("wikipedia").expect("wikipedia");
        let url = search_url(wikipedia, "rust async", 5);
        assert!(url.starts_with("https://en.wikipedia.org/w/api.php?"));
        assert!(url.contains("srsearch=rust+async"));
        assert!(url.contains("srlimit=5"));
    }

    #[test]
    fn every_source_is_addressable_by_name() {
        assert_eq!(source_names(), vec!["duckduckgo", "mojeek", "wikipedia"]);
        assert!(source("nope").is_none());
    }

    #[test]
    fn the_json_source_follows_the_person_s_language() {
        let wikipedia = source("wikipedia").expect("wikipedia");
        let german = Locale {
            language: "de-DE".to_owned(),
            accept_language: "de-DE,de;q=0.9,en;q=0.8".to_owned(),
            time_zone: "Europe/Berlin".to_owned(),
        };
        let localized = search_url_with_locale(wikipedia, "rust", 5, Some(&german));
        assert!(localized.contains("uselang=de"), "{localized}");
        // An English system keeps the URL exactly as before.
        let english = Locale {
            language: "en-US".to_owned(),
            accept_language: "en-US,en;q=0.9".to_owned(),
            time_zone: "UTC".to_owned(),
        };
        assert_eq!(
            search_url_with_locale(wikipedia, "rust", 5, Some(&english)),
            search_url(wikipedia, "rust", 5)
        );
        // A rendered result page has no locale parameter: the browser carries it.
        let duckduckgo = source("duckduckgo").expect("duckduckgo");
        assert_eq!(
            search_url_with_locale(duckduckgo, "rust", 5, Some(&german)),
            "https://html.duckduckgo.com/html/?q=rust"
        );
    }
}

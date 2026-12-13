//! The `search` daemon command: keyless sources through the session transport.
//!
//! Every source is fetched with the same frame the CLI uses for one page
//! (`read` for a rendered result page, `fetch.url` for a keyless JSON API), so
//! the policy gate, the SSRF guard and the action journal apply per source
//! exactly as they do for `open` and `read`. The command only merges what the
//! sources ranked and reports, per source, whether the answer was `ok`,
//! `challenge`, `cool_down`, `error` or `timeout`.
//!
//! Since #1558 the command runs the engine-independent anti-bot layer of
//! [`symbrowse_fetch::search::antibot`]: sources are paced per source, a source
//! that answered with a challenge is left alone for a cool-down and the next
//! source answers instead, consent and cookies of a source survive in a saved
//! per-source profile, and the locale handed to the sources is the person's own.

use std::time::Duration;

use serde_json::{Value, json};
use symbrowse_fetch::search::{self, SourceKind, antibot::Remaining};

use super::{DispatchRuntime, malformed, object_args, required_string, search_antibot};
use crate::{DaemonError, Frame, HandlerResult, OperationContext, codes};

/// Upper bound for one source; a slow source cannot eat the whole budget of a
/// search that still has sources to query.
const PER_SOURCE_TIMEOUT: Duration = Duration::from_secs(25);
/// The Wikipedia API answers a JSON document; the static pipeline must not
/// truncate it, or the response stops being JSON.
const API_MAX_CHARS: usize = 2_000_000;

#[derive(Clone, Debug)]
struct SourceStatus {
    source: String,
    status: &'static str,
    count: usize,
    url: String,
    challenge: Option<&'static str>,
    code: Option<String>,
    error: Option<String>,
    /// Human-readable reason for `cool_down` (and the next step after a
    /// challenge), so a person reading `sources[]` knows why a source was
    /// silently skipped otherwise.
    note: Option<String>,
    /// Seconds until a cooling source may be asked again.
    retry_after_seconds: Option<u64>,
}

impl SourceStatus {
    fn ok(source: &str, url: &str, count: usize) -> Self {
        Self {
            source: source.to_owned(),
            status: "ok",
            count,
            url: url.to_owned(),
            challenge: None,
            code: None,
            error: None,
            note: None,
            retry_after_seconds: None,
        }
    }

    /// A source left alone because it answered with a challenge earlier.
    fn cool_down(source: &search::Source, url: &str, skip: &Remaining) -> Self {
        let mut status = Self::ok(source.name, url, 0);
        status.status = "cool_down";
        status.challenge = Some(skip.family);
        status.retry_after_seconds = Some(search_antibot::retry_after_seconds(skip));
        status.note = Some(search_antibot::cool_down_note(skip));
        status
    }

    fn value(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("source".into(), json!(self.source));
        map.insert("status".into(), json!(self.status));
        map.insert("count".into(), json!(self.count));
        map.insert("url".into(), json!(self.url));
        if let Some(kind) = self.challenge {
            map.insert("challenge".into(), json!(kind));
        }
        if let Some(seconds) = self.retry_after_seconds {
            map.insert("retry_after_seconds".into(), json!(seconds));
        }
        if let Some(note) = &self.note {
            map.insert("note".into(), json!(note));
        }
        if let Some(code) = &self.code {
            map.insert("code".into(), json!(code));
        }
        if let Some(error) = &self.error {
            map.insert("error".into(), json!(error));
        }
        Value::Object(map)
    }
}

impl DispatchRuntime {
    pub(super) async fn search_command(
        &self,
        frame: &Frame,
        operation: &OperationContext,
    ) -> HandlerResult {
        let args = object_args(frame)?;
        let query = required_string(args, "query")?.to_owned();
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(search::DEFAULT_LIMIT, |value| value as usize)
            .clamp(1, search::MAX_LIMIT);
        let selected = match args.get("sources") {
            None | Some(Value::Null) => search::sources().to_vec(),
            Some(value) => {
                let names = source_names(value)?;
                let mut sources = Vec::with_capacity(names.len());
                for name in names {
                    sources.push(*search::source(&name).ok_or_else(|| {
                        malformed(format!(
                            "unknown search source {name:?}: use one of {}",
                            search::source_names().join(", ")
                        ))
                    })?);
                }
                sources
            }
        };
        if selected.is_empty() {
            return Err(malformed("search requires at least one source"));
        }
        let static_transport = self.spec.mode == "static" || self.spec.engine == "static";
        if static_transport
            && selected
                .iter()
                .any(|source| source.kind == SourceKind::Html)
        {
            return Err(DaemonError {
                code: codes::OPERATION_FAILED.into(),
                message: "search needs a browser-backed engine for rendered result pages".into(),
                hint: "start the session with --engine chrome, firefox, safari-attach, safari-bidi or webkit-helper; \
                       only API sources work on the static engine"
                    .into(),
                retryable: Some(false),
                ..Default::default()
            });
        }

        let mut statuses = Vec::with_capacity(selected.len());
        let mut per_source: Vec<(String, Vec<search::Hit>)> = Vec::with_capacity(selected.len());
        // The anti-bot layer decides which sources this search queries, in which
        // order, and how long it waits before asking the same source again.
        let locale = search_antibot::locale(&self.spec.session);
        let plan = search_antibot::plan(&self.spec.session, &selected, search_antibot::now());
        let mut queried: Vec<search::Source> = Vec::with_capacity(plan.queries);
        for step in &plan.steps {
            let source = step.source;
            let url = search::search_url_with_locale(source, &query, limit, Some(&locale));
            if let Some(skip) = step.skip {
                statuses.push(SourceStatus::cool_down(source, &url, &skip));
                continue;
            }
            queried.push(*source);
            let wait =
                search_antibot::wait_before(&self.spec.session, source, search_antibot::now());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            // Consent and cookies of this source, restored once per session from
            // the encrypted state store.
            self.restore_source_profile(frame, source, operation).await;
            let outcome = self.fetch_source(frame, source, &url, operation).await;
            let now = search_antibot::now();
            match outcome {
                Ok(body) => {
                    let hits = search::parse(source, &body, &url, limit);
                    if hits.is_empty()
                        && let Some(challenge) = search::challenge::detect(&body)
                    {
                        let skip = search_antibot::record_challenge(
                            &self.spec.session,
                            source.name,
                            challenge.kind,
                            now,
                        );
                        let mut status = SourceStatus::cool_down(source, &url, &skip);
                        status.status = "challenge";
                        status.count = 0;
                        statuses.push(status);
                        continue;
                    }
                    search_antibot::record_success(&self.spec.session, source.name);
                    // A served page is where the source hands out its consent
                    // cookie, so this is the moment to keep it.
                    self.save_source_profile(frame, source, operation).await;
                    let status = SourceStatus::ok(source.name, &url, hits.len());
                    statuses.push(status);
                    per_source.push((source.name.to_owned(), hits));
                }
                Err(Failure::Timeout) => {
                    let mut status = SourceStatus::ok(source.name, &url, 0);
                    status.status = "timeout";
                    status.code = Some(codes::OPERATION_TIMEOUT.to_owned());
                    status.error = Some("source did not answer within the search budget".into());
                    statuses.push(status);
                }
                Err(Failure::Error(error)) => {
                    let mut status = SourceStatus::ok(source.name, &url, 0);
                    status.status = "error";
                    status.code = Some(error.code.clone());
                    status.error = Some(error.message.clone());
                    statuses.push(status);
                }
            }
        }

        let answered = statuses
            .iter()
            .any(|status| matches!(status.status, "ok" | "challenge"));
        if !answered {
            let first = statuses.first();
            let mut error = first.map_or_else(
                || malformed("search did not query a source"),
                |status| DaemonError {
                    code: status
                        .code
                        .clone()
                        .unwrap_or_else(|| codes::OPERATION_FAILED.into()),
                    message: status
                        .error
                        .clone()
                        .unwrap_or_else(|| "search failed".to_owned()),
                    ..Default::default()
                },
            );
            error.details = Some(json!({
                "sources": statuses.iter().map(SourceStatus::value).collect::<Vec<_>>(),
            }));
            return Err(error);
        }

        let merged = search::merge(&per_source, limit);
        let engine = self.spec.engine.clone();
        let results: Vec<Value> = merged
            .into_iter()
            .enumerate()
            .map(|(index, hit)| {
                json!({
                    "title": hit.title,
                    "url": hit.url,
                    "snippet": hit.snippet,
                    "source": hit.source,
                    "rank": index + 1,
                    "engine": engine,
                })
            })
            .collect();
        Ok((
            Some(json!({
                "query": query,
                "engine": engine,
                "limit": limit,
                "sources": statuses.iter().map(SourceStatus::value).collect::<Vec<_>>(),
                "anti_bot": search_antibot::report(&self.spec.session, &queried, &self.spec.engine),
                "results": results,
            })),
            Vec::new(),
        ))
    }

    /// Fetches one source body through the session transport.
    async fn fetch_source(
        &self,
        frame: &Frame,
        source: &search::Source,
        url: &str,
        operation: &OperationContext,
    ) -> Result<String, Failure> {
        let (cmd, args) = match source.kind {
            SourceKind::Html => ("read", json!({ "url": url })),
            SourceKind::Json => (
                "fetch.url",
                json!({ "url": url, "raw": true, "max_chars": API_MAX_CHARS }),
            ),
        };
        let request = Frame {
            cmd: cmd.to_owned(),
            args: Some(args),
            session: frame.session.clone(),
            retrieval_surface: frame.retrieval_surface.clone(),
            ..Frame::default()
        };
        let budget = operation.remaining().min(PER_SOURCE_TIMEOUT);
        if budget.is_zero() {
            return Err(Failure::Timeout);
        }
        let result = tokio::time::timeout(
            budget,
            // `search` reaches `dispatch` again for each source; the box breaks
            // the otherwise infinitely sized recursive future.
            Box::pin(self.dispatch(request, operation.clone())),
        )
        .await
        .map_err(|_| Failure::Timeout)?;
        let (data, _warnings) = result.map_err(Failure::Error)?;
        let body = data.as_ref().and_then(|data| match source.kind {
            SourceKind::Html => data.get("html").and_then(Value::as_str),
            SourceKind::Json => data.get("content").and_then(Value::as_str),
        });
        match body {
            Some(body) => Ok(body.to_owned()),
            None => Err(Failure::Error(DaemonError {
                code: codes::OPERATION_FAILED.into(),
                message: format!("source {:?} answered without a page body", source.name),
                ..Default::default()
            })),
        }
    }
}

enum Failure {
    Timeout,
    Error(DaemonError),
}

fn source_names(value: &Value) -> Result<Vec<String>, DaemonError> {
    match value {
        Value::String(list) => Ok(list
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect()),
        Value::Array(entries) => entries
            .iter()
            .map(|entry| {
                entry
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| malformed("search sources must be strings"))
            })
            .collect(),
        _ => Err(malformed(
            "search sources must be a comma-separated string or an array of strings",
        )),
    }
}

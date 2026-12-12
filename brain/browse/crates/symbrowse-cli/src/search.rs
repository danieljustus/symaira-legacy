//! `symbrowse search`: merged keyless web search through the session engine.
//!
//! The daemon owns the sources and the merge; this handler validates the flags,
//! sends one `search` frame and renders the answer. `--json` prints the
//! daemon's stable snake_case document unchanged, so the CLI and the MCP tool
//! report the same result schema.

use serde_json::{Map, Value, json};

use crate::app::{CliError, Ctx, Handled, daemon_request_with_engine, response_error};

pub fn search(ctx: &mut Ctx<'_>, args: &[String]) -> Handled {
    let query = args.first().map(|value| value.trim()).unwrap_or_default();
    if query.is_empty() {
        return Err(CliError::invalid_args("search requires a query"));
    }
    let mut request = Map::new();
    request.insert("query".into(), json!(query));
    let sources = ctx.flags.string("sources", "");
    let sources = sources
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !sources.is_empty() {
        request.insert("sources".into(), json!(sources));
    }
    if ctx.flags.changed("limit") {
        let limit = ctx.flags.int("limit", 0);
        if limit <= 0 {
            return Err(CliError::invalid_args("--limit must be a positive integer"));
        }
        request.insert("limit".into(), json!(limit));
    }
    let engine = ctx
        .flags
        .changed("engine")
        .then(|| ctx.flags.string("engine", ""));
    let response = daemon_request_with_engine(
        &ctx.flags.string("session", "default"),
        "search",
        Some(Value::Object(request)),
        None,
        engine.as_deref(),
    )?;
    if !response.success {
        return Err(response_error(&response));
    }
    if ctx.structured() {
        return ctx.write_response(&response);
    }
    write_human(ctx, response.data.as_ref().unwrap_or(&Value::Null));
    Ok(())
}

fn write_human(ctx: &mut Ctx<'_>, data: &Value) {
    let text = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
    let number = |key: &str| data.get(key).and_then(Value::as_u64).unwrap_or_default();
    ctx.println(&format!(
        "search {:?} (engine {}, limit {})",
        text("query"),
        text("engine"),
        number("limit")
    ));
    let sources = data
        .get("sources")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !sources.is_empty() {
        ctx.println("");
        ctx.println("sources:");
        let width = sources
            .iter()
            .filter_map(|source| source.get("source").and_then(Value::as_str))
            .map(str::len)
            .max()
            .unwrap_or(0);
        for source in &sources {
            let name = source
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let status = source
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let count = source.get("count").and_then(Value::as_u64).unwrap_or(0);
            let detail = match status {
                "ok" => format!("{count} result(s)"),
                "challenge" => format!(
                    "challenge ({}), next ask in {}s",
                    source
                        .get("challenge")
                        .and_then(Value::as_str)
                        .unwrap_or("unclassified"),
                    source
                        .get("retry_after_seconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                ),
                "cool_down" => format!(
                    "cooling down after {} (retry in {}s)",
                    source
                        .get("challenge")
                        .and_then(Value::as_str)
                        .unwrap_or("a challenge"),
                    source
                        .get("retry_after_seconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                ),
                other => source
                    .get("error")
                    .and_then(Value::as_str)
                    .map_or_else(|| other.to_owned(), |error| format!("{other}: {error}")),
            };
            ctx.println(&format!("  {name:<width$}  {status:<9}  {detail}"));
        }
    }
    let results = data
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    ctx.println("");
    if results.is_empty() {
        ctx.println("no results");
        return;
    }
    for result in &results {
        let rank = result.get("rank").and_then(Value::as_u64).unwrap_or(0);
        let title = result
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let url = result
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let snippet = result
            .get("snippet")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let source = result
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default();
        ctx.println(&format!("{rank:>2}. {title}"));
        ctx.println(&format!("    {url}"));
        if !snippet.is_empty() {
            ctx.println(&format!("    {snippet}"));
        }
        ctx.println(&format!("    [{source}]"));
    }
}

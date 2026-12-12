//! Engine-independent anti-bot layer for the keyless search sources (#1558).
//!
//! Search is the one place where symbrowse talks to sources that actively
//! refuse unattended browsers. The layer here owns the decisions that do not
//! belong to an engine adapter: how fast one source may be asked again
//! ([`Pacer`]), how long a source is left alone after it answered with a
//! challenge ([`Cooldowns`]), which sources a single search queries in which
//! order ([`plan`]), and the locale identity a source sees ([`Locale`]).
//!
//! Everything is pure and clock-injected: every function takes the current
//! monotonic time as a [`Duration`] and the jitter comes from a seeded
//! generator, so unit tests never sleep and never depend on the machine clock.
//! Nothing here opens a connection, solves a CAPTCHA or contacts a
//! third-party solving service.

use std::collections::BTreeMap;
use std::time::Duration;

use super::{Source, SourceKind};

/// Prefix of the per-source profile the daemon saves through the encrypted
/// state store, so consent banners and cookies survive a daemon restart.
pub const PROFILE_PREFIX: &str = "search-";

/// Name of the saved profile of one source (`search-duckduckgo`).
#[must_use]
pub fn profile_state_name(source: &str) -> String {
    format!("{PROFILE_PREFIX}{source}")
}

/// True when a saved per-source profile can be persisted on this engine.
///
/// `state.save`/`state.load` are implemented for the CDP engines (Chrome, and
/// Safari through the attach runtime). The static transport has no browser and
/// the Firefox session does not route the state commands, so the layer simply
/// keeps no profile there instead of pretending to have one.
#[must_use]
pub fn profiles_supported(engine: &str) -> bool {
    matches!(engine, "chrome" | "safari-attach" | "safari-bidi")
}

// ---------------------------------------------------------------- pacing

/// Per-source pacing between two requests to the same source.
///
/// A rendered result page is far more expensive for the source than a JSON API
/// call, so the two classes get different base intervals.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pacing {
    /// Minimum distance between two HTML result-page requests.
    pub html: Duration,
    /// Minimum distance between two JSON API requests.
    pub json: Duration,
    /// Upper bound of the uniform jitter added on top of the base interval.
    pub jitter: Duration,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            html: Duration::from_millis(2_500),
            json: Duration::from_millis(800),
            jitter: Duration::from_millis(750),
        }
    }
}

impl Pacing {
    /// Base interval for one source class.
    #[must_use]
    pub fn base(&self, kind: SourceKind) -> Duration {
        match kind {
            SourceKind::Html => self.html,
            SourceKind::Json => self.json,
        }
    }
}

/// Deterministic jitter for one source and one pacing slot.
///
/// The value is derived from the session seed, the source name and the slot, so
/// the same seed always produces the same sequence (testable) while consecutive
/// slots of one source never share the same offset. The result lies in
/// `0..=span`.
#[must_use]
pub fn jitter_for(seed: u64, source: &str, slot: Duration, span: Duration) -> Duration {
    let span = span.as_millis() as u64;
    if span == 0 {
        return Duration::ZERO;
    }
    let mut state = seed
        ^ fnv1a(source).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (slot.as_millis() as u64).wrapping_mul(0xD1B5_4A32_D192_ED03);
    Duration::from_millis(splitmix64(&mut state) % (span + 1))
}

/// Records the last request slot per source and hands out the wait before the
/// next one. Never sleeps itself; the caller awaits the returned duration.
#[derive(Clone, Debug)]
pub struct Pacer {
    pacing: Pacing,
    seed: u64,
    slots: BTreeMap<&'static str, Duration>,
}

impl Pacer {
    #[must_use]
    pub fn new(pacing: Pacing, seed: u64) -> Self {
        Self {
            pacing,
            seed,
            slots: BTreeMap::new(),
        }
    }

    /// Reserves the next slot for `source` at `now` and returns how long to
    /// wait first. The first request of a source returns zero.
    pub fn wait_before(&mut self, source: &Source, now: Duration) -> Duration {
        let base = self.pacing.base(source.kind);
        let start = self
            .slots
            .get(source.name)
            .map_or(now, |slot| (*slot).max(now));
        let wait = start.saturating_sub(now);
        let jitter = jitter_for(self.seed, source.name, start, self.pacing.jitter);
        self.slots.insert(source.name, start + base + jitter);
        wait
    }

    /// The pacing slot of `source`, if it was queried before.
    #[must_use]
    pub fn last_slot(&self, source: &str) -> Option<Duration> {
        self.slots.get(source).copied()
    }
}

fn fnv1a(value: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

// -------------------------------------------------------------- cool-down

/// Cool-down after the first challenge of a source.
pub const BASE_COOLDOWN: Duration = Duration::from_secs(600);
/// Cool-down never grows past this, however often a source refuses.
pub const MAX_COOLDOWN: Duration = Duration::from_secs(3_600);

/// Why and until when a source is left alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Remaining {
    /// Time left before the source may be asked again.
    pub retry_after: Duration,
    /// Challenge family that triggered the cool-down.
    pub family: &'static str,
    /// Consecutive challenges of this source (1 = first).
    pub streak: u32,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    until: Duration,
    family: &'static str,
    streak: u32,
}

/// Per-source cool-down registry.
///
/// A challenge doubles the cool-down of that source; one answered query clears
/// it again. The registry is engine-independent: it only tracks outcomes.
#[derive(Clone, Debug, Default)]
pub struct Cooldowns {
    entries: BTreeMap<&'static str, Entry>,
}

impl Cooldowns {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a challenge and returns the cool-down that now applies.
    pub fn record_challenge(
        &mut self,
        source: &'static str,
        family: &'static str,
        now: Duration,
    ) -> Remaining {
        let streak = self
            .entries
            .get(source)
            .map_or(1, |entry| entry.streak.saturating_add(1));
        let retry_after = cooldown_for(streak);
        self.entries.insert(
            source,
            Entry {
                until: now + retry_after,
                family,
                streak,
            },
        );
        Remaining {
            retry_after,
            family,
            streak,
        }
    }

    /// A source answered, so its challenge streak is over.
    pub fn record_success(&mut self, source: &str) {
        self.entries.remove(source);
    }

    /// Remaining cool-down of `source` at `now`, if any.
    #[must_use]
    pub fn remaining(&self, source: &str, now: Duration) -> Option<Remaining> {
        let entry = self.entries.get(source)?;
        let retry_after = entry.until.saturating_sub(now);
        (retry_after > Duration::ZERO).then_some(Remaining {
            retry_after,
            family: entry.family,
            streak: entry.streak,
        })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Cool-down for the `streak`-th consecutive challenge of one source.
#[must_use]
pub fn cooldown_for(streak: u32) -> Duration {
    let factor = 1u32 << streak.saturating_sub(1).min(8);
    (BASE_COOLDOWN * factor).min(MAX_COOLDOWN)
}

// ------------------------------------------------------- order and fallback

/// One source of a search and what happens to it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Step<'a> {
    pub source: &'a Source,
    /// Set when the source is cooling down and is not queried.
    pub skip: Option<Remaining>,
    /// True when this is the only source left and it is probed although its
    /// cool-down has not elapsed yet.
    pub probe: bool,
}

/// The ordered steps of one search.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Plan<'a> {
    pub steps: Vec<Step<'a>>,
    pub queries: usize,
    pub skips: usize,
}

impl Plan<'_> {
    /// True when at least one source is queried.
    #[must_use]
    pub fn has_queries(&self) -> bool {
        self.queries > 0
    }
}

/// Builds the fallback order of one search: request order, minus the sources
/// that are cooling down, plus a single probe when every source is cooling
/// down.
#[must_use]
pub fn plan<'a>(sources: &'a [Source], cooldowns: &Cooldowns, now: Duration) -> Plan<'a> {
    let mut steps: Vec<Step<'a>> = sources
        .iter()
        .map(|source| Step {
            source,
            skip: cooldowns.remaining(source.name, now),
            probe: false,
        })
        .collect();
    let mut queries = steps.iter().filter(|step| step.skip.is_none()).count();
    if queries == 0 && !steps.is_empty() {
        // Every source is cooling down. Querying nothing would turn a search
        // into "no source was asked"; probe the source that recovers first.
        let (index, _) = steps
            .iter()
            .enumerate()
            .min_by_key(|(_, step)| step.skip.map(|skip| skip.retry_after))
            .expect("a non-empty step list");
        steps[index].skip = None;
        steps[index].probe = true;
        queries = 1;
    }
    let skips = steps.iter().filter(|step| step.skip.is_some()).count();
    Plan {
        steps,
        queries,
        skips,
    }
}

// ----------------------------------------------------------------- locale

/// Locale identity a source sees: language tag, `Accept-Language` list and
/// time zone, all derived from the person's own system.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Locale {
    /// BCP-47-ish tag, e.g. `de-DE`.
    pub language: String,
    /// `Accept-Language` value, e.g. `de-DE,de;q=0.9,en;q=0.8`.
    pub accept_language: String,
    /// IANA time-zone name, e.g. `Europe/Berlin`.
    pub time_zone: String,
}

/// Fallback used when the environment carries no usable locale.
pub const FALLBACK_LANGUAGE: &str = "en-US";
/// Fallback time zone.
pub const FALLBACK_TIME_ZONE: &str = "UTC";

impl Locale {
    /// Derives the locale from the real process environment and `/etc/localtime`.
    #[must_use]
    pub fn system() -> Self {
        let tz = std::env::var("TZ").ok();
        let link = std::fs::read_link("/etc/localtime")
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        Self::from_parts(
            |name| std::env::var(name).ok(),
            tz.as_deref(),
            link.as_deref(),
        )
    }

    /// Pure derivation: locale variables, `TZ` and the `/etc/localtime` target.
    #[must_use]
    pub fn from_parts(
        get: impl Fn(&str) -> Option<String>,
        tz: Option<&str>,
        localtime_link: Option<&str>,
    ) -> Self {
        let raw = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| get(name).filter(|value| !value.trim().is_empty()));
        let language = raw
            .as_deref()
            .and_then(normalize_tag)
            .unwrap_or_else(|| FALLBACK_LANGUAGE.to_owned());
        let time_zone = tz
            .and_then(normalize_time_zone)
            .or_else(|| localtime_link.and_then(time_zone_from_localtime))
            .unwrap_or_else(|| FALLBACK_TIME_ZONE.to_owned());
        Self {
            accept_language: accept_language_for(&language),
            language,
            time_zone,
        }
    }

    /// Base language of the tag (`de` for `de-DE`).
    #[must_use]
    pub fn base_language(&self) -> &str {
        self.language.split('-').next().unwrap_or(&self.language)
    }
}

/// Normalises a POSIX locale (`de_DE.UTF-8@euro`) into a language tag.
///
/// Returns `None` for `C`/`POSIX`, for values without a usable language part
/// and for anything that is not plain ASCII letters/digits.
#[must_use]
pub fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let head = trimmed.split(['.', '@']).next().unwrap_or_default();
    let mut parts = head.split(['_', '-']);
    let language = parts.next().unwrap_or_default().to_ascii_lowercase();
    if !(2..=3).contains(&language.len()) || !language.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    match parts.next() {
        None => Some(language),
        Some(region) => {
            let region = region.to_ascii_uppercase();
            let valid = (region.len() == 2 && region.chars().all(|c| c.is_ascii_uppercase()))
                || (region.len() == 3 && region.chars().all(|c| c.is_ascii_digit()));
            valid.then(|| format!("{language}-{region}"))
        }
    }
}

/// `Accept-Language` value for a language tag.
#[must_use]
pub fn accept_language_for(tag: &str) -> String {
    let base = tag.split('-').next().unwrap_or(tag);
    if tag == base {
        if base == "en" {
            "en".to_owned()
        } else {
            format!("{base},en;q=0.8")
        }
    } else if base == "en" {
        format!("{tag},en;q=0.9")
    } else {
        format!("{tag},{base};q=0.9,en;q=0.8")
    }
}

/// Accepts a `TZ` value (`Europe/Berlin`, `:Europe/Berlin`, `UTC`).
#[must_use]
pub fn normalize_time_zone(raw: &str) -> Option<String> {
    let value = raw.trim().trim_start_matches(':').trim();
    let usable = !value.is_empty()
        && value.len() <= 64
        && value.is_ascii()
        && !value.contains("..")
        && !value.chars().any(|c| c.is_whitespace() || c.is_control());
    usable.then(|| value.to_owned())
}

/// Time-zone name from the `/etc/localtime` symlink target.
#[must_use]
pub fn time_zone_from_localtime(target: &str) -> Option<String> {
    let (_, tail) = target.rsplit_once("zoneinfo/")?;
    normalize_time_zone(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(name: &str) -> &'static Source {
        super::super::source(name).expect("known source")
    }

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn lookup(map: &BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> + '_ {
        move |name: &str| map.get(name).cloned()
    }

    // ---- pacing

    #[test]
    fn first_request_of_a_source_never_waits() {
        let mut pacer = Pacer::new(Pacing::default(), 7);
        for name in ["duckduckgo", "mojeek", "wikipedia"] {
            assert_eq!(
                pacer.wait_before(source(name), Duration::ZERO),
                Duration::ZERO,
                "{name}"
            );
        }
    }

    #[test]
    fn a_second_request_waits_for_the_reserved_slot() {
        let pacing = Pacing {
            html: Duration::from_millis(2_000),
            json: Duration::from_millis(500),
            jitter: Duration::ZERO,
        };
        let mut pacer = Pacer::new(pacing, 1);
        let duckduckgo = source("duckduckgo");
        assert_eq!(
            pacer.wait_before(duckduckgo, Duration::ZERO),
            Duration::ZERO
        );
        // Asked again immediately: the base interval is still owed in full.
        assert_eq!(
            pacer.wait_before(duckduckgo, Duration::from_millis(1_400)),
            Duration::from_millis(600)
        );
        // Asked again after the slot: no wait, and the next slot moves on.
        assert_eq!(
            pacer.wait_before(duckduckgo, Duration::from_millis(9_000)),
            Duration::ZERO
        );
        assert_eq!(
            pacer.last_slot("duckduckgo"),
            Some(Duration::from_millis(11_000))
        );
    }

    #[test]
    fn the_json_source_is_paced_apart_from_the_result_pages() {
        let pacing = Pacing {
            html: Duration::from_millis(3_000),
            json: Duration::from_millis(400),
            jitter: Duration::ZERO,
        };
        let mut pacer = Pacer::new(pacing, 3);
        pacer.wait_before(source("wikipedia"), Duration::ZERO);
        assert_eq!(
            pacer.wait_before(source("wikipedia"), Duration::from_millis(100)),
            Duration::from_millis(300)
        );
        assert_eq!(
            pacer.wait_before(source("mojeek"), Duration::from_millis(100)),
            Duration::ZERO,
            "one source's slot must not delay another source"
        );
    }

    #[test]
    fn jitter_stays_inside_the_band_and_is_reproducible() {
        let pacing = Pacing {
            html: Duration::from_millis(1_000),
            json: Duration::from_millis(1_000),
            jitter: Duration::from_millis(500),
        };
        let mut first = Pacer::new(pacing, 42);
        let mut second = Pacer::new(pacing, 42);
        let mut other = Pacer::new(pacing, 43);
        let mut sequence = Vec::new();
        let mut twin = Vec::new();
        let mut foreign = Vec::new();
        for step in 0..8u64 {
            let now = Duration::from_millis(step * 1_000);
            sequence.push(first.wait_before(source("duckduckgo"), now));
            twin.push(second.wait_before(source("duckduckgo"), now));
            foreign.push(other.wait_before(source("duckduckgo"), now));
        }
        assert_eq!(sequence, twin, "the same seed must replay the same waits");
        assert_ne!(sequence, foreign, "another seed must jitter differently");
        // Every request is at least the base interval after the previous one,
        // and the spacing never exceeds the base interval plus the jitter band.
        let mut previous: Option<Duration> = None;
        for step in 0..8u64 {
            let asked_at = Duration::from_millis(step * 1_000) + sequence[step as usize];
            if let Some(before) = previous {
                let spacing = asked_at - before;
                assert!(
                    spacing >= Duration::from_millis(1_000),
                    "step {step} spaced {spacing:?}"
                );
                assert!(
                    spacing <= Duration::from_millis(1_500),
                    "step {step} spaced {spacing:?}"
                );
            }
            previous = Some(asked_at);
        }
        let span = Duration::from_millis(500);
        let mut offsets: Vec<Duration> = (0..16u64)
            .map(|step| jitter_for(42, "mojeek", Duration::from_millis(step * 1_000), span))
            .collect();
        assert!(offsets.iter().all(|offset| *offset <= span), "{offsets:?}");
        offsets.sort_unstable();
        offsets.dedup();
        assert!(offsets.len() > 8, "jitter must not collapse to one value");
    }

    // ---- cool-down

    #[test]
    fn a_challenge_cools_a_source_down_and_the_streak_doubles() {
        let mut cooldowns = Cooldowns::new();
        let first =
            cooldowns.record_challenge("duckduckgo", "duckduckgo_anomaly", Duration::from_secs(0));
        assert_eq!(first.retry_after, Duration::from_secs(600));
        assert_eq!(first.streak, 1);
        assert_eq!(
            cooldowns.remaining("duckduckgo", Duration::from_secs(599)),
            Some(Remaining {
                retry_after: Duration::from_secs(1),
                family: "duckduckgo_anomaly",
                streak: 1,
            })
        );
        assert_eq!(
            cooldowns.remaining("duckduckgo", Duration::from_secs(600)),
            None,
            "the cool-down elapses exactly at retry_after"
        );
        let second = cooldowns.record_challenge(
            "duckduckgo",
            "duckduckgo_anomaly",
            Duration::from_secs(700),
        );
        assert_eq!(second.streak, 2);
        assert_eq!(second.retry_after, Duration::from_secs(1_200));
        assert_eq!(
            cooldowns.remaining("duckduckgo", Duration::from_secs(700)),
            Some(Remaining {
                retry_after: Duration::from_secs(1_200),
                family: "duckduckgo_anomaly",
                streak: 2,
            })
        );
    }

    #[test]
    fn the_cool_down_is_capped_and_per_source() {
        let mut cooldowns = Cooldowns::new();
        let mut last = Duration::ZERO;
        for second in 0..12u64 {
            last = cooldowns
                .record_challenge("mojeek", "mojeek_captcha", Duration::from_secs(second))
                .retry_after;
        }
        assert_eq!(last, MAX_COOLDOWN);
        assert_eq!(cooldowns.len(), 1);
        assert!(cooldowns.remaining("duckduckgo", Duration::ZERO).is_none());
    }

    #[test]
    fn an_answered_query_clears_the_cool_down_and_the_streak() {
        let mut cooldowns = Cooldowns::new();
        cooldowns.record_challenge("mojeek", "mojeek_captcha", Duration::ZERO);
        assert!(!cooldowns.is_empty());
        cooldowns.record_success("mojeek");
        assert!(cooldowns.is_empty());
        let again = cooldowns.record_challenge("mojeek", "mojeek_captcha", Duration::ZERO);
        assert_eq!(again.streak, 1, "a success restarts the streak");
        assert_eq!(again.retry_after, BASE_COOLDOWN);
    }

    // ---- order and fallback

    fn table() -> Vec<Source> {
        vec![
            *source("duckduckgo"),
            *source("mojeek"),
            *source("wikipedia"),
        ]
    }

    #[test]
    fn without_a_cool_down_every_source_is_queried_in_request_order() {
        let sources = table();
        let plan = plan(&sources, &Cooldowns::new(), Duration::ZERO);
        assert_eq!(plan.queries, 3);
        assert_eq!(plan.skips, 0);
        let names: Vec<&str> = plan.steps.iter().map(|step| step.source.name).collect();
        assert_eq!(names, vec!["duckduckgo", "mojeek", "wikipedia"]);
        assert!(
            plan.steps
                .iter()
                .all(|step| step.skip.is_none() && !step.probe)
        );
    }

    #[test]
    fn a_cooling_source_is_skipped_and_the_next_one_takes_over() {
        let mut cooldowns = Cooldowns::new();
        cooldowns.record_challenge("duckduckgo", "duckduckgo_anomaly", Duration::ZERO);
        let sources = table();
        let plan = plan(&sources, &cooldowns, Duration::from_secs(60));
        assert_eq!(plan.queries, 2, "mojeek and wikipedia stay available");
        assert_eq!(plan.skips, 1);
        let skipped = plan.steps[0];
        assert_eq!(skipped.source.name, "duckduckgo");
        assert_eq!(
            skipped.skip,
            Some(Remaining {
                retry_after: Duration::from_secs(540),
                family: "duckduckgo_anomaly",
                streak: 1,
            })
        );
        assert!(plan.steps[1].skip.is_none(), "mojeek must still be asked");
        assert!(plan.steps[2].skip.is_none());
    }

    #[test]
    fn when_every_source_cools_down_the_soonest_one_is_probed() {
        let mut cooldowns = Cooldowns::new();
        cooldowns.record_challenge("duckduckgo", "duckduckgo_anomaly", Duration::from_secs(500));
        cooldowns.record_challenge(
            "mojeek",
            "mojeek_automated_queries",
            Duration::from_secs(100),
        );
        cooldowns.record_challenge(
            "wikipedia",
            "cloudflare_challenge",
            Duration::from_secs(590),
        );
        let sources = table();
        let plan = plan(&sources, &cooldowns, Duration::from_secs(600));
        assert_eq!(plan.queries, 1);
        assert_eq!(plan.skips, 2);
        let probed: Vec<&str> = plan
            .steps
            .iter()
            .filter(|step| step.probe)
            .map(|step| step.source.name)
            .collect();
        // duckduckgo recovers at 1100s, mojeek at 700s, wikipedia at 1190s.
        assert_eq!(probed, vec!["mojeek"]);
        assert!(
            plan.steps
                .iter()
                .filter(|step| step.probe)
                .all(|step| step.skip.is_none())
        );
    }

    #[test]
    fn an_empty_selection_stays_empty() {
        let plan = plan(&[], &Cooldowns::new(), Duration::ZERO);
        assert!(!plan.has_queries());
        assert!(plan.steps.is_empty());
    }

    // ---- locale

    #[test]
    fn locale_follows_the_posix_variable_order() {
        let cases = vec![
            (
                vec![("LC_ALL", "de_DE.UTF-8"), ("LANG", "fr_FR.UTF-8")],
                "de-DE",
                "de-DE,de;q=0.9,en;q=0.8",
            ),
            (
                vec![("LC_MESSAGES", "pt_BR.UTF-8"), ("LANG", "C")],
                "pt-BR",
                "pt-BR,pt;q=0.9,en;q=0.8",
            ),
            (
                vec![("LANG", "ja_JP.UTF-8")],
                "ja-JP",
                "ja-JP,ja;q=0.9,en;q=0.8",
            ),
            (vec![("LANG", "en_GB.UTF-8")], "en-GB", "en-GB,en;q=0.9"),
            (vec![("LANG", "C")], "en-US", "en-US,en;q=0.9"),
        ];
        for (pairs, language, accept) in cases {
            let map = env(&pairs);
            let locale = Locale::from_parts(lookup(&map), None, None);
            assert_eq!(locale.language, language, "{pairs:?}");
            assert_eq!(locale.accept_language, accept, "{pairs:?}");
            assert_eq!(locale.time_zone, FALLBACK_TIME_ZONE);
        }
    }

    #[test]
    fn malformed_locales_fall_back_instead_of_leaking_into_the_request() {
        for raw in [
            "",
            " ",
            "C.UTF-8",
            "POSIX",
            "x",
            "12_34",
            "de_DE.UTF-8 extra",
        ] {
            let normalized = normalize_tag(raw);
            assert!(
                normalized
                    .as_deref()
                    .is_none_or(|tag| tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')),
                "{raw:?} -> {normalized:?}"
            );
        }
        assert_eq!(normalize_tag("de_DE.UTF-8@euro").as_deref(), Some("de-DE"));
        assert_eq!(normalize_tag("en").as_deref(), Some("en"));
        assert_eq!(normalize_tag("es-419").as_deref(), Some("es-419"));
        assert_eq!(accept_language_for("de"), "de,en;q=0.8");
        assert_eq!(accept_language_for("en"), "en");
    }

    #[test]
    fn time_zone_comes_from_tz_then_from_the_localtime_link() {
        let cases = [
            (Some("Europe/Berlin"), None, "Europe/Berlin"),
            (Some(":Europe/Berlin"), None, "Europe/Berlin"),
            (
                None,
                Some("/usr/share/zoneinfo/America/New_York"),
                "America/New_York",
            ),
            (
                Some(""),
                Some("/var/db/timezone/zoneinfo/Asia/Tokyo"),
                "Asia/Tokyo",
            ),
            (Some("../etc/passwd"), None, FALLBACK_TIME_ZONE),
            (None, Some("/etc/localtime"), FALLBACK_TIME_ZONE),
        ];
        for (tz, link, expected) in cases {
            let map = env(&[("LANG", "de_DE.UTF-8")]);
            let locale = Locale::from_parts(lookup(&map), tz, link);
            assert_eq!(locale.time_zone, expected, "tz={tz:?} link={link:?}");
        }
    }

    #[test]
    fn base_language_and_profile_names_are_stable() {
        let map = env(&[("LANG", "de_AT.UTF-8")]);
        let locale = Locale::from_parts(lookup(&map), None, None);
        assert_eq!(locale.base_language(), "de");
        assert_eq!(profile_state_name("duckduckgo"), "search-duckduckgo");
        assert!(profile_state_name("mojeek").starts_with(PROFILE_PREFIX));
    }

    #[test]
    fn profiles_are_only_persisted_where_the_state_commands_run() {
        for engine in ["chrome", "safari-attach", "safari-bidi"] {
            assert!(profiles_supported(engine), "{engine}");
        }
        for engine in ["static", "firefox", "", "nope"] {
            assert!(!profiles_supported(engine), "{engine}");
        }
    }
}

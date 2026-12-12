//! Daemon-side state of the engine-independent search anti-bot layer (#1558).
//!
//! [`symbrowse_fetch::search::antibot`] owns the decisions (pacing, cool-down,
//! fallback order, locale); this module owns their lifetime inside one daemon
//! process and the two side effects that need the session transport:
//!
//! - pacing slots and cool-downs, keyed by session name so two sessions in one
//!   process never share them;
//! - the per-source profile (`search-<source>`), restored and saved through the
//!   existing `state.load`/`state.save` commands, so consent and cookies of a
//!   source survive a daemon restart;
//! - the locale identity, derived once from the person's system.
//!
//! The layer never solves a CAPTCHA, never contacts a solving service and never
//! takes control of the session: a challenge only cools the source down and the
//! next source answers instead. Handing the session to the person stays the
//! explicit `handoff` command, which this layer does not trigger on its own.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use symbrowse_fetch::search::{
    self, SourceKind,
    antibot::{self, Cooldowns, Locale, Pacer, Pacing, Plan, Remaining},
};

use super::{DispatchRuntime, Frame, OperationContext};

/// Monotonic origin of every pacing slot and cool-down of this process.
static START: LazyLock<Instant> = LazyLock::new(Instant::now);
/// Per-session layer state. One daemon process serves one session, but a test
/// process may hold two, so the map is keyed by session name.
static SESSIONS: LazyLock<Mutex<BTreeMap<String, SessionState>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Upper bound for one profile restore or save; both are bookkeeping and must
/// never eat the search budget of the sources still to query.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(15);

struct SessionState {
    pacer: Pacer,
    cooldowns: Cooldowns,
    locale: Option<Locale>,
    /// Sources whose saved profile was restored (or found absent) once.
    restored: BTreeMap<&'static str, bool>,
    /// Sources whose profile was written once in this session.
    saved: BTreeMap<&'static str, bool>,
}

impl SessionState {
    fn new(seed: u64) -> Self {
        Self {
            pacer: Pacer::new(Pacing::default(), seed),
            cooldowns: Cooldowns::new(),
            locale: None,
            restored: BTreeMap::new(),
            saved: BTreeMap::new(),
        }
    }
}

/// Monotonic time of the layer, in milliseconds since this process started.
#[must_use]
pub(super) fn now() -> Duration {
    START.elapsed()
}

/// The pacing seed of a session: derived from the session name, so a run is
/// reproducible per session name without a random source in the daemon.
fn seed_for(session: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in session.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn with_state<T>(session: &str, update: impl FnOnce(&mut SessionState) -> T) -> T {
    let mut sessions = SESSIONS.lock().unwrap_or_else(|poison| poison.into_inner());
    let state = sessions
        .entry(session.to_owned())
        .or_insert_with(|| SessionState::new(seed_for(session)));
    update(state)
}

/// Ordered sources of one search, with the cooled-down ones marked.
#[must_use]
pub(super) fn plan<'a>(session: &str, sources: &'a [search::Source], now: Duration) -> Plan<'a> {
    with_state(session, |state| {
        antibot::plan(sources, &state.cooldowns, now)
    })
}

/// The wait owed before `source` may be asked again.
pub(super) fn wait_before(session: &str, source: &search::Source, now: Duration) -> Duration {
    with_state(session, |state| state.pacer.wait_before(source, now))
}

/// Records a challenge and returns the cool-down that now applies.
pub(super) fn record_challenge(
    session: &str,
    source: &'static str,
    family: &'static str,
    now: Duration,
) -> Remaining {
    with_state(session, |state| {
        state.cooldowns.record_challenge(source, family, now)
    })
}

/// Records that `source` answered, clearing its challenge streak.
pub(super) fn record_success(session: &str, source: &'static str) {
    with_state(session, |state| state.cooldowns.record_success(source));
}

/// Locale identity of this daemon, derived once from the person's system.
#[must_use]
pub(super) fn locale(session: &str) -> Locale {
    with_state(session, |state| {
        state.locale.get_or_insert_with(Locale::system).clone()
    })
}

/// The sentence a cooled-down source carries in `sources[].note`.
#[must_use]
pub(super) fn cool_down_note(skip: &Remaining) -> String {
    format!(
        "left alone after a {} challenge ({}x in a row); the next source answers instead",
        skip.family, skip.streak
    )
}

/// Whole seconds of a cool-down, rounded up so `0s` is never reported.
#[must_use]
pub(super) fn retry_after_seconds(skip: &Remaining) -> u64 {
    let millis = skip.retry_after.as_millis() as u64;
    millis.div_ceil(1_000).max(1)
}

/// True when this source has a restorable profile: a rendered result page on an
/// engine whose `state.save`/`state.load` are implemented.
#[must_use]
pub(super) fn profiles_enabled(engine: &str, source: &search::Source) -> bool {
    source.kind == SourceKind::Html && antibot::profiles_supported(engine)
}

/// `anti_bot` object of the search document.
#[must_use]
pub(super) fn report(session: &str, sources: &[search::Source], engine: &str) -> Value {
    let locale = locale(session);
    let mut object = json!({
        "locale": locale.language,
        "accept_language": locale.accept_language,
        "time_zone": locale.time_zone,
    });
    let profiles: Vec<Value> = sources
        .iter()
        .filter(|source| profiles_enabled(engine, source))
        .map(|source| {
            let state = antibot::profile_state_name(source.name);
            let (restored, saved) = with_state(session, |session| {
                (
                    session.restored.get(source.name).copied().unwrap_or(false),
                    session.saved.get(source.name).copied().unwrap_or(false),
                )
            });
            json!({
                "source": source.name,
                "state": state,
                "restored": restored,
                "saved": saved,
            })
        })
        .collect();
    if !profiles.is_empty() {
        object["profiles"] = Value::Array(profiles);
    }
    object
}

impl DispatchRuntime {
    /// Restores the saved profile of `source` into the session, once per
    /// session. Returns true when a profile was actually loaded.
    pub(super) async fn restore_source_profile(
        &self,
        frame: &Frame,
        source: &search::Source,
        operation: &OperationContext,
    ) -> bool {
        if !profiles_enabled(&self.spec.engine, source) {
            return false;
        }
        let state = antibot::profile_state_name(source.name);
        let first_visit = with_state(&self.spec.session, |session| {
            session.restored.insert(source.name, false).is_none()
        });
        if !first_visit {
            return false;
        }
        let exists = self
            .state_store
            .list()
            .map(|names| names.iter().any(|name| name == &state))
            .unwrap_or(false);
        if !exists {
            return false;
        }
        let request = Frame {
            cmd: "state.load".to_owned(),
            args: Some(json!({ "name": state })),
            session: frame.session.clone(),
            retrieval_surface: frame.retrieval_surface.clone(),
            ..Frame::default()
        };
        let restored = self
            .profile_command(request, operation)
            .await
            .unwrap_or_else(|error| {
                eprintln!(
                    "WARN search profile restore source={} state={} error={}",
                    source.name, state, error
                );
                false
            });
        with_state(&self.spec.session, |session| {
            session.restored.insert(source.name, restored);
        });
        restored
    }

    /// Saves the current consent/cookie state of `source`'s origin into its
    /// profile, once per session.
    pub(super) async fn save_source_profile(
        &self,
        frame: &Frame,
        source: &search::Source,
        operation: &OperationContext,
    ) -> bool {
        if !profiles_enabled(&self.spec.engine, source) {
            return false;
        }
        let already = with_state(&self.spec.session, |session| {
            session.saved.get(source.name).copied().unwrap_or(false)
        });
        if already {
            return false;
        }
        let state = antibot::profile_state_name(source.name);
        let request = Frame {
            cmd: "state.save".to_owned(),
            args: Some(json!({ "name": state })),
            session: frame.session.clone(),
            retrieval_surface: frame.retrieval_surface.clone(),
            ..Frame::default()
        };
        let saved = self
            .profile_command(request, operation)
            .await
            .unwrap_or_else(|error| {
                eprintln!(
                    "WARN search profile save source={} state={} error={}",
                    source.name, state, error
                );
                false
            });
        with_state(&self.spec.session, |session| {
            session.saved.insert(source.name, saved);
        });
        saved
    }

    async fn profile_command(
        &self,
        request: Frame,
        operation: &OperationContext,
    ) -> Result<bool, String> {
        let budget = operation.remaining().min(PROFILE_TIMEOUT);
        if budget.is_zero() {
            return Err("no operation budget left for the profile".to_owned());
        }
        let result =
            tokio::time::timeout(budget, Box::pin(self.dispatch(request, operation.clone())))
                .await
                .map_err(|_| "profile command timed out".to_owned())?;
        match result {
            Ok(_) => Ok(true),
            Err(error) => Err(format!("{}: {}", error.code, error.message)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cooled_source_gets_a_readable_note_and_a_rounded_delay() {
        let skip = Remaining {
            retry_after: Duration::from_millis(540_100),
            family: "duckduckgo_anomaly",
            streak: 2,
        };
        assert_eq!(retry_after_seconds(&skip), 541);
        assert_eq!(
            cool_down_note(&skip),
            "left alone after a duckduckgo_anomaly challenge (2x in a row); \
             the next source answers instead"
        );
        let tiny = Remaining {
            retry_after: Duration::from_millis(1),
            family: "mojeek_captcha",
            streak: 1,
        };
        assert_eq!(retry_after_seconds(&tiny), 1, "never report 0s");
    }

    #[test]
    fn every_session_keeps_its_own_cool_downs() {
        let left = "test-session-left";
        let right = "test-session-right";
        let sources = [
            *search::source("duckduckgo").expect("duckduckgo"),
            *search::source("mojeek").expect("mojeek"),
        ];
        let now = Duration::from_secs(10);
        record_challenge(left, "duckduckgo", "duckduckgo_anomaly", now);
        let duckduckgo_cooled = |session: &str| {
            plan(session, &sources, now)
                .steps
                .first()
                .is_some_and(|step| step.skip.is_some())
        };
        assert!(duckduckgo_cooled(left));
        assert!(!duckduckgo_cooled(right), "another session starts clean");
        record_success(left, "duckduckgo");
        assert!(!duckduckgo_cooled(left));
    }

    #[test]
    fn the_plan_marks_a_cooled_source_and_still_queries_the_rest() {
        let session = "test-session-plan";
        let sources = search::sources();
        record_challenge(
            session,
            "mojeek",
            "mojeek_automated_queries",
            Duration::from_secs(0),
        );
        let plan = plan(session, sources, Duration::from_secs(5));
        assert_eq!(plan.queries, 2);
        assert_eq!(plan.skips, 1);
        assert_eq!(plan.steps[1].source.name, "mojeek");
        assert!(plan.steps[1].skip.is_some());
        record_success(session, "mojeek");
    }

    #[test]
    fn profiles_are_reported_only_for_rendered_pages_on_a_matchable_engine() {
        let session = "test-session-report";
        let sources = [
            *search::source("duckduckgo").expect("duckduckgo"),
            *search::source("wikipedia").expect("wikipedia"),
        ];
        let chrome = report(session, &sources, "chrome");
        assert_eq!(chrome["profiles"].as_array().expect("profiles").len(), 1);
        assert_eq!(chrome["profiles"][0]["state"], "search-duckduckgo");
        assert_eq!(chrome["profiles"][0]["restored"], false);
        assert!(chrome["locale"].as_str().is_some());
        assert!(chrome["accept_language"].as_str().is_some());
        assert!(chrome["time_zone"].as_str().is_some());
        // The static transport has no browser to save a profile in.
        let static_report = report(session, &sources, "static");
        assert!(static_report.get("profiles").is_none());
        // The JSON source never gets a profile, whatever the engine.
        assert!(
            report(session, &sources[1..], "chrome")
                .get("profiles")
                .is_none()
        );
    }

    #[test]
    fn pacing_slots_are_per_source_and_grow_on_a_second_ask() {
        let session = "test-session-pacing";
        let source = search::source("duckduckgo").expect("duckduckgo");
        assert_eq!(wait_before(session, source, Duration::ZERO), Duration::ZERO);
        let second = wait_before(session, source, Duration::from_millis(10));
        assert!(
            second >= Duration::from_millis(2_400),
            "the second ask must wait for the base interval: {second:?}"
        );
    }
}

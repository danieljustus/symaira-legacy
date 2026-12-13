//! `engine.info`: which engine this session actually runs, which version that
//! engine reports about itself, and what it can truthfully do.
//!
//! Chrome and Firefox are started (or reused) and asked for their own version
//! (`Browser.getVersion`, BiDi `session.new`). Safari is not launched: the
//! installed application's bundle version is read instead, so reporting never
//! touches the user's Safari. An engine that cannot run here returns the typed
//! `engine_unavailable` error; no other engine or static mode is substituted.

use serde_json::{Value, json};

use super::{
    DispatchRuntime, HandlerResult, OperationContext, engine_unavailable,
    ensure_firefox_advertised, firefox_error, runtime_error,
};
use crate::DaemonError;

impl DispatchRuntime {
    pub(super) async fn engine_info(&self, operation: &OperationContext) -> HandlerResult {
        let engine = self.spec.engine.clone();
        let mode = self.spec.mode.clone();
        let (kind, version, product, capabilities) = match engine.as_str() {
            "static" => ("static".to_owned(), Value::Null, Value::Null, Value::Null),
            "chrome" => {
                self.ensure_browser(operation).await?;
                let session = self.chrome_session()?;
                let version = session.browser_version().await.map_err(runtime_error)?;
                (
                    "chrome".to_owned(),
                    json!(version.number()),
                    json!(version.product),
                    serde_json::to_value(symbrowse_engine_chrome::canonical_capabilities())
                        .map_err(runtime_error)?,
                )
            }
            "firefox" => {
                ensure_firefox_advertised(std::env::consts::OS)?;
                self.ensure_firefox_session().await?;
                let guard = self.firefox.lock().await;
                let session = guard
                    .as_ref()
                    .ok_or_else(|| runtime_error("Firefox runtime was not initialized"))?;
                (
                    "firefox".to_owned(),
                    json!(session.browser_version()),
                    json!(format!(
                        "{}/{}",
                        session.browser_name(),
                        session.browser_version()
                    )),
                    serde_json::to_value(symbrowse_engine_firefox::canonical_capabilities())
                        .map_err(runtime_error)?,
                )
            }
            "safari-attach" | "safari-bidi" => self.safari_info()?,
            "webkit-helper" => self.webkit_info().await?,
            other => {
                return Err(engine_unavailable(
                    other,
                    "no such engine is implemented; nothing is substituted",
                ));
            }
        };
        Ok((
            Some(json!({
                "mode": mode,
                "engine": engine,
                "kind": kind,
                "version": version,
                "product": product,
                "capabilities": capabilities,
            })),
            Vec::new(),
        ))
    }

    #[cfg(target_os = "macos")]
    fn safari_info(&self) -> Result<(String, Value, Value, Value), DaemonError> {
        let version = symbrowse_core::safari_automation::installed_safari_version()
            .ok_or_else(|| engine_unavailable("safari", "Safari.app was not found"))?;
        let capabilities = serde_json::to_value(
            crate::safari_runtime::SafariRuntime::planned_capabilities(&self.spec),
        )
        .map_err(runtime_error)?;
        Ok((
            "safari".to_owned(),
            json!(version),
            json!(format!("Safari/{version}")),
            capabilities,
        ))
    }

    #[cfg(not(target_os = "macos"))]
    fn safari_info(&self) -> Result<(String, Value, Value, Value), DaemonError> {
        Err(engine_unavailable(
            "safari",
            "Safari engines are only available on macOS",
        ))
    }

    /// `engine.info` for the offscreen helper.
    ///
    /// The helper is started for this, because its identity *is* the measured
    /// one: Safari's marketing version from the installed application, this
    /// WebKit's own user agent measured in a throwaway view, and the window
    /// facts of the offscreen view (which is where `outerWidth == 0` comes
    /// from — a real property, documented, not patched).
    #[cfg(target_os = "macos")]
    async fn webkit_info(&self) -> Result<(String, Value, Value, Value), DaemonError> {
        self.ensure_webkit().await?;
        let mut guard = self.webkit.lock().await;
        let runtime = guard
            .as_mut()
            .ok_or_else(|| runtime_error("webkit-helper runtime was not initialized"))?;
        let info = runtime.info().await.map_err(|error| DaemonError {
            code: crate::codes::ENGINE_UNAVAILABLE.into(),
            message: format!("the webkit helper did not report its identity: {error}"),
            hint: "rebuild or reinstall the helper next to symbrowse".into(),
            ..Default::default()
        })?;
        let version = info
            .get("safari_version")
            .and_then(Value::as_str)
            .filter(|version| !version.is_empty())
            .ok_or_else(|| {
                engine_unavailable("webkit-helper", "the helper reported no Safari version")
            })?
            .to_owned();
        let capabilities =
            serde_json::to_value(crate::webkit_runtime::WebKitRuntime::planned_capabilities())
                .map_err(runtime_error)?;
        Ok((
            "webkit-helper".to_owned(),
            json!(version),
            json!(format!("Safari/{version} (WKWebView helper)")),
            capabilities,
        ))
    }

    #[cfg(not(target_os = "macos"))]
    async fn webkit_info(&self) -> Result<(String, Value, Value, Value), DaemonError> {
        Err(engine_unavailable(
            "webkit-helper",
            "the webkit-helper engine is only available on macOS",
        ))
    }

    /// Start the owned Firefox session if it is not running yet.
    pub(super) async fn ensure_firefox_session(&self) -> Result<(), DaemonError> {
        let mut guard = self.firefox.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let explicit = symbrowse_engine_firefox::firefox_executable_override(
            &self.spec.executable_path,
            std::env::var_os(symbrowse_engine_firefox::EXECUTABLE_ENV),
        );
        let executable = symbrowse_engine_firefox::resolve_firefox_executable(explicit.as_deref())
            .map_err(firefox_error)?;
        let session = symbrowse_engine_firefox::FirefoxSession::launch(
            executable,
            self.spec.user_data_dir(),
            self.spec.operation_timeout,
        )
        .await
        .map_err(firefox_error)?;
        *guard = Some(session);
        Ok(())
    }
}

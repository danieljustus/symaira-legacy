//! The identity a page reports when the engine runs headless.
//!
//! A headless Chrome names itself `HeadlessChrome/<major>.0.0.0` in
//! `navigator.userAgent`, `navigator.appVersion` and the `User-Agent` request
//! header. The launch switch `--user-agent` removes the token but makes Chrome
//! drop the high-entropy client hints entirely (`fullVersionList: []`,
//! `uaFullVersion: ""`), which no honest browser ever sends — a worse signal
//! than the token itself.
//!
//! So the identity is installed over CDP instead: the browser's own
//! `User-Agent Client Hints` metadata is read once per session from a
//! `chrome://version` bootstrap target (a trustworthy origin without network)
//! and set again with `Emulation.setUserAgentOverride`, together with a user
//! agent string that differs from the native one only in the product token and
//! version. The result is the identity the same build reports with a window:
//! native brands, native full versions, native platform and architecture, and
//! no `Headless` token anywhere.
//!
//! No JavaScript property is overridden. `navigator.userAgent`,
//! `navigator.appVersion` and `navigator.userAgentData` are the engine's own
//! values, consistent with each other and with the request headers.

use std::time::Duration;

use chromiumoxide::Browser;
use serde_json::{Value, json};

/// Marks the product token of a headless Chrome.
const HEADLESS_TOKEN: &str = "HeadlessChrome/";

/// The user agent string and client-hint metadata every page of a session
/// reports while the browser runs headless.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PageIdentity {
    pub(crate) user_agent: String,
    pub(crate) metadata: Value,
}

impl PageIdentity {
    /// Read the browser's native identity and derive the windowed one.
    ///
    /// Returns `None` — never a guess — when the browser is not headless, when
    /// its client-hint metadata is unavailable, or when the metadata does not
    /// agree with the product version `Browser.getVersion` reports. The caller
    /// then keeps the native identity.
    pub(crate) async fn discover(browser: &Browser, timeout: Duration) -> Option<Self> {
        let product = browser.version().await.ok()?.product;
        let reported = bootstrap_report(browser, timeout).await?;
        Self::from_reported(&reported, &product)
    }

    /// Pure half of [`Self::discover`]; table-tested without a browser.
    pub(crate) fn from_reported(reported: &Value, product: &str) -> Option<Self> {
        let native_user_agent = reported.get("userAgent")?.as_str()?;
        let metadata = user_agent_metadata(reported.get("userAgentData")?)?;
        let version = metadata.get("fullVersion")?.as_str()?;
        // The client hints and the protocol's product string come from the same
        // binary; a disagreement means one of them is not trustworthy.
        if product_version(product)? != version {
            return None;
        }
        let user_agent = windowed_user_agent(native_user_agent, version)?;
        Some(Self {
            user_agent,
            metadata,
        })
    }

    /// The `Emulation.setUserAgentOverride` parameters for this identity.
    pub(crate) fn override_params(&self) -> Value {
        json!({
            "userAgent": self.user_agent,
            "userAgentMetadata": self.metadata,
        })
    }
}

/// `Chrome/158.0.8127.37` → `158.0.8127.37`; any other product is not a
/// Chromium product string.
fn product_version(product: &str) -> Option<&str> {
    product
        .strip_prefix("Chrome/")
        .or_else(|| product.strip_prefix("HeadlessChrome/"))
        .filter(|version| !version.is_empty())
}

/// Replace the `HeadlessChrome/<reduced>` token with `Chrome/<full version>`.
/// Every other byte of the native string is preserved, so the platform token
/// and the reduced OS version stay exactly what the build itself reports.
fn windowed_user_agent(native: &str, version: &str) -> Option<String> {
    let start = native.find(HEADLESS_TOKEN)?;
    let token_start = start + HEADLESS_TOKEN.len();
    let token_end = native[token_start..]
        .find(' ')
        .map_or(native.len(), |offset| token_start + offset);
    if token_end == token_start {
        return None;
    }
    let mut agent = String::with_capacity(native.len() + version.len());
    agent.push_str(&native[..start]);
    agent.push_str("Chrome/");
    agent.push_str(version);
    agent.push_str(&native[token_end..]);
    Some(agent)
}

/// Build the `Emulation.UserAgentMetadata` payload from the browser's
/// `userAgentData` readings. Values are copied, never invented: metadata
/// without the full versions would degrade every client hint a detector reads,
/// which is why an incomplete reading means "no override" instead.
fn user_agent_metadata(data: &Value) -> Option<Value> {
    let string = |key: &str| data.get(key).and_then(Value::as_str).unwrap_or_default();
    let full_version = string("uaFullVersion");
    let brands = data
        .get("brands")
        .filter(|value| value.as_array().is_some_and(|brands| !brands.is_empty()))?;
    let full_version_list = data
        .get("fullVersionList")
        .filter(|value| value.as_array().is_some_and(|list| !list.is_empty()))?;
    if full_version.is_empty() || string("platform").is_empty() {
        return None;
    }
    Some(json!({
        "brands": brands,
        "fullVersionList": full_version_list,
        // Deprecated but still read by older code paths; same value as the list.
        "fullVersion": full_version,
        "platform": string("platform"),
        "platformVersion": string("platformVersion"),
        "architecture": string("architecture"),
        "model": string("model"),
        "mobile": data.get("mobile").and_then(Value::as_bool).unwrap_or(false),
        "bitness": string("bitness"),
        "wow64": data.get("wow64").and_then(Value::as_bool).unwrap_or(false),
    }))
}

/// Expression evaluated on the bootstrap target. `chrome://version` is a
/// potentially trustworthy origin, which is what `navigator.userAgentData`
/// requires; `about:blank` and `data:` URLs are not.
const BOOTSTRAP_EXPRESSION: &str = r#"(() => {
  const data = navigator.userAgentData;
  if (!data) return {userAgent: navigator.userAgent, userAgentData: null};
  return data.getHighEntropyValues([
    "architecture", "bitness", "fullVersionList", "model",
    "platformVersion", "uaFullVersion", "wow64",
  ]).then((high) => ({
    userAgent: navigator.userAgent,
    userAgentData: {
      brands: data.brands,
      mobile: data.mobile,
      platform: data.platform,
      architecture: high.architecture,
      bitness: high.bitness,
      fullVersionList: high.fullVersionList,
      model: high.model,
      platformVersion: high.platformVersion,
      uaFullVersion: high.uaFullVersion,
      wow64: high.wow64,
    },
  }));
})()"#;

/// Read the native identity from a throwaway `chrome://version` target.
///
/// The target is created with its final URL so nothing has to be navigated,
/// and closed again before the caller gets its own pages. Every failure is
/// `None`: the engine then keeps the native identity instead of half-applying
/// one.
async fn bootstrap_report(browser: &Browser, timeout: Duration) -> Option<Value> {
    use chromiumoxide::cdp::browser_protocol::target;
    use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;

    let deadline = tokio::time::Instant::now() + timeout;
    let create = target::CreateTargetParams::builder()
        .url("chrome://version")
        .build()
        .ok()?;
    let target_id = browser.execute(create).await.ok()?.result.target_id;
    let mut page = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(candidate) = browser.get_page(target_id.clone()).await {
            page = Some(candidate);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let page = page?;
    let params = EvaluateParams::builder()
        .expression(BOOTSTRAP_EXPRESSION)
        .await_promise(true)
        .return_by_value(true)
        .build()
        .ok()?;
    let mut report = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(response) = page.execute(params.clone()).await
            && let Some(value) = response.result.result.value
        {
            report = Some(value);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = page.close().await;
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC_HEADLESS: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
        AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/158.0.0.0 Safari/537.36";

    fn reported(user_agent: &str, full_version: &str) -> Value {
        json!({
            "userAgent": user_agent,
            "userAgentData": {
                "brands": [
                    {"brand": "Chromium", "version": "158"},
                    {"brand": "Not.A/Brand", "version": "24"},
                    {"brand": "Google Chrome", "version": "158"}
                ],
                "mobile": false,
                "platform": "macOS",
                "architecture": "arm",
                "bitness": "64",
                "fullVersionList": [
                    {"brand": "Chromium", "version": full_version},
                    {"brand": "Not.A/Brand", "version": "24.0.0.0"},
                    {"brand": "Google Chrome", "version": full_version}
                ],
                "model": "",
                "platformVersion": "27.2.1",
                "uaFullVersion": full_version,
                "wow64": false
            }
        })
    }

    #[test]
    fn the_windowed_user_agent_only_replaces_the_automation_token() {
        for (native, version, expected) in [
            (
                MAC_HEADLESS,
                "158.0.8127.37",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
                 AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.8127.37 Safari/537.36",
            ),
            (
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                 (KHTML, like Gecko) HeadlessChrome/158.0.0.0 Safari/537.36",
                "158.0.8127.37",
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                 (KHTML, like Gecko) Chrome/158.0.8127.37 Safari/537.36",
            ),
        ] {
            let agent = windowed_user_agent(native, version).expect("windowed user agent");
            assert_eq!(agent, expected);
            assert!(!agent.contains("Headless"));
            assert!(agent.contains(&format!("Chrome/{version} ")));
        }
        assert!(
            windowed_user_agent(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
                 AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.8127.37 Safari/537.36",
                "158.0.8127.37"
            )
            .is_none(),
            "a windowed UA has nothing to rewrite"
        );
        assert!(windowed_user_agent("Mozilla/5.0 HeadlessChrome/", "1.2.3").is_none());
    }

    #[test]
    fn the_product_version_is_read_from_the_cdp_product_string() {
        assert_eq!(
            product_version("Chrome/158.0.8127.37"),
            Some("158.0.8127.37")
        );
        assert_eq!(
            product_version("HeadlessChrome/158.0.0.0"),
            Some("158.0.0.0")
        );
        assert_eq!(product_version("Chrome/"), None);
        assert_eq!(product_version("Firefox/158.0"), None);
    }

    #[test]
    fn the_identity_uses_the_browsers_own_client_hints() {
        let identity = PageIdentity::from_reported(
            &reported(MAC_HEADLESS, "158.0.8127.37"),
            "Chrome/158.0.8127.37",
        )
        .expect("identity");
        assert!(!identity.user_agent.contains("Headless"));
        assert!(identity.user_agent.contains("Chrome/158.0.8127.37 "));
        assert_eq!(identity.metadata["fullVersion"], "158.0.8127.37");
        assert_eq!(identity.metadata["platformVersion"], "27.2.1");
        assert_eq!(identity.metadata["architecture"], "arm");
        assert_eq!(identity.metadata["bitness"], "64");
        assert_eq!(identity.metadata["mobile"], false);
        assert_eq!(identity.metadata["brands"][2]["brand"], "Google Chrome");
        assert_eq!(
            identity.metadata["fullVersionList"][2]["version"],
            "158.0.8127.37"
        );
        let params = identity.override_params();
        assert_eq!(params["userAgent"], identity.user_agent);
        assert_eq!(params["userAgentMetadata"], identity.metadata);
    }

    #[test]
    fn an_identity_is_only_built_from_consistent_native_data() {
        let good = reported(MAC_HEADLESS, "158.0.8127.37");
        assert!(
            PageIdentity::from_reported(&good, "Chrome/158.0.8128.1").is_none(),
            "client hints and product string disagree"
        );
        // A launch that already reports a windowed UA needs no identity.
        let windowed = reported(
            "Mozilla/5.0 (Macintosh) AppleWebKit/537.36 (KHTML, like Gecko) \
             Chrome/158.0.8127.37 Safari/537.36",
            "158.0.8127.37",
        );
        assert!(PageIdentity::from_reported(&windowed, "Chrome/158.0.8127.37").is_none());
        // No client hints at all (insecure context): keep the native identity.
        let without_hints = json!({"userAgent": MAC_HEADLESS, "userAgentData": null});
        assert!(PageIdentity::from_reported(&without_hints, "Chrome/158.0.8127.37").is_none());
        // Empty high-entropy values would leak exactly as a `--user-agent` flag.
        let mut emptied = good.clone();
        emptied["userAgentData"]["fullVersionList"] = json!([]);
        assert!(PageIdentity::from_reported(&emptied, "Chrome/158.0.8127.37").is_none());
        let mut no_version = reported(MAC_HEADLESS, "158.0.8127.37");
        no_version["userAgentData"]["uaFullVersion"] = json!("");
        assert!(PageIdentity::from_reported(&no_version, "Chrome/158.0.8127.37").is_none());
        let mut no_brands = reported(MAC_HEADLESS, "158.0.8127.37");
        no_brands["userAgentData"]["brands"] = json!([]);
        assert!(PageIdentity::from_reported(&no_brands, "Chrome/158.0.8127.37").is_none());
    }
}

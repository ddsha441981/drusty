//! Environment-backed adapter configuration (feature `client`, T-087).
//!
//! Secrets enter only via environment variables (`LIVEKIT_URL`,
//! `LIVEKIT_API_KEY`, `LIVEKIT_API_SECRET` — see `.env.example`). API key and
//! secret are never printed.

use std::fmt;

/// Errors produced while loading adapter configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A required environment variable is missing.
    #[error("missing required environment variable {0}")]
    MissingEnv(&'static str),
    /// A configuration value was empty or malformed.
    #[error("invalid livekit config: {0}")]
    InvalidValue(&'static str),
}

/// LiveKit Cloud (or self-hosted) credentials loaded from the environment.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    url: String,
    api_key: String,
    api_secret: String,
}

impl Config {
    /// Builds configuration from explicit values.
    ///
    /// `url` must be a `wss://` signaling URL with a host; key and secret must
    /// be non-empty.
    pub fn new(
        url: impl Into<String>,
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
    ) -> Result<Self, Error> {
        let url = checked(url.into(), "LIVEKIT_URL")?;
        let host = url.strip_prefix("wss://").unwrap_or("");
        if host.is_empty() || host.starts_with('/') {
            return Err(Error::InvalidValue("LIVEKIT_URL"));
        }
        let api_key = checked(api_key.into(), "LIVEKIT_API_KEY")?;
        let api_secret = checked(api_secret.into(), "LIVEKIT_API_SECRET")?;
        Ok(Self {
            url,
            api_key,
            api_secret,
        })
    }

    /// Reads the three `LIVEKIT_*` variables from the process environment.
    pub fn from_env() -> Result<Self, Error> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let url = lookup("LIVEKIT_URL").ok_or(Error::MissingEnv("LIVEKIT_URL"))?;
        let api_key = lookup("LIVEKIT_API_KEY").ok_or(Error::MissingEnv("LIVEKIT_API_KEY"))?;
        let api_secret =
            lookup("LIVEKIT_API_SECRET").ok_or(Error::MissingEnv("LIVEKIT_API_SECRET"))?;
        Self::new(url, api_key, api_secret)
    }

    /// Signaling URL (`wss://...`).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// API key (JWT issuer) — secret, never log.
    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    /// API secret (JWT HMAC key) — secret, never log.
    pub fn api_secret(&self) -> &str {
        &self.api_secret
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .field("api_secret", &"<redacted>")
            .finish()
    }
}

fn checked(value: String, name: &'static str) -> Result<String, Error> {
    if value.trim().is_empty() {
        Err(Error::InvalidValue(name))
    } else {
        Ok(value.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup_from<'a>(entries: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = entries.iter().copied().collect();
        move |name| map.get(name).map(|value| (*value).to_owned())
    }

    #[test]
    fn new_rejects_empty_and_non_wss_values() {
        assert!(matches!(
            Config::new("", "key", "secret"),
            Err(Error::InvalidValue("LIVEKIT_URL"))
        ));
        assert!(matches!(
            Config::new("https://example.livekit.cloud", "key", "secret"),
            Err(Error::InvalidValue("LIVEKIT_URL"))
        ));
        assert!(matches!(
            Config::new("wss://", "key", "secret"),
            Err(Error::InvalidValue("LIVEKIT_URL"))
        ));
        assert!(matches!(
            Config::new("wss:///path", "key", "secret"),
            Err(Error::InvalidValue("LIVEKIT_URL"))
        ));
        assert!(matches!(
            Config::new("wss://example.livekit.cloud", " ", "secret"),
            Err(Error::InvalidValue("LIVEKIT_API_KEY"))
        ));
        assert!(matches!(
            Config::new("wss://example.livekit.cloud", "key", ""),
            Err(Error::InvalidValue("LIVEKIT_API_SECRET"))
        ));
    }

    #[test]
    fn lookup_reports_missing_env_vars() {
        assert!(matches!(
            Config::from_lookup(lookup_from(&[])),
            Err(Error::MissingEnv("LIVEKIT_URL"))
        ));
        assert!(matches!(
            Config::from_lookup(lookup_from(&[
                ("LIVEKIT_URL", "wss://example.livekit.cloud"),
                ("LIVEKIT_API_KEY", "key"),
            ])),
            Err(Error::MissingEnv("LIVEKIT_API_SECRET"))
        ));
    }

    #[test]
    fn lookup_loads_all_values() {
        let config = Config::from_lookup(lookup_from(&[
            ("LIVEKIT_URL", " wss://example.livekit.cloud "),
            ("LIVEKIT_API_KEY", "key-1"),
            ("LIVEKIT_API_SECRET", "secret-1"),
        ]));
        assert!(matches!(
            &config,
            Ok(c) if c.url() == "wss://example.livekit.cloud"
                && c.api_key() == "key-1"
                && c.api_secret() == "secret-1"
        ));
    }

    #[test]
    fn debug_redacts_key_and_secret() {
        let Ok(config) = Config::new("wss://example.livekit.cloud", "key-1", "secret-1") else {
            return;
        };
        let rendered = format!("{config:?}");
        assert!(rendered.contains("wss://example.livekit.cloud"));
        assert!(rendered.contains("<redacted>"));
        assert!(!rendered.contains("key-1"));
        assert!(!rendered.contains("secret-1"));
    }
}

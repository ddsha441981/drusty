//! Environment-backed adapter configuration (feature `client`, T-009).
//!
//! Secrets enter only via environment variables (`TWILIO_ACCOUNT_SID`,
//! `TWILIO_AUTH_TOKEN` — see `.env.example`). The auth token is never printed.

use std::fmt;

/// Errors produced while loading adapter configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A required environment variable is missing.
    #[error("missing required environment variable {0}")]
    MissingEnv(&'static str),
    /// A configuration value was empty or whitespace-only.
    #[error("invalid twilio config: {0} must not be empty")]
    InvalidValue(&'static str),
}

/// Twilio credentials loaded from the environment.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    account_sid: String,
    auth_token: String,
}

impl Config {
    /// Builds configuration from explicit values; both must be non-empty.
    pub fn new(
        account_sid: impl Into<String>,
        auth_token: impl Into<String>,
    ) -> Result<Self, Error> {
        let account_sid = account_sid.into();
        let auth_token = auth_token.into();
        if account_sid.trim().is_empty() {
            return Err(Error::InvalidValue("TWILIO_ACCOUNT_SID"));
        }
        if auth_token.trim().is_empty() {
            return Err(Error::InvalidValue("TWILIO_AUTH_TOKEN"));
        }
        Ok(Self {
            account_sid,
            auth_token,
        })
    }

    /// Reads `TWILIO_ACCOUNT_SID` and `TWILIO_AUTH_TOKEN` from the process environment.
    pub fn from_env() -> Result<Self, Error> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let account_sid =
            lookup("TWILIO_ACCOUNT_SID").ok_or(Error::MissingEnv("TWILIO_ACCOUNT_SID"))?;
        let auth_token =
            lookup("TWILIO_AUTH_TOKEN").ok_or(Error::MissingEnv("TWILIO_AUTH_TOKEN"))?;
        Self::new(account_sid, auth_token)
    }

    /// Twilio account SID.
    pub fn account_sid(&self) -> &str {
        &self.account_sid
    }

    /// Twilio auth token — secret, never log.
    pub fn auth_token(&self) -> &str {
        &self.auth_token
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("account_sid", &self.account_sid)
            .field("auth_token", &"<redacted>")
            .finish()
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
    fn new_rejects_empty_values() {
        assert!(matches!(
            Config::new("", "token"),
            Err(Error::InvalidValue("TWILIO_ACCOUNT_SID"))
        ));
        assert!(matches!(
            Config::new("AC123", "   "),
            Err(Error::InvalidValue("TWILIO_AUTH_TOKEN"))
        ));
    }

    #[test]
    fn new_accepts_valid_values() {
        let config = Config::new("AC123", "secret");
        assert!(config.is_ok());
        if let Ok(config) = config {
            assert_eq!(config.account_sid(), "AC123");
            assert_eq!(config.auth_token(), "secret");
        }
    }

    #[test]
    fn lookup_reports_missing_env_vars() {
        let err = Config::from_lookup(lookup_from(&[]));
        assert!(matches!(err, Err(Error::MissingEnv("TWILIO_ACCOUNT_SID"))));

        let err = Config::from_lookup(lookup_from(&[("TWILIO_ACCOUNT_SID", "AC123")]));
        assert!(matches!(err, Err(Error::MissingEnv("TWILIO_AUTH_TOKEN"))));
    }

    #[test]
    fn lookup_loads_both_values() {
        let config = Config::from_lookup(lookup_from(&[
            ("TWILIO_ACCOUNT_SID", "AC123"),
            ("TWILIO_AUTH_TOKEN", "secret"),
        ]));
        assert!(matches!(
            &config,
            Ok(c) if c.account_sid() == "AC123" && c.auth_token() == "secret"
        ));
    }

    #[test]
    fn debug_redacts_auth_token() {
        let config = Config::new("AC123", "super-secret-token");
        assert!(config.is_ok());
        if let Ok(config) = config {
            let rendered = format!("{config:?}");
            assert!(!rendered.contains("super-secret-token"));
            assert!(rendered.contains("<redacted>"));
            assert!(rendered.contains("AC123"));
        }
    }
}

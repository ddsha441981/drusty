//! Environment-backed adapter configuration (feature `client`, T-082).
//!
//! Secrets enter only via environment variables (`EXOTEL_API_KEY`,
//! `EXOTEL_API_TOKEN` — see `.env.example`). API key and token are never printed.

use std::fmt;

/// Errors produced while loading adapter configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A required environment variable is missing.
    #[error("missing required environment variable {0}")]
    MissingEnv(&'static str),
    /// A configuration value was empty or whitespace-only.
    #[error("invalid exotel config: {0} must not be empty")]
    InvalidValue(&'static str),
}

/// Exotel credentials and number settings loaded from the environment.
#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    account_sid: String,
    api_key: String,
    api_token: String,
    subdomain: String,
    caller_id: String,
}

impl Config {
    /// Builds configuration from explicit values; every value must be non-empty.
    pub fn new(
        account_sid: impl Into<String>,
        api_key: impl Into<String>,
        api_token: impl Into<String>,
        subdomain: impl Into<String>,
        caller_id: impl Into<String>,
    ) -> Result<Self, Error> {
        let account_sid = checked(account_sid.into(), "EXOTEL_ACCOUNT_SID")?;
        let api_key = checked(api_key.into(), "EXOTEL_API_KEY")?;
        let api_token = checked(api_token.into(), "EXOTEL_API_TOKEN")?;
        let subdomain = checked(subdomain.into(), "EXOTEL_SUBDOMAIN")?;
        let caller_id = checked(caller_id.into(), "EXOTEL_CALLER_ID")?;
        Ok(Self {
            account_sid,
            api_key,
            api_token,
            subdomain,
            caller_id,
        })
    }

    /// Reads the five `EXOTEL_*` variables from the process environment.
    pub fn from_env() -> Result<Self, Error> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let account_sid =
            lookup("EXOTEL_ACCOUNT_SID").ok_or(Error::MissingEnv("EXOTEL_ACCOUNT_SID"))?;
        let api_key = lookup("EXOTEL_API_KEY").ok_or(Error::MissingEnv("EXOTEL_API_KEY"))?;
        let api_token = lookup("EXOTEL_API_TOKEN").ok_or(Error::MissingEnv("EXOTEL_API_TOKEN"))?;
        let subdomain = lookup("EXOTEL_SUBDOMAIN").ok_or(Error::MissingEnv("EXOTEL_SUBDOMAIN"))?;
        let caller_id = lookup("EXOTEL_CALLER_ID").ok_or(Error::MissingEnv("EXOTEL_CALLER_ID"))?;
        Self::new(account_sid, api_key, api_token, subdomain, caller_id)
    }

    /// Exotel account SID used in URL paths.
    pub fn account_sid(&self) -> &str {
        &self.account_sid
    }

    /// Exotel API key (HTTP Basic username) — secret, never log.
    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    /// Exotel API token (HTTP Basic password) — secret, never log.
    pub fn api_token(&self) -> &str {
        &self.api_token
    }

    /// Account subdomain (`api.exotel.com` Singapore, `api.in.exotel.com` Mumbai).
    pub fn subdomain(&self) -> &str {
        &self.subdomain
    }

    /// ExoPhone (virtual number) used as caller ID on outbound calls.
    pub fn caller_id(&self) -> &str {
        &self.caller_id
    }

    /// v1 Voice API base: `https://<subdomain>/v1/Accounts/<account_sid>`.
    pub fn api_base(&self) -> String {
        format!(
            "https://{}/v1/Accounts/{}",
            self.subdomain, self.account_sid
        )
    }

    /// ExoML (CPAAS) API base: `api.` host prefix becomes `cpaas-api.`
    /// (`api.exotel.com` → `cpaas-api.exotel.com`, `api.in.exotel.com` →
    /// `cpaas-api.in.exotel.com`).
    pub fn cpaas_base(&self) -> String {
        let host = self
            .subdomain
            .strip_prefix("api.")
            .unwrap_or(&self.subdomain);
        format!("https://cpaas-api.{host}/v2/accounts/{}", self.account_sid)
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("account_sid", &self.account_sid)
            .field("api_key", &"<redacted>")
            .field("api_token", &"<redacted>")
            .field("subdomain", &self.subdomain)
            .field("caller_id", &self.caller_id)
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

    fn sample() -> Option<Config> {
        Config::new(
            "solo616",
            "key-1",
            "token-1",
            "api.exotel.com",
            "08040270204",
        )
        .ok()
    }

    #[test]
    fn new_rejects_empty_values() {
        assert!(matches!(
            Config::new("", "k", "t", "api.exotel.com", "080"),
            Err(Error::InvalidValue("EXOTEL_ACCOUNT_SID"))
        ));
        assert!(matches!(
            Config::new("sid", "k", "  ", "api.exotel.com", "080"),
            Err(Error::InvalidValue("EXOTEL_API_TOKEN"))
        ));
        assert!(matches!(
            Config::new("sid", "k", "t", "api.exotel.com", ""),
            Err(Error::InvalidValue("EXOTEL_CALLER_ID"))
        ));
    }

    #[test]
    fn lookup_reports_missing_env_vars() {
        let err = Config::from_lookup(lookup_from(&[]));
        assert!(matches!(err, Err(Error::MissingEnv("EXOTEL_ACCOUNT_SID"))));

        let err = Config::from_lookup(lookup_from(&[
            ("EXOTEL_ACCOUNT_SID", "sid"),
            ("EXOTEL_API_KEY", "k"),
            ("EXOTEL_API_TOKEN", "t"),
            ("EXOTEL_SUBDOMAIN", "api.exotel.com"),
        ]));
        assert!(matches!(err, Err(Error::MissingEnv("EXOTEL_CALLER_ID"))));
    }

    #[test]
    fn lookup_loads_all_values() {
        let config = Config::from_lookup(lookup_from(&[
            ("EXOTEL_ACCOUNT_SID", "solo616"),
            ("EXOTEL_API_KEY", "k"),
            ("EXOTEL_API_TOKEN", "t"),
            ("EXOTEL_SUBDOMAIN", "api.exotel.com"),
            ("EXOTEL_CALLER_ID", "08040270204"),
        ]));
        assert!(matches!(
            &config,
            Ok(c) if c.account_sid() == "solo616"
                && c.api_key() == "k"
                && c.api_token() == "t"
                && c.subdomain() == "api.exotel.com"
                && c.caller_id() == "08040270204"
        ));
    }

    #[test]
    fn debug_redacts_secrets() {
        let Some(config) = sample() else { return };
        let rendered = format!("{config:?}");
        assert!(!rendered.contains("key-1"));
        assert!(!rendered.contains("token-1"));
        assert!(rendered.contains("<redacted>"));
        assert!(rendered.contains("solo616"));
    }

    #[test]
    fn bases_derive_from_subdomain() {
        let Some(sg) = sample() else { return };
        assert_eq!(sg.api_base(), "https://api.exotel.com/v1/Accounts/solo616");
        assert_eq!(
            sg.cpaas_base(),
            "https://cpaas-api.exotel.com/v2/accounts/solo616"
        );
        let in_cfg = Config::new("solo616", "k", "t", "api.in.exotel.com", "080");
        assert!(matches!(
            &in_cfg,
            Ok(c) if c.cpaas_base() == "https://cpaas-api.in.exotel.com/v2/accounts/solo616"
        ));
    }
}

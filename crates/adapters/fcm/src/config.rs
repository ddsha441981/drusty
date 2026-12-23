//! Environment-backed configuration for the FCM HTTP v1 adapter (T-047).
//!
//! Credentials enter only through env (`FCM_PROJECT_ID`,
//! `FCM_ACCESS_TOKEN`, `FCM_DEVICE_TOKEN`); `Debug` redacts the tokens.

use std::fmt;

use crate::client::Error;

/// Validated FCM HTTP v1 configuration.
#[derive(Clone)]
pub struct Config {
    project_id: String,
    access_token: String,
    device_token: String,
}

impl Config {
    /// Builds a config; rejects empty values.
    pub fn new(
        project_id: impl Into<String>,
        access_token: impl Into<String>,
        device_token: impl Into<String>,
    ) -> Result<Self, Error> {
        let project_id = project_id.into();
        let access_token = access_token.into();
        let device_token = device_token.into();
        if project_id.is_empty() || access_token.is_empty() || device_token.is_empty() {
            return Err(Error::Config("empty FCM configuration value"));
        }
        Ok(Self {
            project_id,
            access_token,
            device_token,
        })
    }

    /// Loads `FCM_PROJECT_ID`, `FCM_ACCESS_TOKEN` and `FCM_DEVICE_TOKEN`.
    pub fn from_env() -> Result<Self, Error> {
        let project_id = std::env::var("FCM_PROJECT_ID")
            .map_err(|_| Error::Config("FCM_PROJECT_ID is not set"))?;
        let access_token = std::env::var("FCM_ACCESS_TOKEN")
            .map_err(|_| Error::Config("FCM_ACCESS_TOKEN is not set"))?;
        let device_token = std::env::var("FCM_DEVICE_TOKEN")
            .map_err(|_| Error::Config("FCM_DEVICE_TOKEN is not set"))?;
        Self::new(project_id, access_token, device_token)
    }

    /// GCP project id used in the HTTP v1 endpoint.
    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    /// Bearer access token for the HTTP v1 API.
    pub fn access_token(&self) -> &str {
        &self.access_token
    }

    /// Companion-app device registration token.
    pub fn device_token(&self) -> &str {
        &self.device_token
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("project_id", &self.project_id)
            .field("access_token", &"<redacted>")
            .field("device_token", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_rejects_empty_and_redacts_tokens() {
        assert!(Config::new("", "tok", "dev").is_err());
        assert!(Config::new("proj", "", "dev").is_err());
        assert!(Config::new("proj", "tok", "").is_err());
        let Ok(cfg) = Config::new("proj", "secret-token", "device-token") else {
            return;
        };
        let debug = format!("{cfg:?}");
        assert!(!debug.contains("secret-token"));
        assert!(!debug.contains("device-token"));
        assert!(debug.contains("proj"));
        assert_eq!(cfg.project_id(), "proj");
        assert_eq!(cfg.access_token(), "secret-token");
        assert_eq!(cfg.device_token(), "device-token");
    }
}

//! FCM HTTP v1 client implementing `ports::Notify` (T-047).

use std::time::Duration;

use async_trait::async_trait;
use ports::notify::{Error as NotifyError, Notification, Notify};

use crate::config::Config;
use crate::payload::render_message;

/// Default HTTP timeout for one push request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Typed FCM adapter errors; never carries credentials or PII.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Required configuration value is missing or empty.
    #[error("fcm config error: {0}")]
    Config(&'static str),
    /// HTTP client construction failed.
    #[error("fcm http client error")]
    Http(#[from] reqwest::Error),
}

/// FCM HTTP v1 client sending owner-device pushes.
pub struct Client {
    config: Config,
    http: reqwest::Client,
}

impl Client {
    /// Builds a client with a 5 s request timeout.
    pub fn new(config: Config) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self { config, http })
    }

    /// Borrows the validated configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// HTTP v1 send endpoint for the configured project.
    pub fn endpoint(&self) -> String {
        format!(
            "https://fcm.googleapis.com/v1/projects/{}/messages:send",
            self.config.project_id()
        )
    }
}

#[async_trait]
impl Notify for Client {
    async fn send(&self, notification: &Notification) -> Result<(), NotifyError> {
        let body = render_message(self.config.device_token(), notification);
        let response = self
            .http
            .post(self.endpoint())
            .bearer_auth(self.config.access_token())
            .json(&body)
            .send()
            .await
            .map_err(|err| NotifyError::Transport(Box::new(err)))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(NotifyError::Rejected(response.status().as_u16()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_builds_v1_endpoint_for_project() {
        let Ok(config) = Config::new("my-project", "tok", "dev") else {
            return;
        };
        let Ok(client) = Client::new(config) else {
            return;
        };
        assert_eq!(
            client.endpoint(),
            "https://fcm.googleapis.com/v1/projects/my-project/messages:send"
        );
    }
}

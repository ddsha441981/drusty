//! Adapter client skeleton (feature `client`, T-009).
//!
//! The handle only carries validated configuration for now; the [`ports::Telephony`]
//! operations land with the webhook (T-010) and takeover (T-014) tickets.

use crate::config::Config;

/// Twilio adapter handle holding validated configuration.
#[derive(Debug, Clone)]
pub struct Client {
    config: Config,
}

impl Client {
    /// Creates an adapter handle from validated configuration.
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    /// Borrows the configuration this client was built with.
    pub fn config(&self) -> &Config {
        &self.config
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_holds_config() {
        let config = Config::new("AC123", "secret");
        assert!(config.is_ok());
        if let Ok(config) = config {
            let client = Client::new(config);
            assert_eq!(client.config().account_sid(), "AC123");
            assert_eq!(client.config().auth_token(), "secret");
        }
    }
}

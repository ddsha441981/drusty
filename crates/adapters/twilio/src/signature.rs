//! `X-Twilio-Signature` request validation (F-08, T-010).
//!
//! Twilio signs each webhook request with
//! `base64(HMAC-SHA1(auth_token, full_url + sorted POST key/value concatenation))`.
//! Tag comparison is constant-time via the `hmac` crate's `verify_slice`.

use std::collections::BTreeMap;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha1::Sha1;

/// Header carrying the webhook signature.
pub const SIGNATURE_HEADER: &str = "X-Twilio-Signature";

type HmacSha1 = Hmac<Sha1>;

/// Returns `true` when `signature` matches the HMAC-SHA1 of the request.
///
/// `url` must be the full public URL Twilio called (scheme, host, path and
/// query); `params` are the decoded POST form parameters.
pub fn verify(
    auth_token: &str,
    url: &str,
    params: &BTreeMap<String, String>,
    signature: &str,
) -> bool {
    if auth_token.is_empty() || signature.is_empty() {
        return false;
    }
    let Ok(decoded) = STANDARD.decode(signature.trim()) else {
        return false;
    };
    let Ok(mut mac) = HmacSha1::new_from_slice(auth_token.as_bytes()) else {
        return false;
    };
    let mut payload = String::from(url);
    for (key, value) in params {
        payload.push_str(key);
        payload.push_str(value);
    }
    mac.update(payload.as_bytes());
    mac.verify_slice(&decoded).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "test-auth-token-0123456789";
    const URL: &str = "https://gateway.test/telephony/voice/inbound";
    const VALID_SIG: &str = "P9FaGMtn/CjXcH+isXacTTZRhQ8=";

    fn fixture_params() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "AccountSid".to_owned(),
                "AC00000000000000000000000000000001".to_owned(),
            ),
            (
                "CallSid".to_owned(),
                "CA1234567890abcdef1234567890abcdef".to_owned(),
            ),
            ("CallStatus".to_owned(), "ringing".to_owned()),
            ("From".to_owned(), "+919876543210".to_owned()),
            ("To".to_owned(), "+911234567890".to_owned()),
        ])
    }

    #[test]
    fn valid_fixture_signature_passes() {
        assert!(verify(TOKEN, URL, &fixture_params(), VALID_SIG));
    }

    #[test]
    fn tampered_param_fails() {
        let mut params = fixture_params();
        params.insert("From".to_owned(), "+910000000000".to_owned());
        assert!(!verify(TOKEN, URL, &params, VALID_SIG));
    }

    #[test]
    fn tampered_url_fails() {
        let url = "https://gateway.test/telephony/voice/inbound?extra=1";
        assert!(!verify(TOKEN, url, &fixture_params(), VALID_SIG));
    }

    #[test]
    fn wrong_token_fails() {
        assert!(!verify("wrong-token", URL, &fixture_params(), VALID_SIG));
    }

    #[test]
    fn extra_param_fails() {
        let mut params = fixture_params();
        params.insert("Extra".to_owned(), "1".to_owned());
        assert!(!verify(TOKEN, URL, &params, VALID_SIG));
    }

    #[test]
    fn missing_or_malformed_signature_fails() {
        assert!(!verify(TOKEN, URL, &fixture_params(), ""));
        assert!(!verify(TOKEN, URL, &fixture_params(), "not base64!!!"));
        assert!(!verify(TOKEN, URL, &fixture_params(), "AAAA"));
    }

    #[test]
    fn empty_token_never_verifies() {
        assert!(!verify("", URL, &fixture_params(), VALID_SIG));
    }
}

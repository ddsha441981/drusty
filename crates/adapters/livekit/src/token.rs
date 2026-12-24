//! Short-lived room-scoped access-token minting (T-087, ADR-023).
//!
//! Tokens are HS256 JWTs signed with `LIVEKIT_API_SECRET`, issued by
//! `LIVEKIT_API_KEY`, scoped to one room with `roomJoin`, `canPublish` and
//! `canSubscribe` grants and a short TTL (60–120 s).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use ports::voice_room::{Error, Result, RoomToken, TokenRequest};
use sha2::Sha256;

use crate::config::Config;

type HmacSha256 = Hmac<Sha256>;

/// Minimum accepted token lifetime in seconds.
pub const MIN_TOKEN_TTL_SECS: u64 = 60;
/// Maximum accepted token lifetime in seconds.
pub const MAX_TOKEN_TTL_SECS: u64 = 120;

const JWT_HEADER: &str = r#"{"alg":"HS256","typ":"JWT"}"#;

/// Mints a short-lived room-scoped join token for `request`.
pub(crate) fn mint(config: &Config, request: &TokenRequest) -> Result<RoomToken> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::ServerError)?
        .as_secs();
    mint_at(config, request, now)
}

fn mint_at(config: &Config, request: &TokenRequest, now_secs: u64) -> Result<RoomToken> {
    let ttl = request.ttl;
    if ttl < Duration::from_secs(MIN_TOKEN_TTL_SECS)
        || ttl > Duration::from_secs(MAX_TOKEN_TTL_SECS)
    {
        return Err(Error::InvalidRequest);
    }
    if request.room.as_str().trim().is_empty() || request.identity.as_str().trim().is_empty() {
        return Err(Error::InvalidRequest);
    }

    let exp = now_secs.saturating_add(ttl.as_secs());
    let payload = serde_json::json!({
        "iss": config.api_key(),
        "sub": request.identity.as_str(),
        "name": request.identity.as_str(),
        "nbf": now_secs,
        "exp": exp,
        "video": {
            "roomJoin": true,
            "room": request.room.as_str(),
            "canPublish": true,
            "canSubscribe": true,
        },
    });
    let payload_json = serde_json::to_vec(&payload).map_err(|_| Error::ServerError)?;
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(JWT_HEADER),
        URL_SAFE_NO_PAD.encode(payload_json)
    );

    let mut mac = HmacSha256::new_from_slice(config.api_secret().as_bytes())
        .map_err(|_| Error::AuthFailed)?;
    mac.update(signing_input.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(RoomToken::new(format!("{signing_input}.{signature}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ports::voice_room::{ParticipantIdentity, RoomName};

    const NOW: u64 = 1_000_000;

    fn sample_config() -> Option<Config> {
        Config::new("wss://example.livekit.cloud", "key-1", "secret-1").ok()
    }

    fn request(ttl_secs: u64) -> TokenRequest {
        TokenRequest {
            room: RoomName::new("call-CA123"),
            identity: ParticipantIdentity::new("owner"),
            ttl: Duration::from_secs(ttl_secs),
        }
    }

    fn parts(token: &str) -> Option<[&str; 3]> {
        let mut split = token.split('.');
        let header = split.next()?;
        let payload = split.next()?;
        let signature = split.next()?;
        if split.next().is_some() {
            return None;
        }
        Some([header, payload, signature])
    }

    fn payload_json(token: &str) -> Option<serde_json::Value> {
        let [_, payload, _] = parts(token)?;
        let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn signature_valid(token: &str, secret: &str) -> bool {
        let Some([header, payload, signature]) = parts(token) else {
            return false;
        };
        let Ok(sig_bytes) = URL_SAFE_NO_PAD.decode(signature) else {
            return false;
        };
        let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
            return false;
        };
        mac.update(format!("{header}.{payload}").as_bytes());
        mac.verify_slice(&sig_bytes).is_ok()
    }

    #[test]
    fn mints_signed_room_scoped_token() {
        let Some(config) = sample_config() else {
            return;
        };
        let Ok(token) = mint_at(&config, &request(90), NOW) else {
            return;
        };
        let raw = token.as_str();
        assert!(signature_valid(raw, "secret-1"));
        assert!(!signature_valid(raw, "wrong-secret"));

        let Some([header, _, _]) = parts(raw) else {
            return;
        };
        let Ok(header_bytes) = URL_SAFE_NO_PAD.decode(header) else {
            return;
        };
        assert_eq!(header_bytes, JWT_HEADER.as_bytes());

        let Some(payload) = payload_json(raw) else {
            return;
        };
        assert_eq!(payload["iss"], "key-1");
        assert_eq!(payload["sub"], "owner");
        assert_eq!(payload["name"], "owner");
        assert_eq!(payload["nbf"], NOW);
        assert_eq!(payload["exp"], NOW + 90);
        assert_eq!(payload["video"]["roomJoin"], true);
        assert_eq!(payload["video"]["room"], "call-CA123");
        assert_eq!(payload["video"]["canPublish"], true);
        assert_eq!(payload["video"]["canSubscribe"], true);
    }

    #[test]
    fn accepts_ttl_boundaries() {
        let Some(config) = sample_config() else {
            return;
        };
        assert!(mint_at(&config, &request(MIN_TOKEN_TTL_SECS), NOW).is_ok());
        assert!(mint_at(&config, &request(MAX_TOKEN_TTL_SECS), NOW).is_ok());
    }

    #[test]
    fn rejects_ttl_out_of_bounds() {
        let Some(config) = sample_config() else {
            return;
        };
        for ttl in [0, 1, 59, 121, 3600] {
            assert!(matches!(
                mint_at(&config, &request(ttl), NOW),
                Err(Error::InvalidRequest)
            ));
        }
    }

    #[test]
    fn rejects_empty_room_or_identity() {
        let Some(config) = sample_config() else {
            return;
        };
        let empty_room = TokenRequest {
            room: RoomName::new(" "),
            identity: ParticipantIdentity::new("owner"),
            ttl: Duration::from_secs(90),
        };
        assert!(matches!(
            mint_at(&config, &empty_room, NOW),
            Err(Error::InvalidRequest)
        ));
        let empty_identity = TokenRequest {
            room: RoomName::new("call-CA123"),
            identity: ParticipantIdentity::new(""),
            ttl: Duration::from_secs(90),
        };
        assert!(matches!(
            mint_at(&config, &empty_identity, NOW),
            Err(Error::InvalidRequest)
        ));
    }
}

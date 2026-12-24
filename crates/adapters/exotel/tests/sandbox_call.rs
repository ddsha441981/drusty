//! Live Exotel sandbox call through the Telephony port (T-082).
//!
//! Ignored by default — run manually with real trial credentials:
//! `EXOTEL_ACCOUNT_SID=... EXOTEL_API_KEY=... EXOTEL_API_TOKEN=... \
//!  EXOTEL_SUBDOMAIN=api.exotel.com EXOTEL_CALLER_ID=08040270204 \
//!  SANDBOX_CALLEE=+91... SANDBOX_STREAM_URL=wss://.../media \
//!  cargo test -p exotel --features client --test sandbox_call -- --ignored --nocapture`

use std::sync::Arc;

use exotel::{Client, Config};
use ports::telephony::{StreamCall, Telephony};

#[tokio::test]
#[ignore = "live Exotel sandbox call; needs EXOTEL_* env + SANDBOX_CALLEE + SANDBOX_STREAM_URL"]
async fn sandbox_call_places_stream_call_through_port() {
    let config = Config::from_env();
    assert!(config.is_ok(), "EXOTEL_* env vars must be set");
    let Ok(config) = config else { return };
    let caller_id = config.caller_id().to_owned();
    let client = Client::new(config);
    assert!(client.is_ok(), "exotel client construction failed");
    let Ok(client) = client else { return };
    let telephony: Arc<dyn Telephony> = Arc::new(client);
    let callee = std::env::var("SANDBOX_CALLEE");
    let stream_url = std::env::var("SANDBOX_STREAM_URL");
    assert!(
        callee.is_ok() && stream_url.is_ok(),
        "SANDBOX_CALLEE and SANDBOX_STREAM_URL must be set"
    );
    let (Ok(callee), Ok(stream_url)) = (callee, stream_url) else {
        return;
    };
    let call = StreamCall {
        to_number: callee,
        caller_id,
        stream_url,
    };
    let result = telephony.place_stream_call(&call).await;
    assert!(
        matches!(&result, Ok(sid) if !sid.as_str().is_empty()),
        "sandbox call failed: {result:?}"
    );
}

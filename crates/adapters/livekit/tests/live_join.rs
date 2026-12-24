//! Live LiveKit Cloud smoke test (T-087) — ignored by default.
//!
//! Run with `LIVEKIT_URL/LIVEKIT_API_KEY/LIVEKIT_API_SECRET` exported:
//! `cargo test -p livekit-adapter --features client --test live_join -- --ignored`

use std::time::Duration;

use livekit_adapter::{Client, Config};
use ports::voice_room::{
    AudioFrame, Error, JoinRequest, ParticipantIdentity, RoomName, TokenRequest, VoiceRoom,
};

#[tokio::test]
#[ignore = "requires LIVEKIT_* env and network access"]
async fn joins_publishes_and_closes() {
    let Ok(config) = Config::from_env() else {
        return;
    };
    let client = Client::new(config);
    let room = RoomName::new(format!("call-t087-smoke-{}", std::process::id()));
    let identity = ParticipantIdentity::new("agent-bridge");

    let minted = client
        .mint_token(&TokenRequest {
            room: room.clone(),
            identity: identity.clone(),
            ttl: Duration::from_secs(90),
        })
        .await;
    assert!(minted.is_ok(), "mint_token failed: {minted:?}");
    let Ok(token) = minted else { return };

    let joined = client
        .join(&JoinRequest {
            room,
            identity,
            token,
        })
        .await;
    assert!(joined.is_ok(), "join failed");
    let Ok(mut bridge) = joined else { return };

    let tone: Vec<i16> = (0..160)
        .map(|i| [0, 2000, 4000, 6000, 8000, 6000, 4000, 2000][i % 8])
        .collect();
    for _ in 0..10 {
        let published = bridge.publish(AudioFrame::new(tone.clone())).await;
        assert!(published.is_ok(), "publish failed: {published:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // No remote participant is present, so recv must stay pending (no error).
    let received = tokio::time::timeout(Duration::from_millis(300), bridge.recv()).await;
    assert!(
        received.is_err() || matches!(received, Ok(Ok(_))),
        "recv errored"
    );

    let closed = bridge.close().await;
    assert!(closed.is_ok(), "close failed: {closed:?}");
    assert!(matches!(bridge.close().await, Ok(())));
    assert!(matches!(
        bridge.publish(AudioFrame::new(tone)).await,
        Err(Error::Disconnected)
    ));
}

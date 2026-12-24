//! Exotel AgentStream WebSocket endpoint `/gateway/exotel/media` (T-089).
//!
//! Wraps the Exotel protocol codec (`exotel::agentstream`) into the shared
//! media-stream pump ([`serve_codec`]): snake_case JSON events and base64
//! 16-bit PCM 8 kHz frames in, PCM frames out to the session app, and PCM
//! frames back as base64 PCM16 8 kHz `media` messages.
//!
//! The route has no call id in the path: an Exotel outbound `StreamUrl` is
//! fixed before the call exists, so the call identity comes from the validated
//! `start` frame (`start.call_sid`); the session context is bootstrapped from
//! the `StreamUrl` query parameters echoed as `custom_parameters`.

use axum::extract::ws::{WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;

use crate::media::{
    self, FrameError, Outbound, SessionFactory, StreamCodec, StreamEvent, Transport,
};

/// Protocol codec for Exotel AgentStream frames over the shared media pump.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExotelCodec;

impl StreamCodec for ExotelCodec {
    fn parse_inbound(&self, text: &str) -> Result<StreamEvent, FrameError> {
        use exotel::agentstream::{self, Event};
        let event = agentstream::parse_event(text).map_err(map_error)?;
        Ok(match event {
            Event::Connected => StreamEvent::Ignored,
            Event::Start(start) => StreamEvent::Start(media::StartFrame {
                stream_sid: start.stream_sid,
                call_sid: start.call_sid,
                custom_parameters: start.custom_parameters,
            }),
            Event::Media(frame) => StreamEvent::Audio(frame.samples),
            Event::Stop { .. } => StreamEvent::Stop,
            Event::Mark(_) | Event::Dtmf(_) => StreamEvent::Ignored,
        })
    }

    fn encode_outbound(&self, stream_sid: &str, outbound: &Outbound) -> String {
        match outbound {
            Outbound::Audio(pcm) => exotel::agentstream::encode_media(stream_sid, pcm),
            Outbound::Mark(name) => exotel::agentstream::encode_mark(stream_sid, name),
        }
    }
}

fn map_error(err: exotel::agentstream::Error) -> FrameError {
    use exotel::agentstream::Error;
    match err {
        Error::Json(message) => FrameError::Json(message),
        Error::MissingField(field) => FrameError::MissingField(field),
        Error::UnknownEvent(event) => FrameError::UnknownEvent(event),
        Error::InvalidPayload => FrameError::InvalidPayload,
        Error::UnsupportedSampleRate(rate) => FrameError::UnsupportedFormat(rate),
    }
}

/// Router exposing `GET /gateway/exotel/media` (WebSocket upgrade).
pub fn router(factory: SessionFactory) -> Router {
    Router::new()
        .route("/gateway/exotel/media", get(exotel_ws))
        .with_state(factory)
}

async fn exotel_ws(State(factory): State<SessionFactory>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| serve(socket, factory))
        .into_response()
}

/// Serves one Exotel AgentStream WebSocket connection to completion.
pub async fn serve(socket: WebSocket, factory: SessionFactory) {
    let mut transport = media::SocketTransport::new(socket);
    media::serve_codec(&mut transport, None, &ExotelCodec, factory).await;
}

/// Serves one Exotel AgentStream connection over any [`Transport`] (tests).
pub async fn serve_transport<T: Transport>(transport: &mut T, factory: SessionFactory) {
    media::serve_codec(transport, None, &ExotelCodec, factory).await;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use axum::extract::ws::Message;
    use tokio::sync::mpsc;

    use super::*;
    use crate::media::SessionContext;
    use crate::test_log::{capture_logs, captured_text};

    const STREAM_SID: &str = "ad93c142b0e25e925cb18f4ede191";
    const CALL_SID: &str = "bb94d213f1969097ec81301342a01a";

    fn start_fixture() -> String {
        format!(
            r#"{{"event":"start","sequence_number":"1","stream_sid":"{STREAM_SID}","start":{{"stream_sid":"{STREAM_SID}","call_sid":"{CALL_SID}","account_sid":"solo616","from":"+919800112233","to":"+911200334455","media_format":{{"encoding":"base64","sample_rate":"8000","bit_rate":"128kbps"}},"custom_parameters":{{"alias":"CALLER-8","masked":"91xxxxxx3210","session":"sess-1","tenant":"personal"}}}}}}"#
        )
    }

    fn media_fixture(samples: &[i16]) -> String {
        exotel::agentstream::encode_media(STREAM_SID, samples)
    }

    struct FakeTransport {
        inbound: mpsc::Receiver<Message>,
        outbound: mpsc::Sender<Message>,
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn recv(&mut self) -> Option<Message> {
            self.inbound.recv().await
        }

        async fn send(&mut self, message: Message) -> bool {
            self.outbound.send(message).await.is_ok()
        }
    }

    async fn next_text(rx: &mut mpsc::Receiver<Message>) -> Option<String> {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(Message::Text(text))) => Some(text.as_str().to_owned()),
            _ => None,
        }
    }

    async fn wait_contains(needle: &str) -> bool {
        for _ in 0..100 {
            if captured_text().contains(needle) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    #[test]
    fn codec_maps_exotel_events_to_stream_events() {
        let codec = ExotelCodec;
        assert_eq!(
            codec.parse_inbound(r#"{"event":"connected","stream_sid":"s"}"#),
            Ok(StreamEvent::Ignored)
        );
        let parsed = codec.parse_inbound(&start_fixture());
        assert!(
            matches!(parsed, Ok(StreamEvent::Start(_))),
            "start fixture did not parse: {parsed:?}"
        );
        if let Ok(StreamEvent::Start(start)) = parsed {
            assert_eq!(start.call_sid, CALL_SID);
            assert_eq!(start.stream_sid, STREAM_SID);
            assert_eq!(
                start.custom_parameters.get("alias").map(String::as_str),
                Some("CALLER-8")
            );
        }
        assert_eq!(
            codec.parse_inbound(&media_fixture(&[1, -2, 3])),
            Ok(StreamEvent::Audio(vec![1, -2, 3]))
        );
        assert_eq!(
            codec.parse_inbound(r#"{"event":"stop","stream_sid":"s"}"#),
            Ok(StreamEvent::Stop)
        );
        assert_eq!(
            codec.parse_inbound(r#"{"event":"mark","stream_sid":"s","mark":{"name":"m"}}"#),
            Ok(StreamEvent::Ignored)
        );
        assert_eq!(
            codec.parse_inbound(r#"{"event":"dtmf","stream_sid":"s","dtmf":{"digit":"1"}}"#),
            Ok(StreamEvent::Ignored)
        );
        assert!(matches!(
            codec.parse_inbound(r#"{"event":"media","stream_sid":"s","media":{"payload":"!!!"}}"#),
            Err(FrameError::InvalidPayload)
        ));
        assert!(matches!(
            codec.parse_inbound(r#"{"event":"start","start":{"stream_sid":"s","call_sid":"c","media_format":{"sample_rate":"16000"}}}"#),
            Err(FrameError::UnsupportedFormat(16_000))
        ));
    }

    #[test]
    fn codec_encodes_outbound_pcm16_and_mark() {
        let codec = ExotelCodec;
        let encoded = codec.encode_outbound(STREAM_SID, &Outbound::Audio(vec![7, -7, 0]));
        assert_eq!(
            exotel::agentstream::parse_event(&encoded),
            Ok(exotel::agentstream::Event::Media(
                exotel::agentstream::MediaFrame {
                    stream_sid: STREAM_SID.to_owned(),
                    samples: vec![7, -7, 0],
                }
            ))
        );
        let mark = codec.encode_outbound(STREAM_SID, &Outbound::Mark("m1".to_owned()));
        assert!(matches!(
            exotel::agentstream::parse_event(&mark),
            Ok(exotel::agentstream::Event::Mark(_))
        ));
    }

    #[tokio::test]
    async fn pump_bootstraps_from_start_and_bridges_audio_both_ways() {
        let _ = capture_logs();
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let (ctx_tx, mut ctx_rx) = mpsc::channel(1);
        let factory: SessionFactory = Arc::new(move |ctx, mut inbound, outbound| {
            let ctx_tx = ctx_tx.clone();
            Box::pin(async move {
                if ctx_tx.send(ctx).await.is_err() {
                    return;
                }
                while let Some(frame) = inbound.recv().await {
                    if outbound.send(Outbound::Audio(frame.pcm)).await.is_err() {
                        break;
                    }
                }
            })
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle = tokio::spawn(async move { serve_transport(&mut transport, factory).await });

        assert!(in_tx
            .send(Message::Text(
                r#"{"event":"connected","stream_sid":"s"}"#.into()
            ))
            .await
            .is_ok());
        assert!(in_tx
            .send(Message::Text(start_fixture().into()))
            .await
            .is_ok());
        let ctx = tokio::time::timeout(Duration::from_secs(5), ctx_rx.recv()).await;
        assert!(
            matches!(ctx, Ok(Some(_))),
            "session context was not bootstrapped"
        );
        let Ok(Some(ctx)) = ctx else {
            return;
        };
        assert_eq!(
            ctx,
            SessionContext {
                call_sid: CALL_SID.to_owned(),
                stream_sid: STREAM_SID.to_owned(),
                tenant: "personal".to_owned(),
                session: "sess-1".to_owned(),
                caller: crate::identity::CallerContext {
                    alias: ports::pii_vault::CallerAlias::new("CALLER-8"),
                    label: None,
                    masked: "91xxxxxx3210".to_owned(),
                },
            }
        );

        // Malformed frames between media frames are skipped, not fatal.
        assert!(in_tx.send(Message::Text("not json".into())).await.is_ok());
        assert!(in_tx
            .send(Message::Text(media_fixture(&[1, 2, 3]).into()))
            .await
            .is_ok());
        let echoed = next_text(&mut out_rx).await;
        assert!(echoed.is_some(), "no outbound media frame");
        let Some(echoed) = echoed else {
            return;
        };
        assert_eq!(
            exotel::agentstream::parse_event(&echoed),
            Ok(exotel::agentstream::Event::Media(
                exotel::agentstream::MediaFrame {
                    stream_sid: STREAM_SID.to_owned(),
                    samples: vec![1, 2, 3],
                }
            ))
        );

        assert!(in_tx
            .send(Message::Text(r#"{"event":"stop","stream_sid":"s"}"#.into()))
            .await
            .is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))), "pump did not stop on stop");
        // PII invariant: the raw numbers in Exotel's start frame never reach logs.
        assert!(wait_contains("media stream stopped").await);
        let logs = captured_text();
        assert!(!logs.contains("9800112233"));
        assert!(!logs.contains("1200334455"));
        assert!(logs.contains(CALL_SID));
    }

    #[tokio::test]
    async fn pump_rejects_invalid_call_sid_and_missing_params() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_flag = Arc::clone(&called);
        let factory: SessionFactory = Arc::new(move |_ctx, _inbound, _outbound| {
            called_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {})
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle = tokio::spawn(async move { serve_transport(&mut transport, factory).await });
        let bad = r#"{"event":"start","start":{"stream_sid":"s","call_sid":"bad/sid","media_format":{"sample_rate":"8000"},"custom_parameters":{"alias":"A","masked":"m","session":"s","tenant":"t"}}}"#;
        assert!(in_tx.send(Message::Text(bad.into())).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));

        // Missing custom parameters also reject the stream.
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_flag = Arc::clone(&called);
        let factory: SessionFactory = Arc::new(move |_ctx, _inbound, _outbound| {
            called_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {})
        });
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle = tokio::spawn(async move { serve_transport(&mut transport, factory).await });
        let no_params = r#"{"event":"start","start":{"stream_sid":"s","call_sid":"CA123","media_format":{"sample_rate":"8000"}}}"#;
        assert!(in_tx.send(Message::Text(no_params.into())).await.is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn pump_stops_when_app_finishes_and_ignores_unsupported_rate() {
        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let factory: SessionFactory = Arc::new(|_ctx, _inbound, _outbound| Box::pin(async {}));
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle = tokio::spawn(async move { serve_transport(&mut transport, factory).await });
        assert!(in_tx
            .send(Message::Text(start_fixture().into()))
            .await
            .is_ok());
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));

        let (in_tx, in_rx) = mpsc::channel(16);
        let (out_tx, _out_rx) = mpsc::channel(16);
        let factory = media::noop_factory();
        let mut transport = FakeTransport {
            inbound: in_rx,
            outbound: out_tx,
        };
        let handle = tokio::spawn(async move { serve_transport(&mut transport, factory).await });
        let hd = r#"{"event":"start","start":{"stream_sid":"s","call_sid":"CA123","media_format":{"sample_rate":"16000"},"custom_parameters":{"alias":"A","masked":"m","session":"s","tenant":"t"}}}"#;
        assert!(in_tx.send(Message::Text(hd.into())).await.is_ok());
        drop(in_tx);
        let joined = tokio::time::timeout(Duration::from_secs(5), handle).await;
        assert!(matches!(joined, Ok(Ok(()))));
    }
}

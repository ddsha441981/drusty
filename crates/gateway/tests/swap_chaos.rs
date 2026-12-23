//! Chaos tests for the mid-call provider swap engine (T-023): stream drops
//! mid-sentence produce a filler, swap immediately, discard the unfinished
//! partial, replay canonical history + continue instruction, and continue
//! coherently. Also checks swap budgets.

use std::collections::VecDeque;

use async_trait::async_trait;
use futures_util::stream;
use gateway::swap::{
    Engine, Error, Event, Msg, ProviderSource, Reason, Replay, Trigger,
    DEFAULT_CONTINUE_INSTRUCTION,
};
use ports::{BrainError, Role, TokenChunk, TokenStream};

enum Item {
    Text(&'static str),
    Drop,
}

fn script(items: Vec<Item>) -> TokenStream {
    let mapped: Vec<Result<TokenChunk, BrainError>> = items
        .into_iter()
        .map(|item| match item {
            Item::Text(text) => Ok(TokenChunk {
                text: text.to_owned(),
            }),
            Item::Drop => Err(BrainError::StreamDropped),
        })
        .collect();
    Box::pin(stream::iter(mapped))
}

struct FakeSource {
    streams: VecDeque<TokenStream>,
    replays: Vec<Vec<(Role, String)>>,
}

impl FakeSource {
    fn new(scripts: Vec<Vec<Item>>) -> Self {
        Self {
            streams: scripts.into_iter().map(script).collect(),
            replays: Vec::new(),
        }
    }
}

#[async_trait]
impl ProviderSource for FakeSource {
    async fn open(&mut self, replay: Replay<'_>) -> Result<TokenStream, BrainError> {
        let snapshot = replay
            .messages()
            .into_iter()
            .map(|msg| (msg.role, msg.content.to_owned()))
            .collect();
        self.replays.push(snapshot);
        self.streams.pop_front().ok_or(BrainError::StreamDropped)
    }
}

#[tokio::test]
async fn swap_chaos_stream_drop_mid_call_plays_filler_and_continues() {
    let mut engine = Engine::new("ek second…");
    engine.push_caller("Kal meeting hai kya?");
    let mut source = FakeSource::new(vec![
        vec![
            Item::Text("Hello there."),
            Item::Text(" I was just"),
            Item::Drop,
        ],
        vec![Item::Text("Checking"), Item::Text(" the details.")],
    ]);
    let trigger = Trigger::new();

    let result = engine.respond(&mut source, &trigger).await;
    assert!(result.is_ok());
    let Some(transcript) = result.ok() else {
        return;
    };

    assert_eq!(
        transcript.events,
        vec![
            Event::Sentence("Hello there.".to_owned()),
            Event::Dropped,
            Event::Filler("ek second…".to_owned()),
            Event::Swap {
                attempt: 1,
                reason: Reason::Dropped,
            },
            Event::Sentence("Checking the details.".to_owned()),
        ]
    );
    assert_eq!(transcript.reply, "Hello there. Checking the details.");
    assert_eq!(transcript.swaps, 1);
    assert_eq!(transcript.fillers(), vec!["ek second…"]);

    // Canonical history keeps the spoken sentence and drops the partial.
    assert_eq!(
        engine.history().messages(),
        &[
            Msg::caller("Kal meeting hai kya?"),
            Msg::agent("Hello there. Checking the details."),
        ]
    );

    // Replacement provider saw history replay + continue instruction, never
    // the discarded partial sentence.
    assert_eq!(source.replays.len(), 2);
    let Some(replay) = source.replays.get(1) else {
        return;
    };
    assert_eq!(replay.len(), 3);
    assert_eq!(replay[0].0, Role::System);
    assert_eq!(replay[0].1, DEFAULT_CONTINUE_INSTRUCTION);
    assert_eq!(replay[1], (Role::User, "Kal meeting hai kya?".to_owned()));
    assert_eq!(replay[2], (Role::Assistant, "Hello there.".to_owned()));
    let replay_text: String = replay.iter().map(|(_, text)| text.as_str()).collect();
    assert!(!replay_text.contains("I was just"));
    assert!(!replay_text.contains("just"));
}

#[tokio::test]
async fn swap_chaos_two_drops_use_budget_and_merge_history() {
    let mut engine = Engine::new("ek second…");
    engine.push_caller("Kal meeting hai kya?");
    let mut source = FakeSource::new(vec![
        vec![Item::Text("First."), Item::Drop],
        vec![Item::Text("Second."), Item::Drop],
        vec![Item::Text("Third.")],
    ]);
    let trigger = Trigger::new();

    let result = engine.respond(&mut source, &trigger).await;
    assert!(result.is_ok());
    let Some(transcript) = result.ok() else {
        return;
    };
    assert_eq!(transcript.swaps, 2);
    assert_eq!(transcript.fillers(), vec!["ek second…", "ek second…"]);
    assert_eq!(transcript.reply, "First. Second. Third.");
    assert_eq!(
        engine.history().messages(),
        &[
            Msg::caller("Kal meeting hai kya?"),
            Msg::agent("First. Second. Third."),
        ]
    );
    assert_eq!(source.replays.len(), 3);
    if let Some(third_replay) = source.replays.get(2) {
        assert_eq!(
            third_replay[2],
            (Role::Assistant, "First. Second.".to_owned())
        );
    }
}

#[tokio::test]
async fn swap_chaos_exhausts_swap_budget() {
    let mut engine = Engine::new("ek second…").with_max_swaps(1);
    engine.push_caller("Hello?");
    let mut source = FakeSource::new(vec![
        vec![Item::Text("Part."), Item::Drop],
        vec![Item::Text("More."), Item::Drop],
        vec![Item::Text("Never reached.")],
    ]);
    let trigger = Trigger::new();

    let result = engine.respond(&mut source, &trigger).await;
    assert!(matches!(result, Err(Error::Exhausted)));
    assert_eq!(source.replays.len(), 2);
}

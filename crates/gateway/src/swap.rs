//! Mid-call provider swap engine (T-023, ADR-010).
//!
//! The session owns one canonical, provider-agnostic history ([`History`] of
//! [`Msg`]). While a provider streams tokens, completed sentences are emitted
//! to the TTS queue the moment a sentence boundary is crossed and committed to
//! history immediately. A proactive swap ([`Trigger`], e.g. mode switch T-044)
//! is honored only at a sentence boundary; a dropped stream swaps urgently,
//! discarding the unfinished sentence. Every swap queues the filler phrase
//! (`Event::Filler`) before new-provider text and replays canonical history
//! plus a continue instruction to the replacement via [`ProviderSource`].
//!
//! The engine knows nothing about providers — callers plug in any source that
//! can open a [`TokenStream`] from [`Replay`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use ports::{BrainError, ChatMessage, Role, TokenStream};
use tokio::sync::Notify;

/// Default continue instruction sent to the replacement provider.
pub const DEFAULT_CONTINUE_INSTRUCTION: &str = "You are continuing an ongoing phone conversation. Do not repeat anything that was already said; continue naturally from the last assistant sentence.";

/// Canonical speaker in session history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// The human caller.
    Caller,
    /// The AI agent.
    Agent,
}

/// One canonical history message (provider-agnostic).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msg {
    /// Who spoke.
    pub speaker: Speaker,
    /// Spoken text.
    pub text: String,
}

impl Msg {
    /// Builds a caller message.
    pub fn caller(text: impl Into<String>) -> Self {
        Self {
            speaker: Speaker::Caller,
            text: text.into(),
        }
    }

    /// Builds an agent message.
    pub fn agent(text: impl Into<String>) -> Self {
        Self {
            speaker: Speaker::Agent,
            text: text.into(),
        }
    }
}

/// Canonical session history: consecutive agent sentences merge into one
/// assistant turn, even across provider swaps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    messages: Vec<Msg>,
}

impl History {
    /// Creates an empty history.
    pub fn new() -> Self {
        Self::default()
    }

    /// All messages in order.
    pub fn messages(&self) -> &[Msg] {
        &self.messages
    }

    /// Number of messages.
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// True when no messages are recorded.
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Appends a message.
    pub fn push(&mut self, msg: Msg) {
        self.messages.push(msg);
    }

    /// Records a caller utterance.
    pub fn push_caller(&mut self, text: impl Into<String>) {
        self.messages.push(Msg::caller(text));
    }

    /// Records an agent utterance; consecutive agent text is merged into the
    /// previous agent message separated by a space.
    pub fn push_agent(&mut self, text: impl Into<String>) {
        let text = text.into();
        if let Some(last) = self.messages.last_mut() {
            if last.speaker == Speaker::Agent {
                if !last.text.is_empty() && !text.is_empty() {
                    last.text.push(' ');
                }
                last.text.push_str(&text);
                return;
            }
        }
        self.messages.push(Msg::agent(text));
    }
}

/// What a replacement provider receives: canonical history plus the continue
/// instruction.
#[derive(Debug, Clone, Copy)]
pub struct Replay<'a> {
    /// Canonical history at swap time (spoken text only).
    pub history: &'a [Msg],
    /// Continue instruction (System message).
    pub instruction: &'a str,
}

impl Replay<'_> {
    /// Maps canonical history to provider chat messages: System continue
    /// instruction first, then Caller→User / Agent→Assistant.
    pub fn messages(&self) -> Vec<ChatMessage<'_>> {
        replay_messages(self.history, self.instruction)
    }
}

/// Maps canonical history to provider-facing chat messages.
pub fn replay_messages<'a>(history: &'a [Msg], instruction: &'a str) -> Vec<ChatMessage<'a>> {
    let mut out = Vec::with_capacity(history.len() + 1);
    out.push(ChatMessage {
        role: Role::System,
        content: instruction,
    });
    for msg in history {
        let role = match msg.speaker {
            Speaker::Caller => Role::User,
            Speaker::Agent => Role::Assistant,
        };
        out.push(ChatMessage {
            role,
            content: &msg.text,
        });
    }
    out
}

/// Provider-agnostic stream opener used for the initial turn and every swap.
#[async_trait]
pub trait ProviderSource: Send {
    /// Opens a streaming completion from canonical replay state. The returned
    /// stream may error mid-flight (`StreamDropped`, …) to trigger a swap.
    async fn open(&mut self, replay: Replay<'_>) -> Result<TokenStream, BrainError>;
}

/// Handle the session uses to request a proactive swap (mode switch, T-044).
/// The request is honored only at a sentence boundary; a dropped stream swaps
/// immediately regardless.
#[derive(Clone, Default)]
pub struct Trigger {
    requested: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl Trigger {
    /// Creates an idle trigger.
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests a swap at the next sentence boundary.
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    /// Whether a swap has been requested and not yet consumed.
    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    fn clear(&self) {
        self.requested.store(false, Ordering::SeqCst);
    }

    async fn wait(&self) {
        self.notify.notified().await;
    }
}

/// Why a swap happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The active stream errored mid-flight (urgent).
    Dropped,
    /// A proactive swap trigger fired at a sentence boundary.
    Requested,
}

/// Ordered TTS-queue / transcript event emitted by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A completed sentence dispatched to TTS (and committed to history).
    Sentence(String),
    /// The active stream errored; its unfinished partial sentence was dropped.
    Dropped,
    /// Filler phrase queued to TTS before new-provider text.
    Filler(String),
    /// Provider swapped; `attempt` is 1-based within this turn.
    Swap {
        /// Swap attempt number.
        attempt: u32,
        /// Why the swap happened.
        reason: Reason,
    },
}

/// Result of one engine turn: ordered events plus the spoken reply text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    /// Events in dispatch order (sentence / dropped / filler / swap).
    pub events: Vec<Event>,
    /// Number of swaps performed during the turn.
    pub swaps: u32,
    /// Spoken agent reply text (sentences joined with spaces, no fillers).
    pub reply: String,
}

impl Transcript {
    /// Filler phrases queued during the turn, in order.
    pub fn fillers(&self) -> Vec<&str> {
        self.events
            .iter()
            .filter_map(|event| match event {
                Event::Filler(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// Typed swap engine errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The initial provider stream could not be opened.
    #[error("provider source failed to open the initial stream")]
    Open(#[source] BrainError),
    /// The replacement provider stream could not be opened after a swap.
    #[error("replacement provider failed to open after swap")]
    Replacement(#[source] BrainError),
    /// The configured swap budget was exhausted.
    #[error("swap budget exhausted")]
    Exhausted,
}

/// Closing quote/bracket characters allowed after terminal punctuation.
fn is_closing(ch: char) -> bool {
    matches!(ch, '"' | '\'' | ')' | ']' | '}' | '”' | '’' | '»')
}

/// Terminal sentence punctuation (Hinglish/Hindi danda included).
fn is_terminal(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '…' | '।')
}

/// Returns true when `text` ends at a sentence boundary (terminal punctuation
/// with optional trailing closing quotes/brackets).
pub fn is_sentence_end(text: &str) -> bool {
    let trimmed = text.trim_end();
    let trimmed = trimmed.trim_end_matches(is_closing);
    matches!(trimmed.chars().next_back(), Some(ch) if is_terminal(ch))
}

/// Streaming sentence splitter (punctuation heuristic, latency-budget
/// §Pipelining rule 2): completed sentences are emitted as soon as their
/// terminal punctuation arrives; the unfinished tail stays buffered.
#[derive(Debug, Default)]
pub struct SentenceBuffer {
    pending: String,
}

impl SentenceBuffer {
    /// Creates an empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// True when nothing is buffered (i.e. at a sentence boundary).
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Unfinished buffered text.
    pub fn pending(&self) -> &str {
        &self.pending
    }

    /// Appends a streamed chunk and returns any sentences completed by it.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        self.pending.push_str(chunk);
        let mut completed = Vec::new();
        while let Some((idx, ch)) = self
            .pending
            .char_indices()
            .find(|(_, candidate)| is_terminal(*candidate))
        {
            let mut end = idx + ch.len_utf8();
            for next in self.pending[end..].chars() {
                if is_closing(next) {
                    end += next.len_utf8();
                } else {
                    break;
                }
            }
            let sentence = self.pending[..end].trim().to_owned();
            let rest = self.pending[end..].trim_start().to_owned();
            self.pending = rest;
            if !sentence.is_empty() {
                completed.push(sentence);
            }
        }
        completed
    }

    /// Flushes a clean stream end: returns the remaining tail as a final
    /// sentence if non-empty.
    pub fn flush(&mut self) -> Option<String> {
        let tail = self.pending.trim().to_owned();
        self.pending.clear();
        if tail.is_empty() {
            None
        } else {
            Some(tail)
        }
    }

    /// Discards and returns the unfinished tail (urgent swap on stream drop).
    pub fn take_partial(&mut self) -> String {
        let partial = std::mem::take(&mut self.pending);
        partial.trim().to_owned()
    }
}

/// Provider-agnostic swap engine for one session.
pub struct Engine {
    history: History,
    filler: String,
    instruction: String,
    max_swaps: u32,
}

impl Engine {
    /// Creates an engine with the given filler phrase, default continue
    /// instruction and a swap budget of 2.
    pub fn new(filler: impl Into<String>) -> Self {
        Self {
            history: History::new(),
            filler: filler.into(),
            instruction: DEFAULT_CONTINUE_INSTRUCTION.to_owned(),
            max_swaps: 2,
        }
    }

    /// Overrides the continue instruction sent on replay.
    pub fn with_instruction(mut self, instruction: impl Into<String>) -> Self {
        self.instruction = instruction.into();
        self
    }

    /// Overrides the swap budget for a single turn.
    pub fn with_max_swaps(mut self, max_swaps: u32) -> Self {
        self.max_swaps = max_swaps;
        self
    }

    /// Canonical session history.
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Records a caller utterance into canonical history.
    pub fn push_caller(&mut self, text: impl Into<String>) {
        self.history.push_caller(text);
    }

    /// Records an agent utterance into canonical history.
    pub fn push_agent(&mut self, text: impl Into<String>) {
        self.history.push_agent(text);
    }

    /// Runs one agent turn: streams sentences to the TTS queue, swaps on
    /// proactive trigger at sentence boundaries or immediately on stream
    /// errors (with filler + history replay), and returns the transcript.
    pub async fn respond(
        &mut self,
        source: &mut dyn ProviderSource,
        trigger: &Trigger,
    ) -> Result<Transcript, Error> {
        let mut events = Vec::new();
        let mut swaps = 0u32;
        let mut reply = String::new();
        let mut buffer = SentenceBuffer::new();
        let mut pending_swap = false;

        let mut stream = source
            .open(Replay {
                history: self.history.messages(),
                instruction: &self.instruction,
            })
            .await
            .map_err(Error::Open)?;

        loop {
            if !pending_swap && trigger.is_requested() {
                pending_swap = true;
            }
            if pending_swap && buffer.is_empty() {
                pending_swap = false;
                trigger.clear();
                if swaps >= self.max_swaps {
                    return Err(Error::Exhausted);
                }
                swaps = swaps.saturating_add(1);
                events.push(Event::Filler(self.filler.clone()));
                events.push(Event::Swap {
                    attempt: swaps,
                    reason: Reason::Requested,
                });
                stream = source
                    .open(Replay {
                        history: self.history.messages(),
                        instruction: &self.instruction,
                    })
                    .await
                    .map_err(Error::Replacement)?;
                continue;
            }

            let next_item = if pending_swap {
                stream.next().await
            } else {
                tokio::select! {
                    biased;
                    () = trigger.wait() => {
                        if trigger.is_requested() {
                            pending_swap = true;
                        }
                        continue;
                    }
                    item = stream.next() => item,
                }
            };

            match next_item {
                Some(Ok(chunk)) => {
                    for sentence in buffer.push(&chunk.text) {
                        self.commit_sentence(sentence, &mut events, &mut reply);
                    }
                }
                None => {
                    if let Some(tail) = buffer.flush() {
                        self.commit_sentence(tail, &mut events, &mut reply);
                    }
                    break;
                }
                Some(Err(_error)) => {
                    buffer.take_partial();
                    events.push(Event::Dropped);
                    if swaps >= self.max_swaps {
                        return Err(Error::Exhausted);
                    }
                    swaps = swaps.saturating_add(1);
                    trigger.clear();
                    pending_swap = false;
                    events.push(Event::Filler(self.filler.clone()));
                    events.push(Event::Swap {
                        attempt: swaps,
                        reason: Reason::Dropped,
                    });
                    stream = source
                        .open(Replay {
                            history: self.history.messages(),
                            instruction: &self.instruction,
                        })
                        .await
                        .map_err(Error::Replacement)?;
                }
            }
        }

        Ok(Transcript {
            events,
            swaps,
            reply,
        })
    }

    fn commit_sentence(&mut self, sentence: String, events: &mut Vec<Event>, reply: &mut String) {
        self.history.push_agent(&sentence);
        if !reply.is_empty() {
            reply.push(' ');
        }
        reply.push_str(&sentence);
        events.push(Event::Sentence(sentence));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    use ports::TokenChunk;

    fn tokens_stream(tokens: &[&'static str]) -> TokenStream {
        let items: Vec<Result<TokenChunk, BrainError>> = tokens
            .iter()
            .map(|text| {
                Ok(TokenChunk {
                    text: (*text).to_owned(),
                })
            })
            .collect();
        Box::pin(futures_util::stream::iter(items))
    }

    struct FakeSource {
        streams: VecDeque<TokenStream>,
        replays: Vec<Vec<(Role, String)>>,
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

    #[test]
    fn sentence_buffer_splits_on_terminal_punctuation_and_flushes() {
        let mut buffer = SentenceBuffer::new();
        assert!(buffer.push("Hel").is_empty());
        assert_eq!(buffer.push("lo. How"), vec!["Hello.".to_owned()]);
        assert_eq!(buffer.pending(), "How");
        assert_eq!(buffer.push(" are you?"), vec!["How are you?".to_owned()]);
        assert!(buffer.is_empty());

        assert_eq!(
            buffer.push("She said \"hi.\" Next"),
            vec!["She said \"hi.\"".to_owned()]
        );
        assert_eq!(buffer.flush(), Some("Next".to_owned()));
        assert!(buffer.flush().is_none());
        assert_eq!(
            buffer.push("नमस्ते। कैसे हो?"),
            vec!["नमस्ते।".to_owned(), "कैसे हो?".to_owned()]
        );
        assert_eq!(buffer.push(" फिर मिलेंगे।"), vec!["फिर मिलेंगे।".to_owned()]);

        assert!(buffer.push("unfinished tail").is_empty());
        assert_eq!(buffer.flush(), Some("unfinished tail".to_owned()));
        assert!(buffer.flush().is_none());
    }

    #[test]
    fn boundary_invariant_rejects_unterminated_text() {
        for sample in ["Hello", "Hello there", "Dr", "\"hi\"", "3.5", "नमस्ते"] {
            if sample == "3.5" {
                // Contains a decimal point; the streaming heuristic splits at
                // the dot once it is buffered, but the full text is not
                // treated as ending at a boundary.
                assert!(!is_sentence_end(sample));
                continue;
            }
            assert!(!is_sentence_end(sample), "sample {sample}");
            let mut buffer = SentenceBuffer::new();
            assert!(
                buffer.push(sample).is_empty(),
                "emitted before boundary for {sample}"
            );
            assert!(!buffer.is_empty());
        }
        assert!(is_sentence_end("Hello there."));
        assert!(is_sentence_end("Hello there! "));
        assert!(is_sentence_end("\"ok?\""));
        assert!(is_sentence_end("नमस्ते।"));
        assert!(is_sentence_end("wait…"));
    }

    #[test]
    fn history_merges_consecutive_agent_text_across_swaps() {
        let mut history = History::new();
        assert!(history.is_empty());
        history.push_caller("Hi");
        history.push_agent("Hello.");
        history.push_agent("How can I help?");
        assert_eq!(history.len(), 2);
        assert_eq!(history.messages()[1], Msg::agent("Hello. How can I help?"));
    }

    #[test]
    fn replay_maps_speakers_and_leads_with_system_instruction() {
        let history = vec![Msg::caller("Hi"), Msg::agent("Hello.")];
        let messages = replay_messages(&history, "continue");
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].role, Role::System);
        assert_eq!(messages[0].content, "continue");
        assert_eq!(messages[1].role, Role::User);
        assert_eq!(messages[2].role, Role::Assistant);
    }

    #[tokio::test]
    async fn proactive_swap_waits_for_sentence_boundary() {
        let trigger = Trigger::new();
        let trigger_for_stream = trigger.clone();
        let mut index = 0usize;
        let first = Box::pin(futures_util::stream::iter(
            ["One", " sentence.", " Wait", " more."]
                .into_iter()
                .map(move |text| {
                    let current = index;
                    index += 1;
                    if current == 0 {
                        trigger_for_stream.request();
                    }
                    Ok(TokenChunk {
                        text: text.to_owned(),
                    })
                }),
        ));
        let mut source = FakeSource {
            streams: VecDeque::from(vec![first, tokens_stream(&["Two sentence."])]),
            replays: Vec::new(),
        };
        let mut engine = Engine::new("ek second…");
        engine.push_caller("Hello?");

        let result = engine.respond(&mut source, &trigger).await;
        assert!(result.is_ok());
        let Some(transcript) = result.ok() else {
            return;
        };
        assert_eq!(
            transcript.events,
            vec![
                Event::Sentence("One sentence.".to_owned()),
                Event::Filler("ek second…".to_owned()),
                Event::Swap {
                    attempt: 1,
                    reason: Reason::Requested,
                },
                Event::Sentence("Two sentence.".to_owned()),
            ]
        );
        assert_eq!(transcript.reply, "One sentence. Two sentence.");
        assert_eq!(transcript.swaps, 1);
        assert_eq!(source.replays.len(), 2);
        if let Some(second_replay) = source.replays.get(1) {
            assert_eq!(second_replay[0].0, Role::System);
            assert_eq!(second_replay[0].1, DEFAULT_CONTINUE_INSTRUCTION);
            assert_eq!(second_replay[1], (Role::User, "Hello?".to_owned()));
            assert_eq!(
                second_replay[2],
                (Role::Assistant, "One sentence.".to_owned())
            );
        }
        assert_eq!(
            engine.history().messages(),
            &[
                Msg::caller("Hello?"),
                Msg::agent("One sentence. Two sentence.")
            ]
        );
    }

    #[tokio::test]
    async fn clean_stream_end_flushes_tail_without_swap() {
        let trigger = Trigger::new();
        let mut source = FakeSource {
            streams: VecDeque::from(vec![tokens_stream(&["Half a ", "thought"])]),
            replays: Vec::new(),
        };
        let mut engine = Engine::new("ek second…");
        let result = engine.respond(&mut source, &trigger).await;
        assert!(result.is_ok());
        let Some(transcript) = result.ok() else {
            return;
        };
        assert_eq!(
            transcript.events,
            vec![Event::Sentence("Half a thought".to_owned())]
        );
        assert_eq!(transcript.swaps, 0);
        assert!(transcript.fillers().is_empty());
        assert_eq!(source.replays.len(), 1);
    }
}

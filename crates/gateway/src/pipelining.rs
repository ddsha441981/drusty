//! Sentence-level pipelining: LLM tokens → sentence splitter → TTS queue (T-030).
//!
//! The splitter implements the latency-budget §Pipelining rule 2 heuristic:
//! a sentence is emitted the moment its terminal punctuation arrives, with a
//! length fallback for run-on clauses. It is Hinglish-aware: Devanagari danda
//! (`।`/`॥`), English `.?!…`, grouped punctuation (`?!`, `...`), closing
//! quotes/brackets, decimals (`10.30`, `₹499.50`), dotted abbreviations
//! (`a.m.`, `e.g.`, `U.S.`), titles (`Dr.`, `Mr.`, `Mrs.`) and `Rs.`/`No.`
//! before digits do not cause false splits.
//!
//! [`start_turn`] wires a [`ports::TokenStream`] to a bounded sentence queue
//! feeding one ordered TTS worker; the worker dispatches each completed
//! sentence to [`ports::Tts::stream`] as soon as it is split, so the first
//! synthesis call happens while the LLM is still streaming. Synthesized PCM
//! chunks arrive on [`RunningTurn::audio`] as they are produced (never a full
//! utterance buffer); the bounded queues provide back-pressure to both sides.

use std::sync::Arc;

use futures_util::StreamExt;
use ports::tts::{AudioChunk, Error as TtsError, Request, Tts, VoiceParams};
use ports::{BrainError, TokenStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::config::DEFAULT_SENTENCE_MAX_CHARS;

/// Bounded capacity between the LLM token reader and the TTS queue worker.
const SENTENCE_QUEUE_CAPACITY: usize = 4;

/// Bounded capacity between the TTS worker and the media pump consumer.
const AUDIO_QUEUE_CAPACITY: usize = 64;

/// Closing quote/bracket characters allowed after terminal punctuation.
fn is_closing(ch: char) -> bool {
    matches!(ch, '"' | '\'' | ')' | ']' | '}' | '”' | '’' | '»')
}

/// Terminal sentence punctuation (Hinglish/Hindi danda included).
fn is_terminal(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '…' | '।' | '॥')
}

/// Abbreviations that never end a sentence when followed by a dot.
const ALWAYS_ABBREVIATIONS: &[&str] = &[
    "dr", "mr", "mrs", "ms", "prof", "sr", "jr", "st", "shri", "smt", "vs", "approx", "fig", "vol",
    "dept", "govt", "pvt", "ltd", "inc", "co", "corp", "univ", "assoc", "bldg", "apt", "ave",
    "blvd", "rd", "sq",
];

/// Abbreviations that are only non-boundaries when followed by a digit
/// (e.g. `No. 1`, `Rs. 500`); otherwise they end a sentence (`No. I won't.`).
const DIGIT_ABBREVIATIONS: &[&str] = &["no", "nos", "rs", "inr"];

/// Returns the ASCII alphanumeric/dot token immediately before `dot_idx`.
fn token_before_dot(s: &str, dot_idx: usize) -> &str {
    let bytes = s.as_bytes();
    let mut start = dot_idx;
    while start > 0 {
        let byte = bytes[start - 1];
        if byte.is_ascii_alphanumeric() || byte == b'.' {
            start -= 1;
        } else {
            break;
        }
    }
    &s[start..dot_idx]
}

/// True for dotted letter abbreviations/acronyms like `a.m.`, `e.g.`, `U.S.`.
fn is_dotted_abbreviation(token: &str) -> bool {
    if !token.contains('.') {
        return false;
    }
    let mut segments = token.split('.');
    let mut count = 0usize;
    for segment in &mut segments {
        count += 1;
        let len = segment.chars().count();
        if len == 0 || len > 2 || !segment.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return false;
        }
    }
    count >= 2
}

/// True when the dot at `dot_idx` in `s` is *not* a sentence boundary.
fn dot_is_not_boundary(s: &str, dot_idx: usize) -> bool {
    let before = &s[..dot_idx];
    let after = &s[dot_idx + 1..];
    let prev = before.chars().next_back();
    let next = after.chars().next();

    // Decimal / numeric separator: `10.30`, `₹499.50`, `24.12.2025`.
    if let (Some(left), Some(right)) = (prev, next) {
        if left.is_ascii_digit() && right.is_ascii_digit() {
            return true;
        }
    }
    // Attached suffix: domains, filenames, decimals with trailing symbols.
    if let Some(right) = next {
        if !right.is_whitespace() && !is_closing(right) && !is_terminal(right) {
            return true;
        }
    }
    // Final dot of an ellipsis run (`...`) is a boundary, not an abbreviation.
    if prev == Some('.') {
        return false;
    }

    let token = token_before_dot(s, dot_idx);
    let lower = token.to_ascii_lowercase();
    if is_dotted_abbreviation(&lower) {
        return true;
    }
    if token.len() == 1 && token.chars().all(|ch| ch.is_ascii_alphabetic()) {
        // Initial like `A. K. Singh`.
        return true;
    }
    if ALWAYS_ABBREVIATIONS.contains(&lower.as_str()) {
        return true;
    }
    if DIGIT_ABBREVIATIONS.contains(&lower.as_str()) {
        let next_non_space = after.chars().find(|ch| !ch.is_whitespace());
        // Defer when nothing follows yet (streaming chunk boundary); sort it
        // out when the next character arrives, or on flush.
        return match next_non_space {
            Some(ch) => ch.is_ascii_digit(),
            None => true,
        };
    }
    false
}

/// Returns true when `text` ends at a sentence boundary (terminal punctuation
/// with optional trailing closing quotes/brackets, excluding abbreviations
/// and decimals).
pub fn is_sentence_end(text: &str) -> bool {
    let trimmed = text.trim_end();
    let trimmed = trimmed.trim_end_matches(is_closing);
    let Some((idx, last)) = trimmed.char_indices().next_back() else {
        return false;
    };
    if !is_terminal(last) {
        return false;
    }
    if last == '.' && dot_is_not_boundary(trimmed, idx) {
        return false;
    }
    true
}

/// Finds the byte index just past the first complete sentence in `s`, if any.
fn find_sentence_end(s: &str) -> Option<usize> {
    for (idx, ch) in s.char_indices() {
        if !is_terminal(ch) {
            continue;
        }
        if ch == '.' {
            if dot_is_not_boundary(s, idx) {
                continue;
            }
            // Interior dots of an ellipsis run (`...`) are not boundaries.
            if s[idx + 1..].starts_with('.') {
                continue;
            }
        }
        let mut end = idx + ch.len_utf8();
        // Group repeated terminal punctuation (`?!`, `!!`, ellipsis runs).
        for next in s[end..].chars() {
            if is_terminal(next) {
                end += next.len_utf8();
            } else {
                break;
            }
        }
        // Attach closing quotes/brackets that follow the punctuation.
        for next in s[end..].chars() {
            if is_closing(next) {
                end += next.len_utf8();
            } else {
                break;
            }
        }
        return Some(end);
    }
    None
}

/// Returns the byte index where a run-on buffer should be force-split, at a
/// natural boundary before `max_chars` characters.
fn forced_split_end(pending: &str, max_chars: usize) -> Option<usize> {
    let mut chars = pending.char_indices();
    for _ in 0..max_chars {
        chars.next()?;
    }
    let limit = match chars.next() {
        Some((idx, _)) => idx,
        None => return None,
    };
    let head = &pending[..limit];
    let mut soft: Option<usize> = None;
    for (idx, ch) in head.char_indices() {
        if ch.is_whitespace() {
            soft = Some(idx);
        } else if matches!(ch, ',' | ';' | ':' | '—' | '–') {
            soft = Some(idx + ch.len_utf8());
        }
    }
    if let Some(end) = soft {
        if end > 0 && !pending[..end].trim().is_empty() {
            return Some(end);
        }
    }
    Some(limit)
}

/// Streaming sentence splitter (latency-budget §Pipelining rule 2): completed
/// sentences are emitted as soon as their terminal punctuation arrives; the
/// unfinished tail stays buffered. A length heuristic force-splits run-on
/// clauses at the last natural boundary once they exceed `max_chars`.
#[derive(Debug, Clone)]
pub struct SentenceSplitter {
    pending: String,
    max_chars: usize,
}

impl Default for SentenceSplitter {
    fn default() -> Self {
        Self::new()
    }
}

impl SentenceSplitter {
    /// Creates an empty splitter using [`DEFAULT_SENTENCE_MAX_CHARS`].
    pub fn new() -> Self {
        Self::with_max_chars(DEFAULT_SENTENCE_MAX_CHARS)
    }

    /// Creates an empty splitter with a custom length-heuristic limit
    /// (values below 1 are treated as 1).
    pub fn with_max_chars(max_chars: usize) -> Self {
        Self {
            pending: String::new(),
            max_chars: max_chars.max(1),
        }
    }

    /// True when nothing is buffered (i.e. at a sentence boundary).
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Unfinished buffered text.
    pub fn pending(&self) -> &str {
        &self.pending
    }

    /// Maximum characters buffered before the length heuristic force-splits.
    pub fn max_chars(&self) -> usize {
        self.max_chars
    }

    /// Appends a streamed chunk and returns any sentences completed by it.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        self.pending.push_str(chunk);
        let mut completed = Vec::new();
        loop {
            if let Some(end) = find_sentence_end(&self.pending) {
                self.emit_upto(end, &mut completed);
                continue;
            }
            if self.pending.chars().count() > self.max_chars {
                if let Some(end) = forced_split_end(&self.pending, self.max_chars) {
                    self.emit_upto(end, &mut completed);
                    continue;
                }
            }
            break;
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

    fn emit_upto(&mut self, end: usize, completed: &mut Vec<String>) {
        let sentence = self.pending[..end].trim().to_owned();
        let rest = self.pending[end..].trim_start().to_owned();
        self.pending = rest;
        if !sentence.is_empty() {
            completed.push(sentence);
        }
    }
}

/// Typed errors from a pipelined turn.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PipelineError {
    /// The LLM token stream errored; its unfinished partial sentence was
    /// discarded and sentences already dispatched still synthesize.
    #[error("llm stream failed: {0}")]
    Llm(#[source] BrainError),
    /// The TTS provider rejected a request or its audio stream failed.
    #[error(transparent)]
    Tts(#[from] TtsError),
    /// The audio consumer was dropped before synthesis finished (barge-in).
    #[error("audio receiver dropped")]
    AudioClosed,
    /// Caller barge-in cancelled the turn (T-029) before synthesis finished.
    #[error("turn barged in by caller speech")]
    BargedIn,
    /// A pipeline task failed unexpectedly.
    #[error("pipeline task failed")]
    TaskFailed,
}

/// Counters for one completed pipelined turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TurnSummary {
    /// Completed sentences dispatched to TTS.
    pub sentences: usize,
    /// LLM token chunks consumed.
    pub llm_chunks: usize,
    /// PCM audio chunks forwarded to the audio receiver.
    pub audio_chunks: usize,
    /// Total PCM samples forwarded.
    pub samples: usize,
}

struct WorkerSummary {
    chunks: usize,
    samples: usize,
}

/// Counters for flushing queued TTS chunks on barge-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioFlush {
    /// Queued PCM chunks dropped.
    pub chunks: usize,
    /// PCM samples dropped.
    pub samples: usize,
}

/// A running pipelined turn: audio chunks stream out while the LLM keeps
/// producing tokens.
pub struct RunningTurn {
    /// Synthesized PCM chunks in sentence order; closes when the turn ends.
    pub audio: mpsc::Receiver<AudioChunk>,
    cancel: watch::Sender<bool>,
    completion: JoinHandle<Result<TurnSummary, PipelineError>>,
}

impl RunningTurn {
    /// Cancels the turn immediately on barge-in (T-029): signals the LLM
    /// reader and TTS worker to stop, closes the audio producer, and makes
    /// [`Self::finish`] return [`PipelineError::BargedIn`].
    pub fn barge_in(&self) {
        let _ = self.cancel.send_replace(true);
    }

    /// Drops every TTS chunk already queued in [`Self::audio`] without
    /// blocking (barge-in queue flush).
    pub fn flush_audio(&mut self) -> AudioFlush {
        let mut flush = AudioFlush::default();
        while let Ok(chunk) = self.audio.try_recv() {
            flush.chunks += 1;
            flush.samples += chunk.samples().len();
        }
        flush
    }

    /// Waits for the LLM and TTS worker to finish and returns the turn summary
    /// or the first typed error. Drain [`Self::audio`] concurrently so the
    /// bounded audio queue never stalls the worker.
    pub async fn finish(self) -> Result<TurnSummary, PipelineError> {
        match self.completion.await {
            Ok(result) => result,
            Err(_) => Err(PipelineError::TaskFailed),
        }
    }
}

/// Starts a pipelined turn: tokens are split into sentences on the fly, each
/// sentence is dispatched to `tts` through a bounded queue as soon as it is
/// complete, and PCM chunks arrive on [`RunningTurn::audio`].
///
/// Validates `params` up front so invalid voice configuration fails before the
/// LLM stream is touched.
pub fn start_turn(
    tokens: TokenStream,
    splitter: SentenceSplitter,
    tts: Arc<dyn Tts>,
    params: VoiceParams,
) -> Result<RunningTurn, PipelineError> {
    params.validate()?;
    let (sentence_tx, sentence_rx) = mpsc::channel(SENTENCE_QUEUE_CAPACITY);
    let (audio_tx, audio_rx) = mpsc::channel(AUDIO_QUEUE_CAPACITY);
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let worker = tokio::spawn(tts_worker(
        sentence_rx,
        tts,
        params,
        audio_tx,
        cancel_rx.clone(),
    ));
    let completion = tokio::spawn(run_llm(tokens, splitter, sentence_tx, worker, cancel_rx));
    Ok(RunningTurn {
        audio: audio_rx,
        cancel: cancel_tx,
        completion,
    })
}

/// Resolves once barge-in is signalled (or the turn handle was dropped).
async fn cancel_requested(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            return;
        }
    }
}

async fn tts_worker(
    mut sentences: mpsc::Receiver<String>,
    tts: Arc<dyn Tts>,
    params: VoiceParams,
    audio_tx: mpsc::Sender<AudioChunk>,
    mut cancel: watch::Receiver<bool>,
) -> Result<WorkerSummary, PipelineError> {
    let mut summary = WorkerSummary {
        chunks: 0,
        samples: 0,
    };
    loop {
        let next_sentence = tokio::select! {
            biased;
            _ = cancel_requested(&mut cancel) => return Err(PipelineError::BargedIn),
            next = sentences.recv() => next,
        };
        let Some(text) = next_sentence else {
            break;
        };
        let request = Request {
            text: &text,
            params: &params,
        };
        let started = tokio::select! {
            biased;
            _ = cancel_requested(&mut cancel) => return Err(PipelineError::BargedIn),
            started = tts.stream(&request) => started,
        };
        let mut stream = started?;
        loop {
            let item = tokio::select! {
                biased;
                _ = cancel_requested(&mut cancel) => return Err(PipelineError::BargedIn),
                item = stream.next() => item,
            };
            let Some(item) = item else {
                break;
            };
            let chunk = item?;
            summary.chunks += 1;
            summary.samples += chunk.samples().len();
            let sent = tokio::select! {
                biased;
                _ = cancel_requested(&mut cancel) => return Err(PipelineError::BargedIn),
                sent = audio_tx.send(chunk) => sent,
            };
            if sent.is_err() {
                return Err(PipelineError::AudioClosed);
            }
        }
    }
    Ok(summary)
}

async fn run_llm(
    mut tokens: TokenStream,
    mut splitter: SentenceSplitter,
    sentences_tx: mpsc::Sender<String>,
    worker: JoinHandle<Result<WorkerSummary, PipelineError>>,
    mut cancel: watch::Receiver<bool>,
) -> Result<TurnSummary, PipelineError> {
    let mut llm_chunks = 0usize;
    let mut sentences = 0usize;
    let mut llm_error: Option<BrainError> = None;
    let mut barged = false;

    'read: loop {
        let next = tokio::select! {
            biased;
            _ = cancel_requested(&mut cancel) => {
                barged = true;
                break;
            }
            next = tokens.next() => next,
        };
        match next {
            Some(Ok(chunk)) => {
                llm_chunks += 1;
                for sentence in splitter.push(&chunk.text) {
                    let sent = tokio::select! {
                        biased;
                        _ = cancel_requested(&mut cancel) => {
                            barged = true;
                            break;
                        }
                        sent = sentences_tx.send(sentence) => sent,
                    };
                    if sent.is_err() {
                        break 'read;
                    }
                    sentences += 1;
                }
                if barged {
                    break;
                }
            }
            Some(Err(error)) => {
                splitter.take_partial();
                llm_error = Some(error);
                break;
            }
            None => {
                if let Some(tail) = splitter.flush() {
                    let sent = tokio::select! {
                        biased;
                        _ = cancel_requested(&mut cancel) => {
                            barged = true;
                            break;
                        }
                        sent = sentences_tx.send(tail) => sent,
                    };
                    if sent.is_ok() && !barged {
                        sentences += 1;
                    }
                }
                break;
            }
        }
    }
    drop(sentences_tx);

    let worker_result = worker.await.map_err(|_| PipelineError::TaskFailed)?;
    if barged {
        return Err(PipelineError::BargedIn);
    }
    if let Some(error) = llm_error {
        return Err(PipelineError::Llm(error));
    }
    let worker_summary = worker_result?;
    Ok(TurnSummary {
        sentences,
        llm_chunks,
        audio_chunks: worker_summary.chunks,
        samples: worker_summary.samples,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use futures_util::stream;
    use ports::tts::{AudioStream, Language, TELEPHONY_SAMPLE_RATE_HZ};
    use ports::TokenChunk;
    use tokio::sync::{mpsc, Mutex, Notify};

    use super::*;

    fn tokens_stream(tokens: &[&'static str]) -> TokenStream {
        let items: Vec<Result<TokenChunk, BrainError>> = tokens
            .iter()
            .map(|text| {
                Ok(TokenChunk {
                    text: (*text).to_owned(),
                })
            })
            .collect();
        Box::pin(stream::iter(items))
    }

    fn hinglish_params() -> VoiceParams {
        VoiceParams::new("shubh_enhi_ads", Language::Hinglish, 1.0)
    }

    type Timeline = Arc<Mutex<Vec<String>>>;

    async fn record(timeline: &Timeline, event: impl Into<String>) {
        timeline.lock().await.push(event.into());
    }

    struct RecordingTts {
        timeline: Timeline,
        dispatches: mpsc::UnboundedSender<(String, VoiceParams)>,
        dispatch_signal: Arc<Notify>,
        chunks_per_sentence: usize,
        failure: Option<ports::tts::Error>,
    }

    impl RecordingTts {
        fn new(timeline: Timeline) -> (Self, mpsc::UnboundedReceiver<(String, VoiceParams)>) {
            let (dispatch_tx, dispatch_rx) = mpsc::unbounded_channel();
            (
                Self {
                    timeline,
                    dispatches: dispatch_tx,
                    dispatch_signal: Arc::new(Notify::new()),
                    chunks_per_sentence: 2,
                    failure: None,
                },
                dispatch_rx,
            )
        }
    }

    #[async_trait]
    impl Tts for RecordingTts {
        async fn stream(&self, req: &Request<'_>) -> ports::tts::Result<AudioStream> {
            req.params.validate()?;
            record(&self.timeline, format!("tts_dispatch:{}", req.text)).await;
            let _ = self
                .dispatches
                .send((req.text.to_owned(), req.params.clone()));
            self.dispatch_signal.notify_one();
            if let Some(error) = &self.failure {
                return Err(error.clone());
            }
            let chunk = AudioChunk::new(vec![3i16; 16], TELEPHONY_SAMPLE_RATE_HZ);
            let count = self.chunks_per_sentence;
            Ok(Box::pin(stream::iter(
                (0..count).map(move |_| Ok(chunk.clone())),
            )))
        }
    }

    #[test]
    fn splitter_handles_hinglish_fixtures_without_false_splits() {
        let fixtures = [
            (
                "नमस्ते, मैं HR से बोल रही हूँ। DevOps role के लिए आपका interview कल शाम 4 बजे fix है।",
                vec![
                    "नमस्ते, मैं HR से बोल रही हूँ।",
                    "DevOps role के लिए आपका interview कल शाम 4 बजे fix है।",
                ],
            ),
            (
                "बेटा, खाना खा लिया? मम्मी पूछ रही थीं कि तुम आज घर कब आओगे।",
                vec!["बेटा, खाना खा लिया?", "मम्मी पूछ रही थीं कि तुम आज घर कब आओगे।"],
            ),
            (
                "भाई, तूने woh movie देखी क्या? मुझे तो climax में नींद आ गई थी।",
                vec!["भाई, तूने woh movie देखी क्या?", "मुझे तो climax में नींद आ गई थी।"],
            ),
            (
                "बधाई हो! आपने ₹50,000 का lottery जीता है। अभी verification के लिए अपना OTP बताइए।",
                vec![
                    "बधाई हो!",
                    "आपने ₹50,000 का lottery जीता है।",
                    "अभी verification के लिए अपना OTP बताइए।",
                ],
            ),
            (
                "सर, आपका parcel आज शाम 7 बजे तक deliver हो जाएगा। OTP delivery time पर share करेंगे।",
                vec![
                    "सर, आपका parcel आज शाम 7 बजे तक deliver हो जाएगा।",
                    "OTP delivery time पर share करेंगे।",
                ],
            ),
        ];
        for (text, expected) in fixtures {
            let mut splitter = SentenceSplitter::new();
            let mut got = splitter.push(text);
            if let Some(tail) = splitter.flush() {
                got.push(tail);
            }
            let expected: Vec<String> = expected.into_iter().map(str::to_owned).collect();
            assert_eq!(got, expected, "fixture: {text}");
        }
    }

    #[test]
    fn splitter_ignores_abbreviations_decimals_and_domain_dots() {
        let cases = [
            ("Dr. Sharma kal 10.30 a.m. par aayenge.", 1),
            ("Mr. and Mrs. Verma 4.5 crore ka deal kar rahe hain.", 1),
            ("Rs. 499.50 ka bill hai. Please pay.", 2),
            ("No. 1 report ready hai.", 1),
            ("No. I won't share OTP.", 2),
            ("Visit www.example.com today. Then call.", 2),
            ("U.S. team ne e.g. 24.12.2025 ko release kiya.", 1),
        ];
        for (text, expected_count) in cases {
            let mut splitter = SentenceSplitter::new();
            let mut got = splitter.push(text);
            if let Some(tail) = splitter.flush() {
                got.push(tail);
            }
            assert_eq!(got.len(), expected_count, "text: {text}, got: {got:?}");
            for sentence in &got {
                assert!(!sentence.is_empty());
            }
        }
    }

    #[test]
    fn splitter_groups_code_mixed_punctuation_and_closings() {
        let mut splitter = SentenceSplitter::new();
        assert_eq!(
            splitter.push("Thik hai?! (sach mein...) Haan."),
            vec![
                "Thik hai?!".to_owned(),
                "(sach mein...)".to_owned(),
                "Haan.".to_owned()
            ]
        );
        assert_eq!(
            splitter.push("She said \"hi.\" Next"),
            vec!["She said \"hi.\"".to_owned()]
        );
        assert_eq!(splitter.pending(), "Next");
        // Word-by-word chunking yields the same sentences.
        let mut splitter = SentenceSplitter::new();
        let mut got = Vec::new();
        for word in ["नमस्ते। ", "कैसे ", "हो? ", "फिर ", "मिलेंगे॥"]
        {
            got.extend(splitter.push(word));
        }
        assert_eq!(
            got,
            vec![
                "नमस्ते।".to_owned(),
                "कैसे हो?".to_owned(),
                "फिर मिलेंगे॥".to_owned()
            ]
        );
    }

    #[test]
    fn splitter_boundary_invariant_and_length_heuristic() {
        for sample in ["Hello", "Hello there", "Dr", "\"hi\"", "3.5", "नमस्ते", "Dr."] {
            assert!(!is_sentence_end(sample), "sample {sample}");
        }
        for sample in [
            "Hello there.",
            "Hello there! ",
            "\"ok?\"",
            "नमस्ते।",
            "wait…",
            "Wait...",
        ] {
            assert!(is_sentence_end(sample), "sample {sample}");
        }
        for sample in ["Hello", "Hello there", "Dr", "\"hi\"", "3.5", "नमस्ते", "Dr."] {
            let mut splitter = SentenceSplitter::new();
            assert!(
                splitter.push(sample).is_empty(),
                "emitted before boundary for {sample}"
            );
            assert!(!splitter.is_empty());
        }

        let mut splitter = SentenceSplitter::with_max_chars(24);
        assert_eq!(splitter.max_chars(), 24);
        let long = "yeh ek bahut lamba sentence hai jismein koi punctuation nahi hai aur yeh chalta rehta hai";
        let first = splitter.push(long);
        assert!(!first.is_empty(), "length heuristic must split run-on");
        for chunk in &first {
            assert!(chunk.chars().count() <= 24, "chunk too long: {chunk}");
            assert!(!chunk.starts_with(' ') && !chunk.ends_with(' '));
        }
        let tail = splitter.flush();
        assert!(tail.is_some());
        let mut reconstructed = first.join(" ");
        if let Some(tail) = tail {
            reconstructed.push(' ');
            reconstructed.push_str(&tail);
        }
        assert_eq!(reconstructed, long);
    }

    #[tokio::test]
    async fn first_tts_dispatch_occurs_before_llm_stream_ends() {
        let timeline: Timeline = Arc::new(Mutex::new(Vec::new()));
        let (tts, mut dispatches) = RecordingTts::new(timeline.clone());
        let dispatch_signal = tts.dispatch_signal.clone();
        let params = hinglish_params();
        let tts: Arc<dyn Tts> = Arc::new(tts);

        let (llm_tx, llm_rx) = mpsc::channel::<Result<TokenChunk, BrainError>>(4);
        let producer_timeline = timeline.clone();
        let producer = tokio::spawn(async move {
            record(&producer_timeline, "llm_token:नमस्ते! ").await;
            let _ = llm_tx
                .send(Ok(TokenChunk {
                    text: "नमस्ते! ".to_owned(),
                }))
                .await;
            // The pipeline must dispatch sentence 1 before we release tokens 2+.
            let saw_dispatch =
                tokio::time::timeout(Duration::from_secs(2), dispatch_signal.notified())
                    .await
                    .is_ok();
            record(
                &producer_timeline,
                if saw_dispatch {
                    "llm_resumed_after_dispatch"
                } else {
                    "llm_dispatch_timeout"
                },
            )
            .await;
            record(&producer_timeline, "llm_token:कैसे हो? ").await;
            let _ = llm_tx
                .send(Ok(TokenChunk {
                    text: "कैसे हो? ".to_owned(),
                }))
                .await;
            record(&producer_timeline, "llm_token:मैं ठीक हूँ।").await;
            let _ = llm_tx
                .send(Ok(TokenChunk {
                    text: "मैं ठीक हूँ।".to_owned(),
                }))
                .await;
            record(&producer_timeline, "llm_end").await;
            drop(llm_tx);
        });

        let tokens: TokenStream = Box::pin(stream::unfold(llm_rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        }));
        let started = start_turn(tokens, SentenceSplitter::new(), tts, params.clone());
        assert!(started.is_ok(), "start_turn failed: {:?}", started.err());
        let mut turn = match started {
            Ok(turn) => turn,
            Err(_) => return,
        };

        let drained = tokio::time::timeout(Duration::from_secs(5), async {
            let mut chunks = 0usize;
            let mut samples = 0usize;
            while let Some(chunk) = turn.audio.recv().await {
                chunks += 1;
                samples += chunk.samples().len();
            }
            (chunks, samples)
        })
        .await;
        let (audio_chunks, samples) = drained.unwrap_or_default();
        let summary = turn.finish().await;
        let _ = producer.await;

        let events = timeline.lock().await.clone();
        let rendered = events.join(" -> ");
        let _ = writeln!(
            std::io::stderr().lock(),
            "pipelining_dispatch_timeline: {rendered}"
        );

        let first_dispatch = events
            .iter()
            .position(|event| event == "tts_dispatch:नमस्ते!");
        let second_token = events.iter().position(|event| event == "llm_token:कैसे हो? ");
        let llm_end = events.iter().position(|event| event == "llm_end");
        assert!(
            matches!((first_dispatch, llm_end), (Some(dispatch), Some(end)) if dispatch < end),
            "first TTS dispatch must precede LLM end: {rendered}"
        );
        if let (Some(dispatch), Some(token), Some(end)) = (first_dispatch, second_token, llm_end) {
            assert!(
                dispatch < token,
                "dispatch must precede token 2: {rendered}"
            );
            assert!(token < end, "token 2 must precede LLM end: {rendered}");
        }
        assert!(
            events
                .iter()
                .any(|event| event == "llm_resumed_after_dispatch"),
            "producer must see dispatch before releasing tokens 2+: {rendered}"
        );
        assert_eq!(
            summary,
            Ok(TurnSummary {
                sentences: 3,
                llm_chunks: 3,
                audio_chunks: 6,
                samples: 96,
            })
        );
        assert_eq!((audio_chunks, samples), (6, 96));

        let mut dispatched = Vec::new();
        while let Ok(item) = dispatches.try_recv() {
            dispatched.push(item);
        }
        assert_eq!(
            dispatched
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<Vec<_>>(),
            vec!["नमस्ते!", "कैसे हो?", "मैं ठीक हूँ।"]
        );
        assert!(dispatched.iter().all(|(_, p)| p == &params));
    }

    #[tokio::test]
    async fn tts_failure_propagates_typed_error_and_closes_audio() {
        let timeline: Timeline = Arc::new(Mutex::new(Vec::new()));
        let (tts, _dispatches) = RecordingTts::new(timeline);
        let mut failing = tts;
        failing.failure = Some(ports::tts::Error::ServerError);
        let tts: Arc<dyn Tts> = Arc::new(failing);

        let started = start_turn(
            tokens_stream(&["Hello."]),
            SentenceSplitter::new(),
            tts,
            hinglish_params(),
        );
        assert!(started.is_ok());
        let mut turn = match started {
            Ok(turn) => turn,
            Err(_) => return,
        };
        let mut received = 0usize;
        while turn.audio.recv().await.is_some() {
            received += 1;
        }
        assert_eq!(received, 0);
        assert_eq!(
            turn.finish().await,
            Err(PipelineError::Tts(ports::tts::Error::ServerError))
        );
    }

    #[tokio::test]
    async fn llm_error_discards_partial_and_keeps_dispatched_sentences() {
        let timeline: Timeline = Arc::new(Mutex::new(Vec::new()));
        let (tts, mut dispatches) = RecordingTts::new(timeline);
        let tts: Arc<dyn Tts> = Arc::new(tts);
        let items: Vec<Result<TokenChunk, BrainError>> = vec![
            Ok(TokenChunk {
                text: "Hello. Unfinished".to_owned(),
            }),
            Err(BrainError::StreamDropped),
        ];
        let tokens: TokenStream = Box::pin(stream::iter(items));
        let started = start_turn(tokens, SentenceSplitter::new(), tts, hinglish_params());
        assert!(started.is_ok());
        let mut turn = match started {
            Ok(turn) => turn,
            Err(_) => return,
        };
        let mut chunks = 0usize;
        while turn.audio.recv().await.is_some() {
            chunks += 1;
        }
        let result = turn.finish().await;
        assert_eq!(result, Err(PipelineError::Llm(BrainError::StreamDropped)));
        // The dispatched sentence still synthesized; the partial tail didn't.
        assert_eq!(chunks, 2);
        let mut texts = Vec::new();
        while let Ok((text, _)) = dispatches.try_recv() {
            texts.push(text);
        }
        assert_eq!(texts, vec!["Hello.".to_owned()]);
    }

    struct StallingTts;

    #[async_trait]
    impl Tts for StallingTts {
        async fn stream(&self, _req: &Request<'_>) -> Result<AudioStream, ports::tts::Error> {
            let items: Vec<Result<AudioChunk, ports::tts::Error>> = (0..3)
                .map(|idx| {
                    Ok(AudioChunk::new(
                        vec![i16::try_from(idx).unwrap_or(0); 160],
                        TELEPHONY_SAMPLE_RATE_HZ,
                    ))
                })
                .collect();
            let pending = stream::pending::<Result<AudioChunk, ports::tts::Error>>();
            Ok(Box::pin(stream::iter(items).chain(pending)))
        }
    }

    #[tokio::test]
    async fn barge_in_cancels_turn_and_flushes_queued_tts_chunks_under_150ms() {
        let tts: Arc<dyn Tts> = Arc::new(StallingTts);
        let started = start_turn(
            tokens_stream(&["Hello."]),
            SentenceSplitter::new(),
            tts,
            hinglish_params(),
        );
        assert!(started.is_ok(), "start_turn failed: {:?}", started.err());
        let mut turn = match started {
            Ok(turn) => turn,
            Err(_) => return,
        };
        let first = tokio::time::timeout(Duration::from_secs(1), turn.audio.recv()).await;
        assert!(matches!(first, Ok(Some(_))));
        tokio::time::sleep(Duration::from_millis(5)).await;

        let barge_at = std::time::Instant::now();
        turn.barge_in();
        let flush = turn.flush_audio();
        let flush_ms = barge_at.elapsed();
        let finished = tokio::time::timeout(Duration::from_secs(1), turn.finish()).await;
        let total_ms = barge_at.elapsed();
        assert!(finished.is_ok(), "finish timed out after barge-in");
        let Ok(result) = finished else {
            return;
        };
        let _ = writeln!(
            std::io::stderr().lock(),
            "barge_in_flush_timing: flushed_chunks={} flushed_samples={} flush_ms={:.2} cancel_ms={:.2}",
            flush.chunks,
            flush.samples,
            flush_ms.as_secs_f64() * 1000.0,
            total_ms.as_secs_f64() * 1000.0
        );

        assert_eq!(
            flush,
            AudioFlush {
                chunks: 2,
                samples: 320
            }
        );
        assert!(
            flush_ms < Duration::from_millis(150),
            "queue flush took {flush_ms:?}"
        );
        assert!(
            total_ms < Duration::from_millis(150),
            "turn cancellation took {total_ms:?}"
        );
        assert!(
            matches!(result, Err(PipelineError::BargedIn)),
            "expected BargedIn, got {result:?}"
        );
    }

    #[tokio::test]
    async fn invalid_params_fail_before_streaming() {
        let timeline: Timeline = Arc::new(Mutex::new(Vec::new()));
        let (tts, _dispatches) = RecordingTts::new(timeline);
        let tts: Arc<dyn Tts> = Arc::new(tts);
        let bad = VoiceParams::new("", Language::Hinglish, 1.0);
        let started = start_turn(
            tokens_stream(&["Hello."]),
            SentenceSplitter::new(),
            tts,
            bad,
        );
        assert!(matches!(
            started,
            Err(PipelineError::Tts(ports::tts::Error::InvalidParams(_)))
        ));
    }
}

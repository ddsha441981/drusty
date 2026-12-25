//! Policy layer: mode registry, call-flow control and decision-engine rules.
//!
//! T-036 adds the alias-only tool-call boundary: the brain can only reference
//! a vault alias, and the action layer resolves it after the ADR-007 policy
//! gate. See [`tools`].

pub mod actions;
pub mod cap;
pub mod digests;
pub mod events;
pub mod flow;
pub mod guard;
pub mod interview;
pub mod messages;
pub mod modes;
pub mod screening;
pub mod tier1;
pub mod tools;

pub use actions::{
    event_name, state_name, ActionResult, ActionStatus, CallAction, ControlChannel, ControlError,
    ControlRegistry, ControlSender, ControlledSession, ACTION_TIMEOUT, CONTROL_CAPACITY,
};
pub use cap::{
    DurationCapConfig, DurationError, DurationGuard, GuardAction, DEFAULT_MAX_CALL_SECS,
    DEFAULT_SPAM_MAX_CALL_SECS, DEFAULT_WRAP_MESSAGE, MAX_CALL_SECS_LIMIT, MAX_WRAP_MESSAGE_CHARS,
    SPAM_MODE_NAME,
};
pub use digests::{
    build_call_digest, build_daily_digest, local_day_window, next_digest_at, DailyDigestInput,
    DayWindow, NotableCall, ScheduleError, DEFAULT_DIGEST_HOUR, DEFAULT_DIGEST_TZ, EVENT_CALL,
    EVENT_DAILY, MAX_CALL_BODY_CHARS, MAX_DAILY_BODY_CHARS,
};
pub use events::{
    build_notification, run_outbox_consumer, CallContext, CallEvent, CallEventKind, EventBus,
    EventError, NotificationDispatcher, Outbox, OutboxEvent, EVENT_CHANNEL_CAPACITY,
    OUTBOX_POLL_INTERVAL,
};
pub use flow::{
    next_toggle_change, ussd_actions, RoutingBranch, ToggleState, ToggleStore, UssdAction,
    UssdError, UssdKind, USSD_CANCEL_ALL, USSD_FORWARD_ALL_PREFIX, USSD_FORWARD_BUSY_PREFIX,
    USSD_FORWARD_NO_ANSWER_PREFIX,
};
pub use guard::{
    render_mode_prompt, render_mode_prompt_with_history, AvailabilityConfig, NightGuardConfig,
    NightGuardError, NightGuardNotification, NightGuardOutcome, AVAILABILITY_HARD_RULE,
    NO_DETAILS_HARD_RULE,
};
pub use interview::{
    hr_config, hr_policy, render_interview_prompt, HrPromptError, IntentVerification,
    PolicyAnswerError, PolicyAnswers, PolicyTopic, DEFAULT_SLOT_OFFER, INTERVIEW_CONTEXT_CARD,
    INTERVIEW_HARD_RULE, INTERVIEW_SYSTEM_PROMPT, MAX_POLICY_ANSWER_CHARS, RESUME_CARD_EMPTY,
    RESUME_CARD_LOCKED,
};
pub use messages::{
    AlarmThreshold, CapturedMessage, MessageConfig, MessageError, MessageOutcome, MessageTaking,
    UrgencyScore, UrgencyScorer, DEFAULT_ALARM_THRESHOLD, DEFAULT_MAX_FIELD_CHARS,
    MAX_FIELD_CHARS_LIMIT, MAX_TURN_CHARS, MAX_URGENCY_RESPONSE_BYTES, URGENCY_SYSTEM_PROMPT,
};
pub use modes::{
    load_configs, next_change, prompt_version, DetailSharing, LanguageMix, ModeConfig, ModeError,
    ModeKind, ModePolicy, ModeRegistry, ModeSnapshot, TransferMode, DEFAULT_CALLER_MEMORY_DEPTH,
    DEFAULT_PERSONA_NAME, MAX_CALLER_MEMORY_DEPTH,
};
pub use screening::{
    Classification, Classifier, ClassifierConfig, ClassifierError, ClassifyResult, ReasonCapture,
    ReasonCategory, ReasonError, ReasonQuestionConfig, CLASSIFIER_SYSTEM_PROMPT,
    DEFAULT_LATENCY_BUDGET_MS, DEFAULT_MIN_CONFIDENCE, DEFAULT_REASON_CATEGORIES,
    DEFAULT_REASON_QUESTION, DEFAULT_SCREENING_MAX_MS, DEFAULT_SCREENING_MIN_MS,
    MAX_REASON_ANSWER_CHARS, MAX_REASON_CATEGORIES, MAX_REASON_QUESTION_CHARS,
    MAX_REASON_RESPONSE_BYTES, MAX_RESPONSE_BYTES, MAX_TRANSCRIPT_CHARS,
};
pub use tier1::{
    active_mode, anonymous_config, anonymous_policy, anonymous_system_prompt, initial_mode,
    normal_config, normal_policy, render_session_prompt, render_state_prompt, RefusalCategory,
    SessionPromptError, ANONYMOUS_CONTEXT_CARD, ANONYMOUS_HARD_RULE, NORMAL_CONTEXT_CARD,
    NORMAL_SYSTEM_PROMPT, TIER1_VOICE,
};
pub use tools::{
    check_policy, tool_schema, ActionEvent, ActionLayer, ActionOutcome, NotifyKind, SchemaError,
    ToolAction, ToolCall, TransferPolicy, TransferRejectReason,
};

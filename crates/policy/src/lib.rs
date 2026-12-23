//! Policy layer: mode registry, call-flow control and decision-engine rules.
//!
//! T-036 adds the alias-only tool-call boundary: the brain can only reference
//! a vault alias, and the action layer resolves it after the ADR-007 policy
//! gate. See [`tools`].

pub mod actions;
pub mod events;
pub mod flow;
pub mod guard;
pub mod modes;
pub mod tools;

pub use actions::{
    event_name, state_name, ActionResult, ActionStatus, CallAction, ControlChannel, ControlError,
    ControlRegistry, ControlSender, ControlledSession, ACTION_TIMEOUT, CONTROL_CAPACITY,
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
    render_mode_prompt, AvailabilityConfig, NightGuardConfig, NightGuardError,
    NightGuardNotification, NightGuardOutcome, AVAILABILITY_HARD_RULE,
};
pub use modes::{
    load_configs, next_change, prompt_version, DetailSharing, LanguageMix, ModeConfig, ModeError,
    ModeKind, ModePolicy, ModeRegistry, ModeSnapshot, TransferMode,
};
pub use tools::{
    check_policy, tool_schema, ActionEvent, ActionLayer, ActionOutcome, NotifyKind, SchemaError,
    ToolAction, ToolCall, TransferPolicy, TransferRejectReason,
};

//! Policy layer: mode registry, call-flow control and decision-engine rules.
//!
//! T-036 adds the alias-only tool-call boundary: the brain can only reference
//! a vault alias, and the action layer resolves it after the ADR-007 policy
//! gate. See [`tools`].

pub mod modes;
pub mod tools;

pub use modes::{
    load_configs, next_change, DetailSharing, LanguageMix, ModeConfig, ModeError, ModeKind,
    ModePolicy, ModeRegistry, ModeSnapshot, TransferMode,
};
pub use tools::{
    check_policy, tool_schema, ActionEvent, ActionLayer, ActionOutcome, NotifyKind, SchemaError,
    ToolAction, ToolCall, TransferPolicy, TransferRejectReason,
};

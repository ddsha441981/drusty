//! Per-call and daily digest payloads plus tenant-timezone scheduler math
//! (T-057; ADR-009).
//!
//! Per-call: pushed right after the summary job stores a summary — the body
//! carries the first summary line and `data` carries the full summary and
//! action items (alias/mode only, never raw numbers). Daily: consolidated
//! push at a tenant-local hour (default 22:00 in the tenant `tz`) with counts
//! by mode/reason and notable calls. Scheduling uses jiff IANA time zones so
//! the fire instant tracks the tenant timezone (DST-free Asia/Kolkata and
//! Asia/Tokyo covered by tests).

use std::collections::BTreeMap;

use jiff::{tz::TimeZone, Timestamp};
use ports::notify::Notification;
use ports::pii_vault::TenantId;
use serde::Serialize;
use thiserror::Error;

/// Default local hour for the daily consolidated digest (22:00 tenant time).
pub const DEFAULT_DIGEST_HOUR: u8 = 22;
/// Default tenant timezone when `tenants.tz` is missing or empty.
pub const DEFAULT_DIGEST_TZ: &str = "Asia/Kolkata";
/// Push `data["event"]` value for the per-call digest.
pub const EVENT_CALL: &str = "call_digest";
/// Push `data["event"]` value for the daily consolidated digest.
pub const EVENT_DAILY: &str = "daily_digest";
/// Maximum characters of the per-call digest notification body.
pub const MAX_CALL_BODY_CHARS: usize = 120;
/// Maximum characters of the daily digest notification body.
pub const MAX_DAILY_BODY_CHARS: usize = 240;

/// Typed timezone/schedule errors; never carries PII.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScheduleError {
    /// IANA timezone name was unknown.
    #[error("invalid timezone")]
    InvalidTimezone,
    /// Digest hour was outside 0..=23.
    #[error("invalid digest hour")]
    InvalidHour,
    /// Calendar arithmetic failed (date overflow).
    #[error("time arithmetic failed")]
    Time,
}

/// Tenant-local calendar day window `[start, end)` for digest aggregation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayWindow {
    /// Local date (`YYYY-MM-DD`).
    pub date: String,
    /// Inclusive start instant (local midnight).
    pub start: Timestamp,
    /// Exclusive end instant (next local midnight).
    pub end: Timestamp,
}

/// Computes the tenant-local calendar day containing `now`.
pub fn local_day_window(now: Timestamp, tz: &str) -> Result<DayWindow, ScheduleError> {
    let zone = TimeZone::get(tz).map_err(|_| ScheduleError::InvalidTimezone)?;
    let today = now.to_zoned_datetime(zone.clone()).date();
    let start = today
        .to_zoned_datetime(zone.clone())
        .map_err(|_| ScheduleError::Time)?;
    let tomorrow = today.tomorrow().map_err(|_| ScheduleError::Time)?;
    let end = tomorrow
        .to_zoned_datetime(zone)
        .map_err(|_| ScheduleError::Time)?;
    Ok(DayWindow {
        date: today.strftime("%Y-%m-%d").to_string(),
        start: start.timestamp(),
        end: end.timestamp(),
    })
}

/// Next instant strictly after `now` at which the tenant-local clock shows
/// `hour:00:00` (today, or tomorrow when today's slot already passed).
pub fn next_digest_at(now: Timestamp, tz: &str, hour: u8) -> Result<Timestamp, ScheduleError> {
    if hour > 23 {
        return Err(ScheduleError::InvalidHour);
    }
    let hour_i8 = i8::try_from(hour).map_err(|_| ScheduleError::InvalidHour)?;
    let zone = TimeZone::get(tz).map_err(|_| ScheduleError::InvalidTimezone)?;
    let today = now.to_zoned_datetime(zone.clone()).date();
    let today_at = today
        .at(hour_i8, 0, 0, 0)
        .to_zoned_datetime(zone.clone())
        .map_err(|_| ScheduleError::Time)?;
    if today_at.timestamp() > now {
        return Ok(today_at.timestamp());
    }
    let tomorrow = today.tomorrow().map_err(|_| ScheduleError::Time)?;
    let next = tomorrow
        .at(hour_i8, 0, 0, 0)
        .to_zoned_datetime(zone)
        .map_err(|_| ScheduleError::Time)?;
    Ok(next.timestamp())
}

/// One urgent call featured in the daily digest (scrubbed fields only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotableCall {
    /// Caller alias token (`CALLER-n`).
    pub alias: String,
    /// Mode config slug.
    pub mode: String,
    /// Urgency label (`low` / `medium` / `high`).
    pub urgency: String,
    /// Stored summary, when the summary job already ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Inputs for the consolidated daily digest payload.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DailyDigestInput {
    /// Tenant-local date (`YYYY-MM-DD`).
    pub date: String,
    /// Total calls started in the local day.
    pub total_calls: u64,
    /// Call counts by mode config slug.
    pub by_mode: BTreeMap<String, u64>,
    /// Call counts by captured reason (only calls with a reason).
    pub by_reason: BTreeMap<String, u64>,
    /// Notable (urgent) calls in the local day.
    pub notable: Vec<NotableCall>,
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// Builds the per-call digest push sent after a summary is stored: the body
/// is the first summary line (capped at [`MAX_CALL_BODY_CHARS`]); `data`
/// carries the full summary, `action_items` JSON and counts; `call_sid` is
/// the same tag as the live call notification so it updates in place.
pub fn build_call_digest(
    tenant_id: TenantId,
    call_sid: &str,
    alias: &str,
    mode: &str,
    summary: &str,
    action_items: &[String],
) -> Notification {
    let mut data = BTreeMap::new();
    data.insert("event".to_owned(), EVENT_CALL.to_owned());
    data.insert("call_sid".to_owned(), call_sid.to_owned());
    data.insert("alias".to_owned(), alias.to_owned());
    data.insert("mode".to_owned(), mode.to_owned());
    data.insert("summary".to_owned(), summary.to_owned());
    data.insert(
        "action_items".to_owned(),
        serde_json::to_string(action_items).unwrap_or_else(|_| "[]".to_owned()),
    );
    data.insert("action_count".to_owned(), action_items.len().to_string());
    Notification {
        tenant_id,
        call_sid: call_sid.to_owned(),
        title: format!("Call digest — {alias}"),
        body: truncate_chars(first_line(summary), MAX_CALL_BODY_CHARS),
        data,
    }
}

fn daily_body(input: &DailyDigestInput) -> String {
    if input.total_calls == 0 {
        return "No calls today".to_owned();
    }
    let plural = if input.total_calls == 1 { "" } else { "s" };
    let mut body = format!("{} call{plural}", input.total_calls);
    if !input.by_mode.is_empty() {
        let modes = input
            .by_mode
            .iter()
            .map(|(mode, count)| format!("{mode} {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(" · ");
        body.push_str(&modes);
    }
    if !input.by_reason.is_empty() {
        let reasons = input
            .by_reason
            .iter()
            .map(|(reason, count)| format!("{reason} {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(" · reasons: ");
        body.push_str(&reasons);
    }
    if !input.notable.is_empty() {
        body.push_str(&format!(" · {} notable", input.notable.len()));
    }
    truncate_chars(&body, MAX_DAILY_BODY_CHARS)
}

/// Builds the consolidated daily digest push: title/body summarize counts by
/// mode and reasons with the notable count; `data` carries JSON-encoded
/// `mode_counts`, `reason_counts` and the `notable` call list. The
/// notification tag is `digest-<date>` (one notification per day).
pub fn build_daily_digest(tenant_id: TenantId, input: &DailyDigestInput) -> Notification {
    let mut data = BTreeMap::new();
    data.insert("event".to_owned(), EVENT_DAILY.to_owned());
    data.insert("date".to_owned(), input.date.clone());
    data.insert("call_count".to_owned(), input.total_calls.to_string());
    data.insert("notable_count".to_owned(), input.notable.len().to_string());
    data.insert(
        "mode_counts".to_owned(),
        serde_json::to_string(&input.by_mode).unwrap_or_else(|_| "{}".to_owned()),
    );
    data.insert(
        "reason_counts".to_owned(),
        serde_json::to_string(&input.by_reason).unwrap_or_else(|_| "{}".to_owned()),
    );
    data.insert(
        "notable".to_owned(),
        serde_json::to_string(&input.notable).unwrap_or_else(|_| "[]".to_owned()),
    );
    Notification {
        tenant_id,
        call_sid: format!("digest-{}", input.date),
        title: format!("Daily digest — {}", input.date),
        body: daily_body(input),
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(text: &str) -> Option<Timestamp> {
        text.parse::<Timestamp>().ok()
    }

    #[test]
    fn next_digest_at_tracks_ist_and_tokyo_local_time() {
        // IST is UTC+5:30 (no DST): 22:00 IST = 16:30 UTC.
        if let (Some(now), Some(morning), Some(day_after)) = (
            ts("2026-12-23T10:00:00Z"),
            ts("2026-12-23T16:30:00Z"),
            ts("2026-12-24T16:30:00Z"),
        ) {
            // 15:30 IST → today 22:00 IST.
            assert_eq!(
                next_digest_at(now, "Asia/Kolkata", DEFAULT_DIGEST_HOUR),
                Ok(morning)
            );
            // 23:30 IST → tomorrow 22:00 IST.
            if let Some(late) = ts("2026-12-23T18:00:00Z") {
                assert_eq!(
                    next_digest_at(late, "Asia/Kolkata", DEFAULT_DIGEST_HOUR),
                    Ok(day_after)
                );
            }
            // Exactly on the boundary → strictly next day (no double fire).
            if let Some(on_time) = ts("2026-12-23T16:30:00Z") {
                assert_eq!(
                    next_digest_at(on_time, "Asia/Kolkata", DEFAULT_DIGEST_HOUR),
                    Ok(day_after)
                );
            }
            // Hour override: 20:00 IST = 14:30 UTC.
            if let Some(expected) = ts("2026-12-23T14:30:00Z") {
                assert_eq!(next_digest_at(now, "Asia/Kolkata", 20), Ok(expected));
            }
        }
        // Asia/Tokyo is UTC+9 (no DST): 22:00 JST = 13:00 UTC.
        if let (Some(before), Some(after), Some(tomorrow)) = (
            ts("2026-12-23T12:59:59Z"),
            ts("2026-12-23T13:00:00Z"),
            ts("2026-12-24T13:00:00Z"),
        ) {
            assert_eq!(
                next_digest_at(before, "Asia/Tokyo", DEFAULT_DIGEST_HOUR),
                Ok(after)
            );
            assert_eq!(
                next_digest_at(after, "Asia/Tokyo", DEFAULT_DIGEST_HOUR),
                Ok(tomorrow)
            );
            if let Some(after_second) = ts("2026-12-23T13:00:01Z") {
                assert_eq!(
                    next_digest_at(after_second, "Asia/Tokyo", DEFAULT_DIGEST_HOUR),
                    Ok(tomorrow)
                );
            }
        }
        assert_eq!(
            next_digest_at(
                ts("2026-12-23T10:00:00Z").unwrap_or(Timestamp::UNIX_EPOCH),
                "UTC",
                24
            ),
            Err(ScheduleError::InvalidHour)
        );
        assert_eq!(
            next_digest_at(
                ts("2026-12-23T10:00:00Z").unwrap_or(Timestamp::UNIX_EPOCH),
                "Mars/Olympus",
                22
            ),
            Err(ScheduleError::InvalidTimezone)
        );
    }

    #[test]
    fn local_day_window_respects_ist_and_tokyo_midnight() {
        // 23:59:59 IST on 2026-12-23 = 18:29:59 UTC.
        if let (Some(now), Some(start), Some(end)) = (
            ts("2026-12-23T18:29:59Z"),
            ts("2026-12-22T18:30:00Z"),
            ts("2026-12-23T18:30:00Z"),
        ) {
            assert_eq!(
                local_day_window(now, "Asia/Kolkata"),
                Ok(DayWindow {
                    date: "2026-12-23".to_owned(),
                    start,
                    end,
                })
            );
            // One second later is 00:00 IST on the next day.
            if let (Some(next), Some(next_end)) =
                (ts("2026-12-23T18:30:00Z"), ts("2026-12-24T18:30:00Z"))
            {
                assert_eq!(
                    local_day_window(next, "Asia/Kolkata"),
                    Ok(DayWindow {
                        date: "2026-12-24".to_owned(),
                        start: end,
                        end: next_end,
                    })
                );
            }
        }
        // 23:59:59 JST on 2026-12-23 = 14:59:59 UTC; midnight = 15:00 UTC.
        if let (Some(now), Some(start), Some(midnight)) = (
            ts("2026-12-23T14:59:59Z"),
            ts("2026-12-22T15:00:00Z"),
            ts("2026-12-23T15:00:00Z"),
        ) {
            assert_eq!(
                local_day_window(now, "Asia/Tokyo"),
                Ok(DayWindow {
                    date: "2026-12-23".to_owned(),
                    start,
                    end: midnight,
                })
            );
            assert_eq!(
                local_day_window(midnight, "Asia/Tokyo").map(|w| w.date),
                Ok("2026-12-24".to_owned())
            );
        }
        assert_eq!(
            local_day_window(
                ts("2026-12-23T10:00:00Z").unwrap_or(Timestamp::UNIX_EPOCH),
                "Nowhere"
            ),
            Err(ScheduleError::InvalidTimezone)
        );
    }

    #[test]
    fn call_digest_payload_shape_and_body_cap() {
        let tenant = TenantId::new(uuid::Uuid::from_u128(1));
        let items = vec!["Call back HR".to_owned(), "Share slot".to_owned()];
        let summary = "HR called about the DevOps role.\nDetails to be shared by caller.";
        let notification =
            build_call_digest(tenant, "CA123", "CALLER-4", "interview", summary, &items);
        assert_eq!(notification.tenant_id, tenant);
        assert_eq!(notification.call_sid, "CA123");
        assert_eq!(notification.title, "Call digest — CALLER-4");
        assert_eq!(notification.body, "HR called about the DevOps role.");
        assert_eq!(
            notification.data.get("event").map(String::as_str),
            Some("call_digest")
        );
        assert_eq!(
            notification.data.get("summary").map(String::as_str),
            Some(summary)
        );
        assert_eq!(
            notification.data.get("action_items").map(String::as_str),
            Some("[\"Call back HR\",\"Share slot\"]")
        );
        assert_eq!(
            notification.data.get("action_count").map(String::as_str),
            Some("2")
        );
        assert_eq!(
            notification.data.get("mode").map(String::as_str),
            Some("interview")
        );
        assert_eq!(
            notification.data.get("alias").map(String::as_str),
            Some("CALLER-4")
        );
        // Oversized first line is capped with an ellipsis.
        let long = "x".repeat(MAX_CALL_BODY_CHARS + 50);
        let capped = build_call_digest(tenant, "CA1", "CALLER-1", "normal", &long, &[]);
        assert_eq!(capped.body.chars().count(), MAX_CALL_BODY_CHARS);
        assert!(capped.body.ends_with('…'));
        assert_eq!(
            capped.data.get("action_items").map(String::as_str),
            Some("[]")
        );
    }

    #[test]
    fn daily_digest_payload_shape() {
        let tenant = TenantId::new(uuid::Uuid::from_u128(1));
        let empty = build_daily_digest(
            tenant,
            &DailyDigestInput {
                date: "2026-12-23".to_owned(),
                ..DailyDigestInput::default()
            },
        );
        assert_eq!(empty.title, "Daily digest — 2026-12-23");
        assert_eq!(empty.body, "No calls today");
        assert_eq!(empty.call_sid, "digest-2026-12-23");
        assert_eq!(empty.data.get("call_count").map(String::as_str), Some("0"));

        let mut by_mode = BTreeMap::new();
        by_mode.insert("normal".to_owned(), 2);
        by_mode.insert("interview".to_owned(), 1);
        let mut by_reason = BTreeMap::new();
        by_reason.insert("job offer".to_owned(), 1);
        let input = DailyDigestInput {
            date: "2026-12-23".to_owned(),
            total_calls: 3,
            by_mode,
            by_reason,
            notable: vec![NotableCall {
                alias: "CALLER-4".to_owned(),
                mode: "interview".to_owned(),
                urgency: "high".to_owned(),
                summary: Some("HR called about the DevOps role.".to_owned()),
            }],
        };
        let notification = build_daily_digest(tenant, &input);
        assert_eq!(notification.tenant_id, tenant);
        assert_eq!(notification.title, "Daily digest — 2026-12-23");
        assert_eq!(
            notification.body,
            "3 calls · interview 1, normal 2 · reasons: job offer 1 · 1 notable"
        );
        assert_eq!(
            notification.data.get("event").map(String::as_str),
            Some("daily_digest")
        );
        assert_eq!(
            notification.data.get("date").map(String::as_str),
            Some("2026-12-23")
        );
        assert_eq!(
            notification.data.get("call_count").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            notification.data.get("notable_count").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            notification.data.get("mode_counts").map(String::as_str),
            Some("{\"interview\":1,\"normal\":2}")
        );
        assert_eq!(
            notification.data.get("reason_counts").map(String::as_str),
            Some("{\"job offer\":1}")
        );
        let notable: serde_json::Value = serde_json::from_str(
            notification
                .data
                .get("notable")
                .map(String::as_str)
                .unwrap_or(""),
        )
        .unwrap_or(serde_json::Value::Null);
        assert_eq!(
            notable,
            serde_json::json!([{
                "alias": "CALLER-4",
                "mode": "interview",
                "urgency": "high",
                "summary": "HR called about the DevOps role.",
            }])
        );
        // Single-call copy uses the singular noun.
        let single = build_daily_digest(
            tenant,
            &DailyDigestInput {
                date: "2026-12-23".to_owned(),
                total_calls: 1,
                ..DailyDigestInput::default()
            },
        );
        assert_eq!(single.body, "1 call");
    }
}

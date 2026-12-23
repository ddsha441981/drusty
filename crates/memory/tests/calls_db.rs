//! Session-end persistence + search e2e (T-054). Skips without `DATABASE_URL`.

use jiff::Timestamp;
use memory::{
    call_transcripts, list_recent, persist_session_end, recent_for_alias, search_transcripts,
    CallEnd, Error, TranscriptEntry, TranscriptRole,
};
use pii_guard::MemoryVault;
use ports::pii_vault::{CallerAlias, Error as VaultError, Label, PiiVault, TenantId};
use sqlx::PgPool;
use uuid::Uuid;

const RAW_NUMBERS: &[&str] = &["9876543210", "87654 32109"];

fn has_ten_digit_run(text: &str) -> bool {
    let mut digits = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
            if digits >= 10 {
                return true;
            }
        } else {
            digits = 0;
        }
    }
    false
}

fn ts(value: &str) -> Option<Timestamp> {
    value.parse::<Timestamp>().ok()
}

async fn cleanup(pool: &PgPool, tenant: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM calls WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
async fn session_end_persists_call_and_scrubbed_transcripts_with_search(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant_uuid)
        .bind("memory-calls-test")
        .execute(&pool)
        .await?;
    let tenant = TenantId::new(tenant_uuid);
    let vault = MemoryVault::new();
    let tokenized = vault.tokenize(tenant, "9876543210", None).await;
    assert!(tokenized.is_ok(), "tokenize failed: {tokenized:?}");

    let call_sid = format!("CA054{}", Uuid::new_v4());
    // Simulate the T-038 consent-note row created at call start.
    let existing_id: Uuid = sqlx::query_scalar(
        "INSERT INTO calls (tenant_id, call_sid, alias, consent_note) \
         VALUES ($1, $2, 'CALLER-1', 'AI recording disclosed in greeting') RETURNING id",
    )
    .bind(tenant_uuid)
    .bind(&call_sid)
    .fetch_one(&pool)
    .await?;

    let started = ts("2026-12-23T10:00:00Z").ok_or("started ts")?;
    let ended = ts("2026-12-23T10:05:30Z").ok_or("ended ts")?;
    let end = CallEnd {
        call_sid: call_sid.clone(),
        alias: "CALLER-1".to_owned(),
        mode: "interview".to_owned(),
        flow: "direct".to_owned(),
        started_at: started,
        ended_at: Some(ended),
        consent_note: "AI recording disclosed in greeting".to_owned(),
        urgency_max: 2,
        transcripts: vec![
            TranscriptEntry {
                role: TranscriptRole::Caller,
                text: "Mera number 9876543210 hai, payment kal karni hai.".to_owned(),
            },
            TranscriptEntry {
                role: TranscriptRole::Assistant,
                text: "Ji, candidate ka number 87654 32109 hai; payment kal discuss karenge."
                    .to_owned(),
            },
        ],
    };
    let record = persist_session_end(&pool, &vault, tenant, &end).await?;
    assert_eq!(record.id, existing_id, "upsert must reuse consent row");
    assert_eq!(record.call_sid, call_sid);
    assert_eq!(record.alias, "CALLER-1");
    assert_eq!(record.mode, "interview");
    assert_eq!(record.flow, "direct");
    assert_eq!(record.urgency_max, 2);
    assert!(record.ended_at.is_some());
    assert!(
        record.started_at.starts_with("2026-12-23"),
        "{}",
        record.started_at
    );

    // Both tables persisted.
    let calls_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM calls WHERE tenant_id = $1 AND call_sid = $2")
            .bind(tenant_uuid)
            .bind(&call_sid)
            .fetch_one(&pool)
            .await?;
    assert_eq!(calls_count, 1);
    let transcripts = call_transcripts(&pool, tenant, record.id).await?;
    assert_eq!(transcripts.len(), 2);
    let mut roles: Vec<&str> = transcripts.iter().map(|row| row.role.as_str()).collect();
    roles.sort_unstable();
    assert_eq!(roles, vec!["assistant", "caller"]);
    assert!(transcripts
        .iter()
        .any(|row| row.role == "caller" && row.text_masked.contains("98xxxx3210")));
    for row in &transcripts {
        assert!(
            !has_ten_digit_run(&row.text_masked),
            "raw run: {}",
            row.text_masked
        );
        for raw in RAW_NUMBERS {
            assert!(
                !row.text_masked.contains(raw),
                "raw number: {}",
                row.text_masked
            );
        }
    }
    assert!(transcripts
        .iter()
        .any(|row| row.text_masked.contains("payment")));

    // List + alias filter + full-text search helpers.
    let listed = list_recent(&pool, tenant, 10).await?;
    assert!(listed.iter().any(|call| call.id == record.id));
    let by_alias = recent_for_alias(&pool, tenant, "CALLER-1", 10).await?;
    assert!(by_alias.iter().any(|call| call.id == record.id));
    let hits = search_transcripts(&pool, tenant, "payment", 10).await?;
    assert_eq!(hits.len(), 2, "both lines mention payment: {hits:?}");
    assert!(hits.iter().all(|hit| hit.call_id == record.id
        && hit.alias == "CALLER-1"
        && hit.call_sid == call_sid
        && !has_ten_digit_run(&hit.text_masked)));

    // Raw-number queries rejected; empty query rejected.
    let raw = search_transcripts(&pool, tenant, "9876543210", 10).await;
    assert!(matches!(raw, Err(Error::RawNumberRejected)));
    let empty = search_transcripts(&pool, tenant, "   ", 10).await;
    assert!(matches!(empty, Err(Error::InvalidSearchQuery)));

    // G8: full dump of this tenant's stored text columns has no raw numbers.
    // `call_sid` is a system identifier (`CA` + random UUID), so its random hex can
    // legitimately contain a 10+ digit run; check it for the literal raw numbers only.
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.call_sid, c.alias || '|' || c.mode || '|' || c.flow || '|' || \
                c.consent_note || '|' || COALESCE(t.text_masked, '') \
         FROM calls c LEFT JOIN transcripts t ON t.call_id = c.id \
         WHERE c.tenant_id = $1",
    )
    .bind(tenant_uuid)
    .fetch_all(&pool)
    .await?;
    assert!(!rows.is_empty());
    for (call_sid, line) in &rows {
        assert!(!has_ten_digit_run(line), "raw run in dump: {line}");
        for raw in RAW_NUMBERS {
            assert!(!line.contains(raw), "raw number in dump: {line}");
            assert!(
                !call_sid.contains(raw),
                "raw number in call_sid: {call_sid}"
            );
        }
    }

    cleanup(&pool, tenant_uuid).await?;
    Ok(())
}

struct RawVault;

#[async_trait::async_trait]
impl PiiVault for RawVault {
    async fn tokenize(
        &self,
        _tenant: TenantId,
        _raw: &str,
        _label: Option<Label>,
    ) -> Result<CallerAlias, VaultError> {
        Err(VaultError::InvalidNumber)
    }

    async fn resolve(&self, _tenant: TenantId, _alias: &CallerAlias) -> Result<String, VaultError> {
        Err(VaultError::UnknownAlias)
    }

    async fn scrub_text(&self, _tenant: TenantId, text: &str) -> Result<String, VaultError> {
        Ok(text.to_owned())
    }
}

#[tokio::test]
async fn raw_number_surviving_scrub_refuses_whole_session_write(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    let tenant_uuid = Uuid::new_v4();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, $2)")
        .bind(tenant_uuid)
        .bind("memory-calls-g8-test")
        .execute(&pool)
        .await?;
    let tenant = TenantId::new(tenant_uuid);
    let call_sid = format!("CA054RAW{}", Uuid::new_v4());
    let started = ts("2026-12-23T10:00:00Z").ok_or("started ts")?;
    let end = CallEnd {
        call_sid: call_sid.clone(),
        alias: "CALLER-1".to_owned(),
        mode: "normal".to_owned(),
        flow: "direct".to_owned(),
        started_at: started,
        ended_at: None,
        consent_note: "AI recording disclosed in greeting".to_owned(),
        urgency_max: 0,
        transcripts: vec![TranscriptEntry {
            role: TranscriptRole::Caller,
            text: "Mera number 9876543210 hai".to_owned(),
        }],
    };
    let result = persist_session_end(&pool, &RawVault, tenant, &end).await;
    assert!(matches!(result, Err(Error::UnscrubbedText)));
    let calls: i64 =
        sqlx::query_scalar("SELECT count(*) FROM calls WHERE tenant_id = $1 AND call_sid = $2")
            .bind(tenant_uuid)
            .bind(&call_sid)
            .fetch_one(&pool)
            .await?;
    assert_eq!(calls, 0, "refused session write must not insert calls");
    cleanup(&pool, tenant_uuid).await?;
    Ok(())
}

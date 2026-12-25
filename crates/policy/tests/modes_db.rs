//! Integration test for mode config registry + seed (T-039): the 8 seeded
//! modes load/validate, a config-only custom row for another tenant is picked
//! up by name with no code change, and a malformed policy row fails loudly
//! without replacing the existing snapshot. Skips without `DATABASE_URL`.

use policy::{
    anonymous_config, hr_config, load_configs, normal_config, DetailSharing, LanguageMix, ModeKind,
    ModePolicy, ModeRegistry, TransferMode,
};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

fn personal_tenant() -> TenantId {
    TenantId::new(Uuid::from_u128(1))
}

fn test_tenant() -> Uuid {
    Uuid::from_u128(0x410)
}

async fn cleanup(pool: &PgPool) {
    let temp = test_tenant().to_string();
    let _ = sqlx::query("DELETE FROM modes WHERE tenant_id = $1::uuid")
        .bind(&temp)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1::uuid")
        .bind(&temp)
        .execute(pool)
        .await;
}

#[tokio::test]
async fn modes_db_registry_seed_custom_and_malformed_policy(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    cleanup(&pool).await;
    let temp = test_tenant().to_string();

    // Seeded personal tenant: all 8 modes load, validate and map to kinds.
    let configs = load_configs(&pool, personal_tenant()).await?;
    assert_eq!(configs.len(), 8);
    let registry = ModeRegistry::from_db(&pool, personal_tenant()).await?;
    let snapshot = registry.current();
    assert_eq!(snapshot.len(), 8);
    assert_eq!(snapshot.names().count(), 8);
    for kind in ModeKind::ALL {
        let cfg = snapshot.get(kind);
        assert!(cfg.is_some(), "missing seeded mode {kind}");
        if let Some(cfg) = cfg {
            assert_eq!(cfg.kind(), Some(kind));
            assert!(cfg.validate().is_ok());
        }
    }
    if let Some(anon) = snapshot.get(ModeKind::Anonymous) {
        assert_eq!(anon.policy.detail_sharing, DetailSharing::None);
        assert!(!anon.policy.schedule_callback);
        assert_eq!(anon.policy.caller_memory_depth, 0);
        let expected = anonymous_config();
        assert!(expected.is_ok());
        if let Ok(expected) = expected {
            assert_eq!(anon.system_prompt, expected.system_prompt);
            assert_eq!(anon.context_card, expected.context_card);
            assert_eq!(anon.voice, expected.voice);
            assert_eq!(anon.policy, expected.policy);
        }
    }
    if let Some(spam) = snapshot.get(ModeKind::Spam) {
        assert_eq!(spam.policy.detail_sharing, DetailSharing::None);
        assert_eq!(spam.policy.transfer, TransferMode::Never);
        assert!(!spam.policy.take_message);
        assert!(spam.system_prompt.contains("PLACEHOLDER"));
    }
    if let Some(interview) = snapshot.get(ModeKind::Interview) {
        assert_eq!(interview.language_mix, LanguageMix::English);
        assert!(interview.system_prompt.contains("resume"));
        assert_eq!(
            interview.policy.detail_sharing,
            DetailSharing::AvailabilityOnly
        );
        let expected = hr_config();
        assert!(expected.is_ok());
        if let Ok(expected) = expected {
            assert_eq!(interview.system_prompt, expected.system_prompt);
            assert_eq!(interview.context_card, expected.context_card);
            assert_eq!(interview.voice, expected.voice);
            assert_eq!(interview.policy, expected.policy);
        }
    }
    for kind in [ModeKind::Girlfriend, ModeKind::Other] {
        if let Some(cfg) = snapshot.get(kind) {
            assert!(
                cfg.system_prompt.contains("PLACEHOLDER"),
                "Tier-3 mode {kind} prompt must be placeholder-marked"
            );
            assert!(cfg.context_card.contains("PLACEHOLDER"));
        }
    }
    // Values round-trip through the strict policy schema.
    if let Some(normal) = snapshot.get(ModeKind::Normal) {
        let expected = normal_config();
        assert!(expected.is_ok());
        if let Ok(expected) = expected {
            assert_eq!(normal.system_prompt, expected.system_prompt);
            assert_eq!(normal.context_card, expected.context_card);
            assert_eq!(normal.voice, expected.voice);
            assert_eq!(normal.policy, expected.policy);
        }
        let policy = ModePolicy {
            detail_sharing: normal.policy.detail_sharing,
            transfer: normal.policy.transfer,
            take_message: normal.policy.take_message,
            schedule_callback: normal.policy.schedule_callback,
            caller_memory_depth: normal.policy.caller_memory_depth,
        };
        assert_eq!(policy, normal.policy);
    }

    // Fresh tenant with no rows: registry is empty, then a config-only row
    // needs no code change to become visible after reload.
    sqlx::query(
        "INSERT INTO tenants (id, tenant_id, name, plan, tz) \
         VALUES ($1::uuid, $1::uuid, 't039-test', 'personal', 'Asia/Kolkata')",
    )
    .bind(&temp)
    .execute(&pool)
    .await?;
    let empty_registry = ModeRegistry::from_db(&pool, TenantId::new(test_tenant())).await?;
    assert!(empty_registry.current().is_empty());
    assert_eq!(empty_registry.current().len(), 0);

    sqlx::query(
        "INSERT INTO modes (tenant_id, name, system_prompt, voice, rate, language_mix, policy, context_card) \
         VALUES ($1::uuid, 'doctor', 'Doctor mode prompt for test.', 'english-formal', 1.1, 'english', \
         '{\"detail_sharing\":\"availability_only\",\"transfer\":\"owner_approval\",\"take_message\":true,\"schedule_callback\":true}'::jsonb, \
         'Test context card.')",
    )
    .bind(&temp)
    .execute(&pool)
    .await?;

    let custom_configs = load_configs(&pool, TenantId::new(test_tenant())).await?;
    assert_eq!(custom_configs.len(), 1);
    let reloaded = empty_registry.reload(custom_configs);
    assert!(reloaded.is_ok());
    let custom_snapshot = empty_registry.current();
    assert_eq!(custom_snapshot.len(), 1);
    let doctor = custom_snapshot.get_by_name("doctor");
    assert!(doctor.is_some());
    if let Some(cfg) = doctor {
        assert_eq!(cfg.kind(), None);
        assert_eq!(cfg.name, "doctor");
        assert_eq!(cfg.language_mix, LanguageMix::English);
        assert_eq!(cfg.policy.detail_sharing, DetailSharing::AvailabilityOnly);
        assert!((cfg.rate - 1.1).abs() < 1e-9);
    }

    // Malformed policy JSON must fail loading (not silently drop a mode) and
    // must leave the previously loaded snapshot unchanged.
    sqlx::query(
        "UPDATE modes SET policy = '{\"detail_sharing\":\"everything\"}'::jsonb \
         WHERE tenant_id = $1::uuid AND name = 'doctor'",
    )
    .bind(&temp)
    .execute(&pool)
    .await?;
    let bad = load_configs(&pool, TenantId::new(test_tenant())).await;
    assert!(matches!(bad, Err(policy::ModeError::InvalidPolicy)));
    assert_eq!(empty_registry.current().len(), 1);
    assert!(empty_registry.current().get_by_name("doctor").is_some());

    cleanup(&pool).await;
    Ok(())
}

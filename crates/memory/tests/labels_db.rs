//! Integration test for alias-based contact label CRUD, deterministic lookup,
//! seed/import stub and raw-number rejection (T-042). Skips without
//! `DATABASE_URL`.

use memory::{ContactLabel, Error, LabelStore};
use ports::pii_vault::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

fn test_tenant() -> TenantId {
    TenantId::new(Uuid::from_u128(0x420))
}

async fn cleanup(pool: &PgPool) {
    let tenant = test_tenant().as_uuid();
    let _ = sqlx::query("DELETE FROM contact_labels WHERE tenant_id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
        .bind(tenant)
        .execute(pool)
        .await;
}

#[tokio::test]
async fn labels_db_crud_lookup_pinned_import_and_raw_rejection(
) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(database_url) = std::env::var("DATABASE_URL") else {
        return Ok(());
    };
    let pool = PgPool::connect(&database_url).await?;
    cleanup(&pool).await;
    let tenant = test_tenant();
    let tenant_uuid = tenant.as_uuid();
    sqlx::query("INSERT INTO tenants (id, tenant_id, name) VALUES ($1, $1, 'labels-test')")
        .bind(tenant_uuid)
        .execute(&pool)
        .await?;
    let store = LabelStore::new(pool.clone());

    assert!(store.list(tenant).await?.is_empty());

    // CRUD: create Family, get, update to HR; upsert semantics.
    let family = ContactLabel::new("CALLER-1", "Family", None)?;
    let saved = store.upsert(tenant, &family).await?;
    assert_eq!(saved, family);
    assert_eq!(store.get(tenant, "CALLER-1").await?, Some(family));
    let hr = ContactLabel::new("CALLER-1", "HR", None)?;
    assert_eq!(store.upsert(tenant, &hr).await?, hr);
    assert_eq!(store.get(tenant, "CALLER-1").await?, Some(hr));
    let lookup_hr = store.lookup(tenant, "CALLER-1").await?;
    assert_eq!(
        lookup_hr,
        Some(memory::LabelLookup {
            alias: "CALLER-1".to_owned(),
            label: "HR".to_owned(),
            pinned_mode: None,
            blocked: false,
            mode: Some("interview".to_owned()),
        })
    );

    // family/friend deterministic lookups.
    let family2 = ContactLabel::new("CALLER-2", "Family", None)?;
    store.upsert(tenant, &family2).await?;
    let lookup_family = store.lookup(tenant, "CALLER-2").await?;
    assert_eq!(
        lookup_family.as_ref().and_then(|l| l.mode.as_deref()),
        Some("family")
    );
    let friend = ContactLabel::new("CALLER-3", "Friend", None)?;
    store.upsert(tenant, &friend).await?;
    let lookup_friend = store.lookup(tenant, "CALLER-3").await?;
    assert_eq!(
        lookup_friend.as_ref().and_then(|l| l.mode.as_deref()),
        Some("friend")
    );

    // pinned_mode overrides label mapping.
    let pinned = ContactLabel::new("CALLER-4", "Family", Some("friend"))?;
    store.upsert(tenant, &pinned).await?;
    let lookup_pinned = store.lookup(tenant, "CALLER-4").await?;
    assert_eq!(
        lookup_pinned,
        Some(memory::LabelLookup {
            alias: "CALLER-4".to_owned(),
            label: "Family".to_owned(),
            pinned_mode: Some("friend".to_owned()),
            blocked: false,
            mode: Some("friend".to_owned()),
        })
    );

    // Unknown label -> label returned, mode None; unknown alias -> None.
    let unknown = ContactLabel::new("CALLER-5", "Bhai", None)?;
    store.upsert(tenant, &unknown).await?;
    let lookup_unknown = store.lookup(tenant, "CALLER-5").await?;
    assert_eq!(
        lookup_unknown
            .as_ref()
            .and_then(|l| l.label.as_str().into()),
        Some("Bhai")
    );
    assert_eq!(
        lookup_unknown.as_ref().and_then(|l| l.mode.as_deref()),
        None
    );
    assert_eq!(store.lookup(tenant, "CALLER-99").await?, None);

    // list returns tenant rows in alias order; delete removes one row.
    let entries = store.list(tenant).await?;
    assert_eq!(entries.len(), 5);
    assert_eq!(
        entries.iter().map(|e| e.alias.as_str()).collect::<Vec<_>>(),
        vec!["CALLER-1", "CALLER-2", "CALLER-3", "CALLER-4", "CALLER-5"]
    );
    assert!(store.delete(tenant, "CALLER-5").await?);
    assert!(!store.delete(tenant, "CALLER-5").await?);
    assert_eq!(store.get(tenant, "CALLER-5").await?, None);

    // Raw numbers rejected at lookup boundary and by validation.
    assert!(matches!(
        store.get(tenant, "9876543210").await,
        Err(Error::InvalidAlias)
    ));
    assert!(matches!(
        store.lookup(tenant, "+919876543210").await,
        Err(Error::InvalidAlias)
    ));
    let raw_label = ContactLabel {
        alias: "CALLER-8".to_owned(),
        label: "call 9876543210".to_owned(),
        pinned_mode: None,
        blocked: false,
    };
    assert!(matches!(
        store.upsert(tenant, &raw_label).await,
        Err(Error::RawNumberRejected)
    ));
    assert_eq!(store.get(tenant, "CALLER-8").await?, None);

    // Import stub validates all entries before writing (atomic) and upserts.
    let good = ContactLabel::new("CALLER-6", "Friend", None)?;
    let bad = ContactLabel {
        alias: "CALLER-7".to_owned(),
        label: "9876543210".to_owned(),
        pinned_mode: None,
        blocked: false,
    };
    assert!(matches!(
        store.import_aliases(tenant, &[good, bad]).await,
        Err(Error::RawNumberRejected)
    ));
    assert_eq!(store.get(tenant, "CALLER-6").await?, None);
    let import_entries = vec![
        ContactLabel::new("CALLER-6", "Family", None)?,
        ContactLabel::new("CALLER-7", "Friend", Some("interview"))?,
    ];
    assert_eq!(store.import_aliases(tenant, &import_entries).await?, 2);
    assert_eq!(store.list(tenant).await?.len(), 6);
    assert_eq!(
        store
            .lookup(tenant, "CALLER-7")
            .await?
            .and_then(|lookup| lookup.mode),
        Some("interview".to_owned())
    );

    // Serialized responses contain aliases/labels only (never raw numbers).
    let serialized = serde_json::to_string(&store.lookup(tenant, "CALLER-4").await?)?;
    assert!(serialized.contains("CALLER-4"));
    assert!(serialized.contains("Family"));
    assert!(!serialized.contains("9876543210"));

    cleanup(&pool).await;
    Ok(())
}

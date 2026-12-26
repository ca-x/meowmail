//! The UI acknowledges durable local flags. Only absolute, idempotent flags are retried;
//! drafts, sends and deletions must never enter this outbox.
use super::{
    MessageRepository, MessageSummary,
    api::{self, FlagUpdate},
};
use crate::{
    AppState,
    accounts::AccountRepository,
    auth::{MutationSession, require_session},
    error::AppError,
    mail::remote::Inbox,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    routing::{get, patch},
};
use futures_util::StreamExt;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait, Value};
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;

pub(super) fn sql<const N: usize>(s: &str, args: [Value; N]) -> Statement {
    Statement::from_sql_and_values(DatabaseBackend::Sqlite, s, args)
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/messages/{id}/local", patch(save))
        .route("/mail-status", get(status))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    account_id: Option<Uuid>,
}

#[derive(serde::Serialize)]
struct Counts {
    unread: i64,
    pending: i64,
}

// The inbox badge counts all unread inbox mail, never just the active search page.
// Pending changes are global so switching accounts cannot hide unsent edits.
async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(scope): Query<Scope>,
) -> Result<Json<Counts>, AppError> {
    let user = require_session(&state, &headers)?.user_id.to_string();
    let row = state
        .db
        .connection()
        .query_one_raw(sql(
            "SELECT COUNT(*) unread, (SELECT COUNT(*) FROM pending_flags f
         JOIN messages m ON f.message_id=m.id WHERE m.user_id=?) pending
         FROM messages WHERE user_id=? AND folder='INBOX' AND is_read=0
         AND (? IS NULL OR account_id=?)",
            [
                user.clone().into(),
                user.into(),
                scope.account_id.map(|v| v.to_string()).into(),
                scope.account_id.map(|v| v.to_string()).into(),
            ],
        ))
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(Counts {
        unread: row.try_get("", "unread")?,
        pending: row.try_get("", "pending")?,
    }))
}

async fn save(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    session: MutationSession,
    Json(update): Json<FlagUpdate>,
) -> Result<Json<MessageSummary>, AppError> {
    let user = session.0.user_id;
    if update.is_read.is_none() && update.is_starred.is_none() {
        return Err(AppError::Validation("missing flags".into()));
    }
    let repo = MessageRepository::new(state.db.clone());
    let tx = state.db.connection().begin().await?;
    let args = [
        update.is_read.into(),
        update.is_starred.into(),
        id.to_string().into(),
        user.to_string().into(),
    ];
    let result = tx
        .execute_raw(sql(
            "UPDATE messages SET is_read=coalesce(?,is_read),is_starred=coalesce(?,is_starred)
         WHERE id=? AND user_id=?",
            args.clone(),
        ))
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    tx.execute_raw(sql(
        "INSERT INTO pending_flags(message_id,is_read,is_starred)
         SELECT m.id,?,? FROM messages m JOIN mail_accounts a ON m.account_id=a.id
         WHERE m.id=? AND m.user_id=? AND m.folder='INBOX' AND m.uid>0 AND a.protocol!='pop3'
         ON CONFLICT(message_id) DO UPDATE SET is_read=coalesce(excluded.is_read,is_read),
             is_starred=coalesce(excluded.is_starred,is_starred),attempted_at=0",
        args,
    ))
    .await?;
    tx.commit().await?;
    Ok(Json(repo.summary(user, id).await?))
}

pub(super) async fn remote_id(
    state: &AppState,
    account: Uuid,
    uid: i64,
) -> Result<String, AppError> {
    let row = state
        .db
        .connection()
        .query_one_raw(sql(
            "SELECT remote_id FROM remote_ids WHERE account_id=? AND uid=?",
            [account.to_string().into(), uid.into()],
        ))
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(row.try_get("", "remote_id")?)
}

// Caller holds the mailbox lock. A concurrent edit can replace the desired values;
// acknowledge only the exact pair that was sent, never the newer edit.
pub(super) async fn replay(state: &AppState, user: Uuid, account: Uuid) -> Result<(), AppError> {
    tokio::time::timeout(Duration::from_secs(90), replay_batch(state, user, account))
        .await
        .map_err(|_| AppError::Mail("flag updates timed out".into()))?
}

async fn replay_batch(state: &AppState, user: Uuid, account: Uuid) -> Result<(), AppError> {
    let db = state.db.connection();
    let rows = db
        .query_all_raw(sql(
            "SELECT f.message_id,f.is_read,f.is_starred FROM pending_flags f
         JOIN messages m ON f.message_id=m.id WHERE m.user_id=? AND m.account_id=?
         ORDER BY f.attempted_at,f.rowid LIMIT 100",
            [user.to_string().into(), account.to_string().into()],
        ))
        .await?;
    if rows.is_empty() {
        return Ok(());
    }
    let accounts = AccountRepository::new(state.db.clone(), state.vault.clone());
    let (mailbox, secrets, proxy) = accounts.get_with_secrets(user, account).await?;
    // Reuse a single login and selected INBOX for this whole batch, including OAuth refresh.
    let mut imap = None;
    let mut other = None;
    if mailbox.protocol.imap() {
        let mut session = crate::mail::connect_imap_session(&mailbox, &secrets, &proxy)
            .await
            .map_err(mail_error)?;
        let selected = session
            .select("INBOX")
            .await
            .map_err(|e| AppError::Mail(e.to_string()))?;
        imap = Some((session, selected.uid_validity.map(i64::from)));
    } else {
        other = Some(
            Inbox::connect(&mailbox, &secrets, &proxy)
                .await
                .map_err(mail_error)?,
        );
    }
    let repo = MessageRepository::new(state.db.clone());
    for row in rows {
        let id: String = row.try_get("", "message_id")?;
        let update = FlagUpdate {
            is_read: row.try_get("", "is_read")?,
            is_starred: row.try_get("", "is_starred")?,
        };
        let message = repo
            .mailbox_message(user, Uuid::parse_str(&id).map_err(AppError::internal)?)
            .await?;
        let result = if message.uid <= 0 {
            Ok(()) // retained local copy from an older mailbox epoch
        } else if let Some((session, epoch)) = &mut imap {
            api::apply_imap_flags(session, *epoch, &message, update).await
        } else if let Some(remote) = &mut other {
            let remote_id = remote_id(state, account, message.uid).await?;
            remote
                .flags(&remote_id, update.is_read, update.is_starred)
                .await
                .map_err(mail_error)
        } else {
            return Err(AppError::Conflict);
        };
        // A stale identifier must not starve later edits. Failed rows go behind fresh work.
        let statement = if result.is_ok() {
            "DELETE FROM pending_flags WHERE message_id=? AND is_read IS ? AND is_starred IS ?"
        } else {
            "UPDATE pending_flags SET attempted_at=unixepoch() WHERE message_id=? AND is_read IS ? AND is_starred IS ?"
        };
        db.execute_raw(sql(
            statement,
            [id.into(), update.is_read.into(), update.is_starred.into()],
        ))
        .await?;
    }
    if let Some((mut session, _)) = imap {
        let _ = session.logout().await;
    }
    Ok(())
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            let work = sql(
                "SELECT id,user_id,auto_sync AND coalesce(last_synced_at,0)<? AS due
                 FROM mail_accounts WHERE auto_sync=1 OR id IN(
                   SELECT m.account_id FROM pending_flags f JOIN messages m ON m.id=f.message_id)",
                [(now - 300).into()],
            );
            let Ok(rows) = state.db.connection().query_all_raw(work).await else {
                continue;
            };
            futures_util::stream::iter(rows)
                .for_each_concurrent(4, |r| {
                    let state = state.clone();
                    async move {
                        let uuid = |column| {
                            r.try_get::<String>("", column)
                                .ok()
                                .and_then(|s| Uuid::parse_str(&s).ok())
                        };
                        let (Some(user), Some(account)) = (uuid("user_id"), uuid("id")) else {
                            return;
                        };
                        let result = if r.try_get::<bool>("", "due").unwrap_or(false) {
                            api::background_sync(state, user, account).await
                        } else {
                            let Some(_lock) = state.mailbox_locks.try_lock(user, account) else {
                                return;
                            };
                            replay(&state, user, account).await
                        };
                        if result.is_err() {
                            tracing::debug!(%account,"mailbox deferred until next sync");
                        }
                    }
                })
                .await;
        }
    });
}

pub(super) async fn cache(
    state: &AppState,
    user: Uuid,
    account: Uuid,
    epoch: i64,
) -> Result<HashMap<i64, (bool, bool)>, AppError> {
    let rows = state
        .db
        .connection()
        .query_all_raw(sql(
            "SELECT uid,is_read,is_starred FROM messages WHERE user_id=? AND account_id=?
         AND folder='INBOX' AND uid_validity=? AND uid>0",
            [
                user.to_string().into(),
                account.to_string().into(),
                epoch.into(),
            ],
        ))
        .await?;
    rows.into_iter()
        .map(|r| {
            Ok((
                r.try_get("", "uid")?,
                (r.try_get("", "is_read")?, r.try_get("", "is_starred")?),
            ))
        })
        .collect()
}
pub(super) async fn receive_flags(
    state: &AppState,
    user: Uuid,
    account: Uuid,
    uid: i64,
    flags: (bool, bool),
) -> Result<(), AppError> {
    state
        .db
        .connection()
        .execute_raw(sql(
            "UPDATE messages SET is_read=?,is_starred=? WHERE user_id=? AND account_id=?
         AND folder='INBOX' AND uid=? AND NOT EXISTS(
             SELECT 1 FROM pending_flags f WHERE f.message_id=messages.id)",
            [
                flags.0.into(),
                flags.1.into(),
                user.to_string().into(),
                account.to_string().into(),
                uid.into(),
            ],
        ))
        .await?;
    Ok(())
}
pub(super) fn mail_error(err: anyhow::Error) -> AppError {
    AppError::Mail(err.to_string())
}

pub(super) async fn pull(
    state: &AppState,
    user: Uuid,
    account: &crate::accounts::MailAccount,
    mut remote: Inbox,
    limit: Option<u32>,
) -> Result<u32, AppError> {
    let db = state.db.connection();
    let items = remote.list(limit).await.map_err(mail_error)?;
    let mut known = HashMap::<String, i64>::new();
    for r in db
        .query_all_raw(sql(
            "SELECT uid,remote_id FROM remote_ids WHERE account_id=?",
            [account.id.to_string().into()],
        ))
        .await?
    {
        known.insert(r.try_get("", "remote_id")?, r.try_get("", "uid")?);
    }
    let cached = cache(state, user, account.id, 1).await?;
    let repo = MessageRepository::new(state.db.clone());
    let mut inserted = 0;
    for item in items {
        let uid = match known.get(&item.key) {
            Some(id) => *id,
            None => {
                let id = db
                    .execute_raw(sql(
                        "INSERT INTO remote_ids(account_id,remote_id) VALUES(?,?)",
                        [account.id.to_string().into(), item.key.clone().into()],
                    ))
                    .await?
                    .last_insert_id() as i64;
                known.insert(item.key.clone(), id);
                id
            }
        };
        if let Some(old) = cached.get(&uid) {
            if let Some(flags) = item.flags
                && flags != *old
            {
                receive_flags(state, user, account.id, uid, flags).await?;
            }
            continue;
        }
        let bytes = remote.body(&item).await.map_err(mail_error)?;
        let Some(mail) =
            crate::mail::parse_message(&bytes, time::OffsetDateTime::now_utc().unix_timestamp())
        else {
            continue;
        };
        let (is_read, is_starred) = item.flags.unwrap_or_default();
        let saved = repo
            .insert_if_new(
                user,
                account,
                super::NewMessage {
                    folder: "INBOX".into(),
                    uid,
                    uid_validity: Some(1),
                    mail,
                    is_read,
                    is_starred,
                },
            )
            .await?;
        if let Some(notification) = saved.notification {
            if !account.auto_sync || account.last_synced_at.is_some() {
                state.notifications.dispatch(notification);
            }
            inserted += 1;
        }
    }
    remote.finish().await.map_err(mail_error)?;
    Ok(inserted)
}

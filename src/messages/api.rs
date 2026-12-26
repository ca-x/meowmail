use std::{collections::HashSet, time::Duration};

use super::offline;
use crate::{accounts::Protocol, mail::remote::Inbox};
use async_imap::types::Flag;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::TryStreamExt;
use sea_orm::ConnectionTrait;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    accounts::AccountRepository,
    ai::{AiRepository, AiService},
    auth::{MutationSession, require_session},
    cleanup::{CleanupRepository, RuleOutcome},
    contacts::ContactRepository,
    error::AppError,
    mail::{connect_imap_session, delete_imap_uid_set, parse_message},
    preferences::{MailPreferences, PreferencesRepository},
    users::UserRepository,
};

use super::repository::{
    MailboxMessage, MessageDetail, MessageFilter, MessageRepository, MessageSummary, NewMessage,
};
use super::{AutomaticMessageKind, ComposeInput, ThreadingHeaders, send_outgoing};

const MAILBOX_MUTATION_TIMEOUT: Duration = Duration::from_secs(90);
const MAILBOX_SYNC_TIMEOUT: Duration = Duration::from_secs(15 * 60);

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(offline::routes())
        .route("/accounts/{id}/sync", post(sync_account))
        .route("/messages", get(list_messages))
        .route(
            "/messages/{id}",
            get(get_message)
                .patch(update_message)
                .delete(delete_message),
        )
        .route("/messages/{id}/refresh", post(refresh_message))
        .route("/messages/{id}/thread", get(get_thread))
        .route(
            "/messages/{message_id}/attachments/{attachment_id}",
            get(get_attachment),
        )
        .route("/messages/send", post(send_message))
}

async fn get_thread(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Vec<MessageDetail>>, AppError> {
    let session = require_session(&state, &headers)?;
    Ok(Json(
        MessageRepository::new(state.db)
            .thread(session.user_id, id)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    account_id: Option<Uuid>,
    folder: Option<String>,
    #[serde(default)]
    unread: bool,
    #[serde(default)]
    starred: bool,
    #[serde(default)]
    has_attachment: bool,
    q: Option<String>,
    before: Option<Uuid>,
    limit: Option<u64>,
}

async fn list_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<MessageSummary>>, AppError> {
    let session = require_session(&state, &headers)?;
    let folder = query.folder.unwrap_or_else(|| "INBOX".into());
    if folder.is_empty() || folder.len() > 160 {
        return Err(AppError::Validation("folder is invalid".into()));
    }
    let search = query
        .q
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if search.as_ref().is_some_and(|value| value.len() > 200) {
        return Err(AppError::Validation("search query is too long".into()));
    }
    Ok(Json(
        MessageRepository::new(state.db)
            .list_before(
                session.user_id,
                MessageFilter {
                    account_id: query.account_id,
                    folder,
                    unread: query.unread,
                    starred: query.starred,
                    has_attachment: query.has_attachment,
                    query: search,
                    limit: query.limit.unwrap_or(80),
                },
                query.before,
            )
            .await?,
    ))
}

async fn get_message(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<MessageDetail>, AppError> {
    let session = require_session(&state, &headers)?;
    Ok(Json(
        MessageRepository::new(state.db)
            .get(session.user_id, id)
            .await?,
    ))
}

async fn refresh_message(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
) -> Result<Json<MessageDetail>, AppError> {
    tokio::time::timeout(
        MAILBOX_MUTATION_TIMEOUT,
        refresh_message_inner(state, mutation.0.user_id, id),
    )
    .await
    .map_err(|_| AppError::Mail("IMAP message refresh timed out".into()))?
}

async fn refresh_message_inner(
    state: AppState,
    user_id: Uuid,
    id: Uuid,
) -> Result<Json<MessageDetail>, AppError> {
    let repository = MessageRepository::new(state.db.clone());
    let message = repository.mailbox_message(user_id, id).await?;
    if message.uid <= 0 {
        return Err(AppError::Conflict);
    }
    let account_id = message.account_id()?;
    let _mailbox_guard = state
        .mailbox_locks
        .try_lock(user_id, account_id)
        .ok_or(AppError::Conflict)?;
    let accounts = AccountRepository::new(state.db.clone(), state.vault.clone());
    let (account, secrets, proxy) = accounts.get_with_secrets(user_id, account_id).await?;
    let mut session = connect_imap_session(&account, &secrets, &proxy)
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let mailbox = session
        .select(&message.folder)
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let uid = message.uid.to_string();
    let fetched = session
        .uid_fetch(&uid, "UID FLAGS BODY.PEEK[]")
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?
        .try_collect::<Vec<_>>()
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let fetch = fetched
        .iter()
        .find(|fetch| {
            fetch
                .uid
                .is_some_and(|value| i64::from(value) == message.uid)
        })
        .ok_or(AppError::NotFound)?;
    let raw = fetch.body().ok_or(AppError::NotFound)?;
    let parsed = parse_message(raw, OffsetDateTime::now_utc().unix_timestamp())
        .ok_or_else(|| AppError::Mail("failed to parse refreshed message".into()))?;
    validate_refresh_identity(
        message.uid_validity,
        mailbox.uid_validity.map(i64::from),
        message.message_id.as_deref(),
        parsed.message_id.as_deref(),
    )?;
    let flags = fetch.flags().collect::<Vec<_>>();
    repository
        .insert_if_new(
            user_id,
            &account,
            NewMessage {
                folder: message.folder,
                uid: message.uid,
                uid_validity: mailbox.uid_validity.map(i64::from),
                mail: parsed,
                is_read: flags.contains(&Flag::Seen),
                is_starred: flags.contains(&Flag::Flagged),
            },
        )
        .await?;
    let _ = session.logout().await;
    Ok(Json(repository.get(user_id, id).await?))
}

#[derive(Deserialize)]
struct AttachmentQuery {
    #[serde(default)]
    download: bool,
}

async fn get_attachment(
    State(state): State<AppState>,
    Path((message_id, attachment_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<AttachmentQuery>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let session = require_session(&state, &headers)?;
    let attachment = MessageRepository::new(state.db)
        .get_attachment(session.user_id, message_id, attachment_id)
        .await?;
    let content_type = HeaderValue::from_str(&attachment.content_type)
        .map_err(|error| AppError::internal(anyhow::Error::new(error)))?;
    let disposition = format!(
        "{}; filename=\"{}\"; filename*=UTF-8''{}",
        if query.download {
            "attachment"
        } else {
            "inline"
        },
        ascii_attachment_filename(&attachment.filename),
        percent_encode_filename(&attachment.filename),
    );
    let disposition = HeaderValue::from_str(&disposition)
        .map_err(|error| AppError::internal(anyhow::Error::new(error)))?;
    let content_length = HeaderValue::from_str(&attachment.content.len().to_string())
        .map_err(|error| AppError::internal(anyhow::Error::new(error)))?;
    let mut response = Body::from(attachment.content).into_response();
    let response_headers = response.headers_mut();
    response_headers.insert(header::CONTENT_TYPE, content_type);
    response_headers.insert(header::CONTENT_DISPOSITION, disposition);
    response_headers.insert(header::CONTENT_LENGTH, content_length);
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(response)
}

fn percent_encode_filename(filename: &str) -> String {
    let mut encoded = String::with_capacity(filename.len());
    for byte in filename.as_bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            )
        {
            encoded.push(char::from(*byte));
        } else {
            use std::fmt::Write;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn ascii_attachment_filename(filename: &str) -> String {
    let value = filename
        .chars()
        .take(120)
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, ' ' | '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if value.trim_matches([' ', '.']).is_empty() {
        "attachment".into()
    } else {
        value
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FlagUpdate {
    pub(super) is_read: Option<bool>,
    pub(super) is_starred: Option<bool>,
}

async fn update_message(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
    Json(update): Json<FlagUpdate>,
) -> Result<Json<MessageSummary>, AppError> {
    if update.is_read.is_none() && update.is_starred.is_none() {
        return Err(AppError::Validation(
            "no message change was supplied".into(),
        ));
    }
    Ok(Json(
        update_message_with(
            state,
            mutation.0.user_id,
            id,
            update,
            update_message_on_server,
        )
        .await?,
    ))
}

async fn update_message_with<F, Fut>(
    state: AppState,
    user_id: Uuid,
    id: Uuid,
    update: FlagUpdate,
    update_remote: F,
) -> Result<MessageSummary, AppError>
where
    F: FnOnce(AppState, Uuid, MailboxMessage, FlagUpdate) -> Fut,
    Fut: std::future::Future<Output = Result<(), AppError>>,
{
    let repository = MessageRepository::new(state.db.clone());
    let message = repository.mailbox_message(user_id, id).await?;
    let _mailbox_guard = state
        .mailbox_locks
        .try_lock(user_id, message.account_id()?)
        .ok_or(AppError::Conflict)?;
    let message = repository.mailbox_message(user_id, id).await?;
    // Sent messages and retained copies no longer present on the server are local.
    if !message.folder.eq_ignore_ascii_case("Sent") {
        tokio::time::timeout(
            MAILBOX_MUTATION_TIMEOUT,
            update_remote(state, user_id, message, update),
        )
        .await
        .map_err(|_| AppError::Mail("IMAP flag update timed out".into()))??;
    }
    repository
        .update_flags(user_id, id, update.is_read, update.is_starred)
        .await
}

pub(super) async fn update_message_on_server(
    state: AppState,
    user_id: Uuid,
    message: MailboxMessage,
    update: FlagUpdate,
) -> Result<(), AppError> {
    let accounts = AccountRepository::new(state.db.clone(), state.vault.clone());
    let (account, secrets, proxy) = accounts
        .get_with_secrets(user_id, message.account_id()?)
        .await?;
    if account.protocol == Protocol::Pop3 || message.uid <= 0 {
        return Ok(());
    }
    if !account.protocol.imap() {
        let id = offline::remote_id(&state, account.id, message.uid).await?;
        return Inbox::connect(&account, &secrets, &proxy)
            .await
            .map_err(offline::mail_error)?
            .flags(&id, update.is_read, update.is_starred)
            .await
            .map_err(offline::mail_error);
    }
    let mut session = connect_imap_session(&account, &secrets, &proxy)
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let mailbox = session
        .select(&message.folder)
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let result = apply_imap_flags(
        &mut session,
        mailbox.uid_validity.map(i64::from),
        &message,
        update,
    )
    .await;
    let _ = session.logout().await;
    result
}

pub(super) async fn apply_imap_flags(
    session: &mut async_imap::Session<crate::mail::BoxStream>,
    selected_validity: Option<i64>,
    message: &MailboxMessage,
    update: FlagUpdate,
) -> Result<(), AppError> {
    // A known old mailbox epoch is a retained local copy. Never touch a UID
    // that might have been reused for a different message in the new epoch.
    if flag_update_is_local(message.uid_validity, selected_validity) {
        return Ok(());
    }
    if message.uid_validity.is_none() {
        let fetched = session
            .uid_fetch(message.uid.to_string(), "UID BODY.PEEK[]")
            .await
            .map_err(|error| AppError::Mail(error.to_string()))?
            .try_collect::<Vec<_>>()
            .await
            .map_err(|error| AppError::Mail(error.to_string()))?;
        let fetch = fetched
            .iter()
            .find(|fetch| fetch.uid.is_some_and(|uid| i64::from(uid) == message.uid));
        let Some(fetch) = fetch else {
            return Ok(());
        };
        let parsed = fetch
            .body()
            .and_then(|raw| parse_message(raw, OffsetDateTime::now_utc().unix_timestamp()));
        validate_refresh_identity(
            None,
            selected_validity,
            message.message_id.as_deref(),
            parsed.as_ref().and_then(|mail| mail.message_id.as_deref()),
        )?;
    } else {
        validate_uid_validity(message.uid_validity, selected_validity)?;
    }
    crate::mail::update_imap_flags(
        session,
        &message.uid.to_string(),
        update.is_read,
        update.is_starred,
    )
    .await
    .map_err(|error| AppError::Mail(error.to_string()))?;
    Ok(())
}

async fn delete_message(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
) -> Result<axum::http::StatusCode, AppError> {
    let message = MessageRepository::new(state.db.clone())
        .mailbox_message(mutation.0.user_id, id)
        .await?;
    if message.folder.eq_ignore_ascii_case("Sent") {
        MessageRepository::new(state.db)
            .delete_local(mutation.0.user_id, id)
            .await?;
    } else {
        delete_message_with(state, mutation.0.user_id, id, delete_message_from_server).await?;
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

async fn delete_message_from_server(
    state: AppState,
    user_id: Uuid,
    id: Uuid,
) -> Result<(), AppError> {
    let message = MessageRepository::new(state.db.clone())
        .mailbox_message(user_id, id)
        .await?;
    if message.uid <= 0 {
        return Err(AppError::Conflict);
    }
    let accounts = AccountRepository::new(state.db.clone(), state.vault.clone());
    let (account, secrets, proxy) = accounts
        .get_with_secrets(user_id, message.account_id()?)
        .await?;
    let mut session = connect_imap_session(&account, &secrets, &proxy)
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let mailbox = session
        .select(&message.folder)
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    validate_uid_validity(message.uid_validity, mailbox.uid_validity.map(i64::from))?;

    let uid = message.uid.to_string();
    let fetched = session
        .uid_fetch(&uid, "UID")
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?
        .try_collect::<Vec<_>>()
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let exists = fetched.iter().any(|fetch| {
        fetch
            .uid
            .is_some_and(|value| i64::from(value) == message.uid)
    });
    if exists {
        delete_imap_uid_set(&mut session, &uid)
            .await
            .map_err(|error| AppError::Mail(error.to_string()))?;
    }
    let _ = session.logout().await;
    Ok(())
}

async fn delete_message_with<F, Fut>(
    state: AppState,
    user_id: Uuid,
    id: Uuid,
    delete_remote: F,
) -> Result<(), AppError>
where
    F: FnOnce(AppState, Uuid, Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<(), AppError>>,
{
    let account_id = MessageRepository::new(state.db.clone())
        .mailbox_message(user_id, id)
        .await?
        .account_id()?;
    let _mailbox_guard = state
        .mailbox_locks
        .try_lock(user_id, account_id)
        .ok_or(AppError::Conflict)?;
    tokio::time::timeout(
        MAILBOX_MUTATION_TIMEOUT,
        delete_remote(state.clone(), user_id, id),
    )
    .await
    .map_err(|_| AppError::Mail("IMAP delete operation timed out".into()))??;
    MessageRepository::new(state.db)
        .delete_local(user_id, id)
        .await
}

fn flag_update_is_local(cached: Option<i64>, selected: Option<i64>) -> bool {
    matches!((cached, selected), (Some(cached), Some(selected)) if cached != selected)
}

fn validate_uid_validity(cached: Option<i64>, selected: Option<i64>) -> Result<(), AppError> {
    match (cached, selected) {
        (Some(cached), Some(selected)) if cached == selected => Ok(()),
        _ => Err(AppError::Conflict),
    }
}

fn validate_refresh_identity(
    cached_uid_validity: Option<i64>,
    selected_uid_validity: Option<i64>,
    cached_message_id: Option<&str>,
    fetched_message_id: Option<&str>,
) -> Result<(), AppError> {
    if cached_uid_validity.is_some() {
        return validate_uid_validity(cached_uid_validity, selected_uid_validity);
    }
    if selected_uid_validity.is_some()
        && cached_message_id.is_some()
        && cached_message_id == fetched_message_id
    {
        Ok(())
    } else {
        Err(AppError::Conflict)
    }
}

async fn sync_account(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
) -> Result<Json<SyncResponse>, AppError> {
    tokio::time::timeout(
        MAILBOX_SYNC_TIMEOUT,
        sync_account_inner(state, id, mutation.0.user_id),
    )
    .await
    .map_err(|_| AppError::Mail("IMAP sync operation timed out".into()))?
}

pub(super) async fn background_sync(
    state: AppState,
    user: Uuid,
    account: Uuid,
) -> Result<(), AppError> {
    let _ = tokio::time::timeout(
        MAILBOX_SYNC_TIMEOUT,
        sync_account_inner(state, account, user),
    )
    .await
    .map_err(|_| AppError::Mail("sync timed out".into()))??;
    Ok(())
}
async fn sync_account_inner(
    state: AppState,
    id: Uuid,
    user_id: Uuid,
) -> Result<Json<SyncResponse>, AppError> {
    let _mailbox_guard = state
        .mailbox_locks
        .try_lock(user_id, id)
        .ok_or(AppError::Conflict)?;
    let accounts = AccountRepository::new(state.db.clone(), state.vault.clone());
    // A stale remote flag must not prevent pulling the rest of an inbox.
    if offline::replay(&state, user_id, id).await.is_err() {
        tracing::debug!(%id, "pending changes retained for retry");
    }
    let (account, secrets, proxy) = accounts.get_with_secrets(user_id, id).await?;
    let cleanup = CleanupRepository::new(state.db.clone());
    let settings = cleanup.settings(user_id).await?;
    let limit = if account.auto_sync {
        None
    } else {
        settings.sync_fetch_limit
    };
    if !account.protocol.imap() {
        let remote = Inbox::connect(&account, &secrets, &proxy)
            .await
            .map_err(offline::mail_error)?;
        let inserted = offline::pull(&state, user_id, &account, remote, limit).await?;
        let synced_at = OffsetDateTime::now_utc().unix_timestamp();
        accounts.mark_synced(user_id, id, synced_at).await?;
        return Ok(Json(SyncResponse {
            inserted,
            removed: 0,
            automatic_failures: 0,
            synced_at,
        }));
    }
    let mut session = connect_imap_session(&account, &secrets, &proxy)
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let mailbox = session
        .select("INBOX")
        .await
        .map_err(|error| AppError::Mail(error.to_string()))?;
    let epoch = mailbox
        .uid_validity
        .map(i64::from)
        .ok_or(AppError::Conflict)?;
    // Detach old epochs before assigning a reused UID. Never overwrite an offline copy.
    state
        .db
        .connection()
        .execute_raw(offline::sql(
            "UPDATE messages SET uid=-rowid WHERE user_id=? AND account_id=?
         AND folder='INBOX' AND uid>0 AND uid_validity IS NOT NULL AND uid_validity!=?",
            [
                user_id.to_string().into(),
                id.to_string().into(),
                epoch.into(),
            ],
        ))
        .await?;
    let preferences = PreferencesRepository::new(state.db.clone())
        .mail(user_id)
        .await?;
    let rules = cleanup.enabled_for_account(user_id, account.id).await?;
    let server_uids = if account.auto_sync || settings.keep_local_after_server_delete {
        None
    } else {
        Some(
            session
                .uid_search("ALL")
                .await
                .map_err(|error| AppError::Mail(error.to_string()))?,
        )
    };
    let mut inserted = 0_u32;
    let mut removed = 0_u64;
    let mut server_delete_uids = Vec::new();
    let mut automatic_failures = 0_u32;
    if mailbox.exists > 0 {
        let start = sync_sequence_start(mailbox.exists, limit);
        let sequence = format!("{start}:{}", mailbox.exists);
        let repository = MessageRepository::new(state.db.clone());
        let cached = offline::cache(&state, user_id, id, epoch).await?;
        let mut missing = Vec::new();
        {
            let mut metadata = session
                .fetch(sequence, "(UID FLAGS)")
                .await
                .map_err(|e| AppError::Mail(e.to_string()))?;
            while let Some(item) = metadata
                .try_next()
                .await
                .map_err(|e| AppError::Mail(e.to_string()))?
            {
                let Some(uid) = item.uid.map(i64::from) else {
                    continue;
                };
                if let Some(old) = cached.get(&uid) {
                    let flags = item.flags().collect::<Vec<_>>();
                    let current = (flags.contains(&Flag::Seen), flags.contains(&Flag::Flagged));
                    if *old != current {
                        offline::receive_flags(&state, user_id, id, uid, current).await?;
                    }
                } else {
                    missing.push(uid);
                }
            }
        }
        // Bounded UID sets avoid long IMAP commands and never download unchanged attachments.
        for batch in missing.rchunks(200) {
            let mut automatic_actions = Vec::new();
            let uids = batch
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let mut fetches = session
                .uid_fetch(uids, "(UID FLAGS BODY.PEEK[])")
                .await
                .map_err(|error| AppError::Mail(error.to_string()))?;
            while let Some(fetch) = fetches
                .try_next()
                .await
                .map_err(|error| AppError::Mail(error.to_string()))?
            {
                let Some(uid) = fetch.uid else { continue };
                let Some(raw) = fetch.body() else { continue };
                let Some(parsed) = parse_message(raw, OffsetDateTime::now_utc().unix_timestamp())
                else {
                    continue;
                };
                // Full-history backfill is not a new delivery. Never send historical replies.
                let backfill = account.auto_sync
                    && account
                        .last_synced_at
                        .is_none_or(|last| parsed.received_at <= last);
                let outcome = CleanupRepository::match_new_mail(
                    if backfill { &[] } else { &rules },
                    &parsed,
                    OffsetDateTime::now_utc().unix_timestamp(),
                );
                if outcome.delete_local || outcome.delete_server {
                    if outcome.delete_server {
                        server_delete_uids.push(i64::from(uid));
                    }
                    continue;
                }
                let flags = fetch.flags().collect::<Vec<_>>();
                let parsed_for_actions = (!backfill
                    && (preferences.auto_forward_enabled
                        || preferences
                            .is_auto_reply_active_at(OffsetDateTime::now_utc().unix_timestamp())
                        || !outcome.forwards.is_empty()
                        || !outcome.auto_replies.is_empty()))
                .then(|| parsed.clone());
                let result = repository
                    .insert_if_new(
                        user_id,
                        &account,
                        NewMessage {
                            folder: "INBOX".into(),
                            uid: i64::from(uid),
                            uid_validity: mailbox.uid_validity.map(i64::from),
                            mail: parsed,
                            is_read: outcome
                                .is_read
                                .unwrap_or_else(|| flags.contains(&Flag::Seen)),
                            is_starred: outcome
                                .is_starred
                                .unwrap_or_else(|| flags.contains(&Flag::Flagged)),
                        },
                    )
                    .await?;
                if let Some(event) = result.notification {
                    inserted += 1;
                    if !backfill {
                        state.notifications.dispatch(event);
                    }
                }
                if result.created
                    && let Some(parsed_for_actions) = parsed_for_actions
                {
                    automatic_actions.push((parsed_for_actions, outcome));
                }
            }
            drop(fetches);
            for (mail, outcome) in automatic_actions {
                automatic_failures += run_automatic_actions(
                    &state,
                    user_id,
                    account.id,
                    &account.email,
                    &preferences,
                    &mail,
                    outcome,
                )
                .await;
            }
        }
    }
    automatic_failures += run_auto_label_actions(&state, user_id, account.id).await;
    let cached_cleanup = cleanup
        .apply_cached_rules(
            user_id,
            account.id,
            mailbox.uid_validity.map(i64::from),
            if account.auto_sync { &[] } else { &rules },
            OffsetDateTime::now_utc().unix_timestamp(),
        )
        .await?;
    server_delete_uids.extend(cached_cleanup.server_uids.iter().copied());
    server_delete_uids.sort_unstable();
    server_delete_uids.dedup();
    if !server_delete_uids.is_empty() {
        let uid_set = server_delete_uids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        delete_imap_uid_set(&mut session, &uid_set)
            .await
            .map_err(|error| AppError::Mail(error.to_string()))?;
        removed += cleanup
            .delete_cached_after_server_success(user_id, &cached_cleanup.server_message_ids)
            .await?;
    }
    if let Some(server_uids) = server_uids.as_ref() {
        removed += cleanup
            .reconcile_server_uids(user_id, account.id, server_uids)
            .await?;
    }
    let _ = session.logout().await;
    let synced_at = OffsetDateTime::now_utc().unix_timestamp();
    accounts.mark_synced(user_id, id, synced_at).await?;
    Ok(Json(SyncResponse {
        inserted,
        removed,
        automatic_failures,
        synced_at,
    }))
}

async fn run_auto_label_actions(state: &AppState, user_id: Uuid, account_id: Uuid) -> u32 {
    let Ok(user) = UserRepository::new(state.db.clone()).get(user_id).await else {
        return 1;
    };
    if !user.ai_enabled {
        return 0;
    }
    let repository = AiRepository::new(state.db.clone(), state.vault.clone());
    let Ok(rules) = repository
        .enabled_auto_label_rules_for_account(user_id, account_id)
        .await
    else {
        return 1;
    };
    if rules.is_empty() {
        return 0;
    }
    let Ok(messages) = MessageRepository::new(state.db.clone())
        .list(
            user_id,
            MessageFilter {
                account_id: Some(account_id),
                folder: "INBOX".into(),
                unread: false,
                starred: false,
                has_attachment: false,
                query: None,
                limit: 40,
            },
        )
        .await
    else {
        return 1;
    };
    let service = AiService::new(repository.clone());
    let mut failures = 0_u32;
    for summary in messages.into_iter().take(20) {
        let Ok(detail) = MessageRepository::new(state.db.clone())
            .get(user_id, summary.id)
            .await
        else {
            failures += 1;
            continue;
        };
        for rule in &rules {
            let Ok(labels) = repository.labels_by_ids(user_id, &rule.label_ids).await else {
                failures += 1;
                continue;
            };
            match service
                .classify_message(
                    user_id,
                    rule.provider_id,
                    &detail,
                    &labels,
                    &rule.instructions,
                )
                .await
            {
                Ok(label_ids) => {
                    if let Err(error) = repository
                        .apply_labels(user_id, detail.summary.id, &label_ids)
                        .await
                    {
                        tracing::warn!(error = ?error, "auto-label apply failed");
                        failures += 1;
                    }
                }
                Err(error) => {
                    tracing::warn!(error = ?error, "auto-label classification failed");
                    failures += 1;
                }
            }
        }
    }
    failures
}

fn sync_sequence_start(exists: u32, limit: Option<u32>) -> u32 {
    match limit {
        None => 1,
        Some(limit) => exists.saturating_sub(limit.saturating_sub(1)).max(1),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncResponse {
    inserted: u32,
    removed: u64,
    automatic_failures: u32,
    synced_at: i64,
}

async fn run_automatic_actions(
    state: &AppState,
    user_id: Uuid,
    account_id: Uuid,
    account_email: &str,
    preferences: &MailPreferences,
    mail: &crate::mail::ParsedMail,
    mut outcome: RuleOutcome,
) -> u32 {
    if !mail.auto_forward_allowed {
        outcome.forwards.clear();
    }
    if preferences.auto_forward_enabled
        && mail.auto_forward_allowed
        && let Some(address) = preferences.auto_forward_address.clone()
    {
        outcome.forwards.push(address);
    }
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let contact_allowed = if preferences.auto_reply_contacts_only {
        ContactRepository::new(state.db.clone())
            .contains_email(user_id, &mail.sender_email)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(error = %error, "auto-reply contact lookup failed");
                false
            })
    } else {
        true
    };
    if preferences.is_auto_reply_active_at(now)
        && preferences.applies_to_auto_reply_account(account_id)
        && mail.auto_response_allowed
        && contact_allowed
        && !mail.sender_email.eq_ignore_ascii_case(account_email)
    {
        outcome
            .auto_replies
            .push(preferences.auto_reply_text.clone());
    }
    let mut failures = 0_u32;
    let mut forwards = HashSet::new();
    for address in outcome.forwards {
        let address = address.to_ascii_lowercase();
        if !forwards.insert(address.clone()) || address.eq_ignore_ascii_case(account_email) {
            continue;
        }
        let subject = prefixed_subject(preferences.forward_prefix(), &mail.subject);
        let sender = mail
            .sender_name
            .as_ref()
            .map(|name| format!("{name} <{}>", mail.sender_email))
            .unwrap_or_else(|| mail.sender_email.clone());
        let body = format!(
            "\n\n---------- Forwarded message ----------\nFrom: {sender}\nSubject: {}\n\n{}",
            mail.subject, mail.body_text
        );
        if let Err(error) = send_outgoing(
            state,
            user_id,
            ComposeInput {
                account_id,
                to: vec![address],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject,
                text_body: body,
                html_body: None,
                editor_document: None,
                attachments: Vec::new(),
                signature_id: None,
                apply_signature: true,
            },
            ThreadingHeaders {
                automatic: Some(AutomaticMessageKind::Forward),
                ..ThreadingHeaders::default()
            },
        )
        .await
        {
            failures = failures.saturating_add(1);
            tracing::warn!(error = %error, "automatic mail forward failed");
        }
    }
    let mut replies = HashSet::new();
    for body in outcome.auto_replies {
        if !mail.auto_response_allowed || !replies.insert(body.clone()) {
            continue;
        }
        let mut references = mail.references.clone();
        if let Some(message_id) = mail.message_id.clone()
            && !references.contains(&message_id)
        {
            references.push(message_id);
        }
        if let Err(error) = send_outgoing(
            state,
            user_id,
            ComposeInput {
                account_id,
                to: vec![
                    mail.reply_to_email
                        .clone()
                        .unwrap_or_else(|| mail.sender_email.clone()),
                ],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: preferences.auto_reply_subject_for(&mail.subject),
                text_body: body,
                html_body: None,
                editor_document: None,
                attachments: Vec::new(),
                signature_id: None,
                apply_signature: true,
            },
            ThreadingHeaders {
                in_reply_to: mail.message_id.clone(),
                references,
                automatic: Some(AutomaticMessageKind::Reply),
            },
        )
        .await
        {
            failures = failures.saturating_add(1);
            tracing::warn!(error = %error, "automatic mail reply failed");
        }
    }
    failures
}

fn prefixed_subject(prefix: &str, subject: &str) -> String {
    let value = subject.trim();
    if value.is_empty() {
        return prefix.into();
    }
    let lower = value.to_ascii_lowercase();
    let already_prefixed = lower.starts_with("re:")
        || lower.starts_with("fw:")
        || lower.starts_with("fwd:")
        || value.starts_with("回复：")
        || value.starts_with("转发：");
    if already_prefixed {
        value.into()
    } else if prefix.ends_with('：') {
        format!("{prefix}{value}")
    } else {
        format!("{prefix} {value}")
    }
}

async fn send_message(
    State(state): State<AppState>,
    mutation: MutationSession,
    Json(input): Json<ComposeInput>,
) -> Result<axum::http::StatusCode, AppError> {
    send_outgoing(
        &state,
        mutation.0.user_id,
        input,
        ThreadingHeaders::default(),
    )
    .await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use crate::{
        AppState,
        accounts::{AccountInput, AccountRepository, ConnectionSecurity, ProxyInput, ServerConfig},
        config::Config,
        error::AppError,
        mail::parse_message,
        messages::{MessageRepository, NewMessage},
        users::UserRepository,
    };

    use super::{
        delete_message_with, sync_sequence_start, validate_refresh_identity, validate_uid_validity,
    };

    #[tokio::test]
    async fn server_delete_failure_keeps_the_local_message() {
        let directory = tempfile::tempdir().unwrap();
        let state = AppState::initialize(
            Config::new(
                "correct horse battery staple".into(),
                directory.path().to_path_buf(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let owner = UserRepository::new(state.db.clone())
            .authenticate_local("admin", "correct horse battery staple")
            .await
            .unwrap();
        let account = AccountRepository::new(state.db.clone(), state.vault.clone())
            .create(
                owner.id,
                AccountInput {
                    protocol: Default::default(),
                    auto_sync: false,
                    display_name: "Work".into(),
                    email: "me@example.com".into(),
                    username: "me@example.com".into(),
                    password: Some("app-password".into()),
                    imap: ServerConfig {
                        host: "127.0.0.1".into(),
                        port: 1,
                        security: ConnectionSecurity::Tls,
                    },
                    smtp: ServerConfig {
                        host: "smtp.example.com".into(),
                        port: 465,
                        security: ConnectionSecurity::Tls,
                    },
                    proxy: ProxyInput::default(),
                    is_default: true,
                },
            )
            .await
            .unwrap();
        let repository = MessageRepository::new(state.db.clone());
        let inserted = repository
            .insert_if_new(
                owner.id,
                &account,
                NewMessage {
                    folder: "INBOX".into(),
                    uid: 42,
                    uid_validity: Some(1001),
                    mail: parse_message(
                        b"From: Alice <alice@example.com>\r\nTo: me@example.com\r\nSubject: Keep me\r\n\r\nBody\r\n",
                        2_000_000_000,
                    )
                    .unwrap(),
                    is_read: false,
                    is_starred: false,
                },
            )
            .await
            .unwrap();
        assert!(inserted.created);
        let message_id = repository
            .list(
                owner.id,
                super::MessageFilter {
                    account_id: Some(account.id),
                    folder: "INBOX".into(),
                    unread: false,
                    starred: false,
                    has_attachment: false,
                    query: None,
                    limit: 10,
                },
            )
            .await
            .unwrap()[0]
            .id;

        let result = delete_message_with(
            state.clone(),
            owner.id,
            message_id,
            |_state, _user_id, _message_id| async {
                Err(AppError::Mail("remote delete failed".into()))
            },
        )
        .await;

        assert!(matches!(result, Err(AppError::Mail(_))));
        assert!(repository.get(owner.id, message_id).await.is_ok());
        // An unreachable IMAP server must prevent a local-only read update.
        let result = super::update_message(
            axum::extract::State(state.clone()),
            axum::extract::Path(message_id),
            crate::auth::MutationSession(crate::auth::AuthenticatedSession {
                user_id: owner.id,
                csrf_token: String::new(),
            }),
            axum::Json(super::FlagUpdate {
                is_read: Some(true),
                is_starred: None,
            }),
        )
        .await;
        assert!(result.is_err());
        assert!(
            !repository
                .get(owner.id, message_id)
                .await
                .unwrap()
                .summary
                .is_read
        );
        let verify_local = repository.clone();
        let updated = super::update_message_with(
            state.clone(),
            owner.id,
            message_id,
            super::FlagUpdate {
                is_read: Some(true),
                is_starred: Some(true),
            },
            move |_state, user_id, message, update| async move {
                assert_eq!(message.uid, 42);
                assert_eq!(message.uid_validity, Some(1001));
                assert_eq!(update.is_read, Some(true));
                assert!(!verify_local.get(user_id, message_id).await?.summary.is_read);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert!(updated.is_read && updated.is_starred);
        let guard = state.mailbox_locks.lock(owner.id, account.id).await;
        let blocked = super::update_message_with(
            state.clone(),
            owner.id,
            message_id,
            super::FlagUpdate {
                is_read: Some(false),
                is_starred: None,
            },
            |_, _, _, _| async { panic!("locked mailbox must not contact the server") },
        )
        .await;
        assert!(matches!(blocked, Err(AppError::Conflict)));
        drop(guard);
        let foreign = super::update_message_with(
            state.clone(),
            uuid::Uuid::new_v4(),
            message_id,
            super::FlagUpdate {
                is_read: Some(false),
                is_starred: None,
            },
            |_, _, _, _| async { panic!("another user's message must not contact the server") },
        )
        .await;
        assert!(matches!(foreign, Err(AppError::NotFound)));
    }

    #[test]
    fn old_mailbox_epochs_are_local_but_unknown_epochs_require_identity_checks() {
        assert!(super::flag_update_is_local(Some(1001), Some(1002)));
        assert!(!super::flag_update_is_local(Some(1001), Some(1001)));
        assert!(!super::flag_update_is_local(None, Some(1001)));
        assert!(!super::flag_update_is_local(Some(1001), None));
    }

    #[test]
    fn server_delete_requires_a_matching_uid_validity() {
        assert!(validate_uid_validity(Some(1001), Some(1001)).is_ok());
        assert!(matches!(
            validate_uid_validity(Some(1001), Some(1002)),
            Err(AppError::Conflict)
        ));
        assert!(matches!(
            validate_uid_validity(None, None),
            Err(AppError::Conflict)
        ));
    }

    #[test]
    fn legacy_message_refresh_requires_the_same_message_id() {
        assert!(
            validate_refresh_identity(
                None,
                Some(1001),
                Some("legacy@example.com"),
                Some("legacy@example.com")
            )
            .is_ok()
        );
        assert!(matches!(
            validate_refresh_identity(
                None,
                Some(1001),
                Some("legacy@example.com"),
                Some("different@example.com")
            ),
            Err(AppError::Conflict)
        ));
        assert!(matches!(
            validate_refresh_identity(None, Some(1001), None, None),
            Err(AppError::Conflict)
        ));
    }

    #[test]
    fn sync_sequence_uses_configured_recent_count() {
        assert_eq!(sync_sequence_start(100, Some(50)), 51);
        assert_eq!(sync_sequence_start(20, Some(50)), 1);
    }

    #[test]
    fn sync_sequence_can_include_the_entire_mailbox() {
        assert_eq!(sync_sequence_start(100, None), 1);
    }
}

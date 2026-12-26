use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, patch, post},
};
use secrecy::SecretString;
use serde::Serialize;
use uuid::Uuid;

use crate::{
    AppState,
    auth::{MutationSession, require_session},
    error::AppError,
    mail,
};

use super::{
    AccountIdentityInput, AccountInput, AccountRepository, AccountSecrets, MailAccount, ProxyConfig,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(super::oauth::routes())
        .route("/accounts", get(list).post(create))
        .route("/accounts/test", post(test_draft))
        .route("/accounts/{id}", patch(update).delete(remove))
        .route("/accounts/{id}/identity", patch(update_identity))
        .route("/accounts/{id}/test", post(test_saved))
}

async fn update_identity(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
    Json(input): Json<AccountIdentityInput>,
) -> Result<Json<MailAccount>, AppError> {
    Ok(Json(
        repository(&state)
            .update_identity(mutation.0.user_id, id, input)
            .await?,
    ))
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<MailAccount>>, AppError> {
    let session = require_session(&state, &headers)?;
    Ok(Json(repository(&state).list(session.user_id).await?))
}

async fn create(
    State(state): State<AppState>,
    mutation: MutationSession,
    Json(input): Json<AccountInput>,
) -> Result<Json<MailAccount>, AppError> {
    if input.protocol.oauth() {
        return Err(AppError::Validation("use OAuth sign-in".into()));
    }
    Ok(Json(
        repository(&state).create(mutation.0.user_id, input).await?,
    ))
}

async fn update(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
    Json(input): Json<AccountInput>,
) -> Result<Json<MailAccount>, AppError> {
    let _mailbox_guard = state
        .mailbox_locks
        .try_lock(mutation.0.user_id, id)
        .ok_or(AppError::Conflict)?;
    Ok(Json(
        repository(&state)
            .update(mutation.0.user_id, id, input)
            .await?,
    ))
}

async fn remove(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
) -> Result<axum::http::StatusCode, AppError> {
    let _mailbox_guard = state
        .mailbox_locks
        .try_lock(mutation.0.user_id, id)
        .ok_or(AppError::Conflict)?;
    repository(&state).delete(mutation.0.user_id, id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

async fn test_saved(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    mutation: MutationSession,
) -> Result<Json<ConnectionTestResponse>, AppError> {
    let _mailbox_guard = state
        .mailbox_locks
        .try_lock(mutation.0.user_id, id)
        .ok_or(AppError::Conflict)?;
    let (account, secrets, proxy) = repository(&state)
        .get_with_secrets(mutation.0.user_id, id)
        .await?;
    test_connection(account, secrets, proxy).await
}

async fn test_draft(
    _mutation: MutationSession,
    Json(mut input): Json<AccountInput>,
) -> Result<Json<ConnectionTestResponse>, AppError> {
    input.validate(true)?;
    if input.protocol.oauth() {
        return Err(AppError::Validation("use OAuth sign-in".into()));
    }
    let password = SecretString::from(input.password.take().expect("validated password exists"));
    let proxy_password = input
        .proxy
        .password
        .take()
        .filter(|value| !value.is_empty())
        .map(SecretString::from);
    let proxy = ProxyConfig {
        kind: input.proxy.kind,
        host: input.proxy.host.clone(),
        port: input.proxy.port,
        username: input.proxy.username.clone(),
        password: proxy_password.clone(),
    };
    let account = MailAccount {
        id: Uuid::nil(),
        protocol: input.protocol,
        auto_sync: input.auto_sync,
        display_name: input.display_name,
        email: input.email,
        username: input.username,
        imap: input.imap,
        smtp: input.smtp,
        proxy: super::model::PublicProxyConfig {
            kind: input.proxy.kind,
            host: input.proxy.host,
            port: input.proxy.port,
            username: input.proxy.username,
            has_password: proxy_password.is_some(),
        },
        signature_id: None,
        is_default: false,
        last_synced_at: None,
        created_at: 0,
        updated_at: 0,
        has_password: true,
    };
    test_connection(
        account,
        AccountSecrets {
            password,
            proxy_password,
        },
        proxy,
    )
    .await
}

async fn test_connection(
    account: MailAccount,
    secrets: AccountSecrets,
    proxy: ProxyConfig,
) -> Result<Json<ConnectionTestResponse>, AppError> {
    let incoming = async {
        if account.protocol.imap() {
            return mail::test_imap(&account, &secrets, &proxy).await;
        }
        let mut remote = mail::remote::Inbox::connect(&account, &secrets, &proxy).await?;
        remote.list(Some(1)).await?;
        remote.finish().await
    };
    let outgoing = async {
        if account.protocol == super::Protocol::Exchange {
            return Ok(());
        }
        mail::test_smtp(&account, &secrets, &proxy).await
    };
    let (imap, mut smtp) = tokio::join!(
        tokio::time::timeout(std::time::Duration::from_secs(25), incoming),
        outgoing
    );
    let imap = imap.unwrap_or_else(|_| Err(anyhow::anyhow!("connection timed out")));
    if account.protocol == super::Protocol::Exchange && imap.is_err() {
        smtp = Err(anyhow::anyhow!("Exchange authentication failed"));
    }
    let response = ConnectionTestResponse {
        imap: imap.is_ok(),
        smtp: smtp.is_ok(),
        imap_error: imap.err().map(connection_error_summary),
        smtp_error: smtp.err().map(connection_error_summary),
    };
    Ok(Json(response))
}

fn repository(state: &AppState) -> AccountRepository {
    AccountRepository::new(state.db.clone(), state.vault.clone())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionTestResponse {
    imap: bool,
    smtp: bool,
    imap_error: Option<String>,
    smtp_error: Option<String>,
}

fn connection_error_summary(error: anyhow::Error) -> String {
    for category in ["authentication", "proxy", "TLS", "timed out", "connection"] {
        if error.chain().any(|cause| {
            cause
                .to_string()
                .to_ascii_lowercase()
                .contains(&category.to_ascii_lowercase())
        }) {
            return category.into();
        }
    }
    "connection test failed".into()
}

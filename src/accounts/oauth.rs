//! Mail authorization is separate from signing in to Meowmail itself.
use super::{AccountInput, AccountRepository, ConnectionSecurity, Protocol, ServerConfig};
use crate::{
    AppState,
    auth::{MutationSession, require_session},
    error::AppError,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Redirect,
    routing::{get, post},
};
use openidconnect::{PkceCodeChallenge, PkceCodeVerifier};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Pending {
    session: String,
    protocol: Protocol,
    verifier: PkceCodeVerifier,
    created: Instant,
}
#[derive(Default, Clone)]
pub struct Authorizations(Arc<Mutex<HashMap<Uuid, Pending>>>);

struct Provider {
    id: String,
    secret: String,
    redirect: String,
    authorize: &'static str,
    token: &'static str,
    scope: &'static str,
    profile: &'static str,
}
fn provider(protocol: Protocol) -> Result<Provider, AppError> {
    let (name, authorize, token, scope, profile) = match protocol {
        Protocol::Gmail => (
            "GOOGLE",
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://oauth2.googleapis.com/token",
            "https://mail.google.com/",
            "https://gmail.googleapis.com/gmail/v1/users/me/profile",
        ),
        Protocol::Exchange => (
            "MICROSOFT",
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://login.microsoftonline.com/common/oauth2/v2.0/token",
            "offline_access User.Read Mail.ReadWrite Mail.Send",
            "https://graph.microsoft.com/v1.0/me?$select=mail,userPrincipalName",
        ),
        _ => return Err(AppError::NotFound),
    };
    let config = |key: String| {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| AppError::Validation("mail OAuth is not configured".into()))
    };
    Ok(Provider {
        id: config(format!("MEOWMAIL_{name}_CLIENT_ID"))?,
        secret: config(format!("MEOWMAIL_{name}_CLIENT_SECRET"))?,
        redirect: config("MEOWMAIL_MAIL_REDIRECT_URL".into())?,
        authorize,
        token,
        scope,
        profile,
    })
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/mail-oauth/{provider}", post(start))
        .route("/mail-oauth/callback", get(callback))
}
async fn start(
    State(state): State<AppState>,
    Path(protocol): Path<Protocol>,
    session: MutationSession,
) -> Result<Json<Value>, AppError> {
    let p = provider(protocol)?;
    let nonce = Uuid::new_v4();
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let mut link = url::Url::parse(p.authorize).map_err(AppError::internal)?;
    link.query_pairs_mut().extend_pairs([
        ("client_id", p.id.as_str()),
        ("redirect_uri", &p.redirect),
        ("response_type", "code"),
        ("scope", p.scope),
        ("state", &nonce.to_string()),
        ("code_challenge_method", "S256"),
        ("code_challenge", challenge.as_str()),
    ]);
    if protocol == Protocol::Gmail {
        link.query_pairs_mut()
            .extend_pairs([("access_type", "offline"), ("prompt", "consent")]);
    }
    let mut map = state
        .mail_authorizations
        .0
        .lock()
        .map_err(|_| AppError::Conflict)?;
    map.retain(|_, v| v.created.elapsed() < Duration::from_secs(600));
    if map.len() >= 256 {
        return Err(AppError::RateLimited);
    }
    map.insert(
        nonce,
        Pending {
            protocol,
            verifier,
            session: session.0.csrf_token,
            created: Instant::now(),
        },
    );
    Ok(Json(json!({"url":link})))
}
#[derive(Deserialize)]
struct Callback {
    state: Uuid,
    code: Option<String>,
}
#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
}
fn client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(AppError::internal)
}
fn denied(_: reqwest::Error) -> AppError {
    AppError::Mail("authorization failed".into())
}
async fn exchange(p: &Provider, mut fields: Vec<(&str, &str)>) -> Result<Tokens, AppError> {
    let mut form = vec![
        ("client_id", p.id.as_str()),
        ("client_secret", p.secret.as_str()),
    ];
    form.append(&mut fields);
    client()?
        .post(p.token)
        .form(&form)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(denied)?
        .json()
        .await
        .map_err(denied)
}
pub async fn refresh(
    protocol: Protocol,
    token: &SecretString,
) -> Result<(SecretString, Option<String>), AppError> {
    let t = exchange(
        &provider(protocol)?,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", token.expose_secret()),
        ],
    )
    .await?;
    Ok((t.access_token.into(), t.refresh_token))
}
async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Result<Redirect, AppError> {
    let session = require_session(&state, &headers)?;
    let pending = state
        .mail_authorizations
        .0
        .lock()
        .map_err(|_| AppError::Conflict)?
        .remove(&q.state)
        .filter(|item| {
            item.session == session.csrf_token && item.created.elapsed() < Duration::from_secs(600)
        })
        .ok_or(AppError::Csrf)?;
    let Some(code) = q.code else {
        return Ok(Redirect::to("/"));
    };
    let protocol = pending.protocol;
    let p = provider(protocol)?;
    let t = exchange(
        &p,
        vec![
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &p.redirect),
            ("code_verifier", pending.verifier.secret()),
        ],
    )
    .await?;
    let profile: Value = client()?
        .get(p.profile)
        .bearer_auth(t.access_token)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(denied)?
        .json()
        .await
        .map_err(denied)?;
    let email = ["emailAddress", "mail", "userPrincipalName"]
        .iter()
        .find_map(|&k| profile[k].as_str())
        .ok_or(AppError::Forbidden)?
        .to_ascii_lowercase();
    let server = |host: &str, port| ServerConfig {
        host: host.into(),
        port,
        security: ConnectionSecurity::Tls,
    };
    let (imap, smtp) = if protocol == Protocol::Gmail {
        (server("imap.gmail.com", 993), server("smtp.gmail.com", 465))
    } else {
        (
            server("graph.microsoft.com", 443),
            server("graph.microsoft.com", 443),
        )
    };
    let repo = AccountRepository::new(state.db.clone(), state.vault.clone());
    let token = t
        .refresh_token
        .ok_or_else(|| AppError::Validation("offline access required".into()))?;
    if let Some(account) = repo
        .list(session.user_id)
        .await?
        .into_iter()
        .find(|a| a.email == email && a.protocol == protocol)
    {
        let _guard = state.mailbox_locks.lock(session.user_id, account.id).await;
        let _credential_guard = super::repository::CREDENTIAL_LOCKS
            .lock(session.user_id, account.id)
            .await;
        repo.save_refresh(session.user_id, account.id, &token)
            .await?;
    } else {
        repo.create(
            session.user_id,
            AccountInput {
                protocol,
                auto_sync: false,
                display_name: email
                    .split('@')
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect(),
                username: email.clone(),
                email,
                password: Some(token),
                imap,
                smtp,
                proxy: Default::default(),
                is_default: false,
            },
        )
        .await?;
    }
    Ok(Redirect::to("/"))
}

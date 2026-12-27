use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use meowmail::{
    AppState,
    accounts::{
        AccountInput, AccountRepository, ConnectionSecurity, MailAccount, ProxyInput, ServerConfig,
    },
    build_router,
    config::Config,
    db::entities::user,
    mail::parse_message,
    messages::{MessageRepository, NewMessage},
    security::hash_secret,
    users::{PublicUser, UserRepository},
};
use sea_orm::{ActiveModelTrait, Set};
use serde_json::Value;
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;

async fn inbox(directory: &tempfile::TempDir) -> (AppState, PublicUser, MailAccount) {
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
                    host: "imap.example.com".into(),
                    port: 993,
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
    (state, owner, account)
}

#[tokio::test]
async fn concurrent_inbox_writes_store_each_uid_once_without_lock_errors() {
    let directory = tempfile::tempdir().unwrap();
    let (state, owner, account) = inbox(&directory).await;
    let repository = MessageRepository::new(state.db.clone());
    let mail = parse_message(
        b"From: alice@example.com\r\nSubject: Sync\r\n\r\nHello",
        2_000_000_000,
    )
    .unwrap();
    for first_sync in [true, false] {
        let deliveries = (1..=10).map(|uid| {
            repository.insert_if_new(
                owner.id,
                &account,
                NewMessage {
                    folder: "INBOX".into(),
                    uid,
                    uid_validity: Some(1001),
                    mail: mail.clone(),
                    is_read: false,
                    is_starred: false,
                },
            )
        });
        for delivery in futures_util::future::join_all(deliveries).await {
            assert_eq!(delivery.unwrap().created, first_sync);
        }
    }
}

#[tokio::test]
async fn attachment_metadata_and_content_are_scoped_to_the_message_owner() {
    let directory = tempfile::tempdir().unwrap();
    let (state, owner, account) = inbox(&directory).await;
    let repository = MessageRepository::new(state.db.clone());
    let initial = parse_message(
        b"From: Alice <alice@example.com>\r\nTo: me@example.com\r\nSubject: Handbook\r\n\r\nPlease review.\r\n",
        2_000_000_000,
    )
    .unwrap();
    repository
        .insert_if_new(
            owner.id,
            &account,
            NewMessage {
                folder: "INBOX".into(),
                uid: 1,
                uid_validity: Some(1001),
                mail: initial,
                is_read: false,
                is_starred: false,
            },
        )
        .await
        .unwrap();
    let parsed = parse_message(
        b"From: Alice <alice@example.com>\r\n\
To: me@example.com\r\n\
Subject: Handbook\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=meow\r\n\
\r\n\
--meow\r\n\
Content-Type: text/plain\r\n\
\r\n\
Please review.\r\n\
--meow\r\n\
Content-Type: application/pdf; name=\"handbook.pdf\"\r\n\
Content-Disposition: attachment; filename=\"handbook.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--meow--\r\n",
        2_000_000_000,
    )
    .unwrap();
    let parsed_again = parsed.clone();
    repository
        .insert_if_new(
            owner.id,
            &account,
            NewMessage {
                folder: "INBOX".into(),
                uid: 1,
                uid_validity: Some(1001),
                mail: parsed,
                is_read: false,
                is_starred: false,
            },
        )
        .await
        .unwrap();
    let message = MessageRepository::new(state.db.clone())
        .list(
            owner.id,
            meowmail::messages::MessageFilter {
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
        .unwrap()
        .remove(0);
    let mut reply = parse_message(
        b"From: Bob <bob@example.com>\r\nSubject: Re: Handbook\r\n\r\nThanks!",
        message.received_at + 1,
    )
    .unwrap();
    reply.thread_key.clone_from(&message.thread_key);
    for folder in ["INBOX", "Archive"] {
        repository
            .insert_if_new(
                owner.id,
                &account,
                NewMessage {
                    folder: folder.into(),
                    uid: 2,
                    uid_validity: Some(1001),
                    mail: reply.clone(),
                    is_read: true,
                    is_starred: false,
                },
            )
            .await
            .unwrap();
    }
    let thread = repository.thread(owner.id, message.id).await.unwrap();
    assert_eq!(thread.len(), 2, "a thread stays in its folder");
    assert_eq!(thread[0].summary.id, message.id);
    assert_eq!(thread[0].attachments[0].filename, "handbook.pdf");
    assert!(
        thread[1].attachments.is_empty(),
        "attachments stay with their own message"
    );
    assert_eq!(thread[1].summary.subject, "Re: Handbook");
    assert!(repository.thread(Uuid::new_v4(), message.id).await.is_err());
    create_local_user(&state, "member", "member password").await;
    let app = build_router(state);
    let owner_cookie = login(&app, "admin", "correct horse battery staple").await;
    let member_cookie = login(&app, "member", "member password").await;

    check_offline_mail(&app, &owner_cookie, &member_cookie, message.id).await;
    let detail = app
        .clone()
        .oneshot(get_request(
            &format!("/api/v1/messages/{}", message.id),
            &owner_cookie,
        ))
        .await
        .unwrap();
    assert_eq!(detail.status(), StatusCode::OK);
    let detail: Value =
        serde_json::from_slice(&detail.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let attachment = &detail["attachments"][0];
    assert_eq!(attachment["filename"], "handbook.pdf");
    assert_eq!(attachment["contentType"], "application/pdf");
    assert_eq!(attachment["size"], 9);
    assert_eq!(attachment["available"], true);
    let attachment_id = attachment["id"].as_str().unwrap().to_owned();
    repository
        .insert_if_new(
            owner.id,
            &account,
            NewMessage {
                folder: "INBOX".into(),
                uid: 1,
                uid_validity: Some(1001),
                mail: parsed_again,
                is_read: false,
                is_starred: false,
            },
        )
        .await
        .unwrap();
    let detail_after_sync = app
        .clone()
        .oneshot(get_request(
            &format!("/api/v1/messages/{}", message.id),
            &owner_cookie,
        ))
        .await
        .unwrap();
    assert_eq!(detail_after_sync.status(), StatusCode::OK);
    let detail_after_sync: Value = serde_json::from_slice(
        &detail_after_sync
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(detail_after_sync["attachments"][0]["id"], attachment_id);
    assert_eq!(
        detail_after_sync["isRead"], true,
        "refresh keeps a pending local edit"
    );
    assert_eq!(detail_after_sync["isStarred"], true);
    let path = format!(
        "/api/v1/messages/{}/attachments/{attachment_id}",
        message.id
    );

    let content = app
        .clone()
        .oneshot(get_request(&path, &owner_cookie))
        .await
        .unwrap();
    assert_eq!(content.status(), StatusCode::OK);
    assert_eq!(content.headers()[header::CONTENT_TYPE], "application/pdf");
    assert_eq!(
        content.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    assert!(
        content.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("inline;")
    );
    assert_eq!(
        content.into_body().collect().await.unwrap().to_bytes(),
        b"%PDF-1.4\n".as_slice()
    );

    let forbidden = app
        .oneshot(get_request(&path, &member_cookie))
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::NOT_FOUND);
}

struct LoginSession {
    cookie: String,
    csrf: String,
}

async fn login(app: &Router, username: &str, password: &str) -> LoginSession {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "username": username, "password": password }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    LoginSession {
        cookie: response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned(),
        csrf: response_json(response).await["csrfToken"]
            .as_str()
            .unwrap()
            .to_owned(),
    }
}

async fn response_json(response: axum::response::Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

async fn mutate(
    app: &Router,
    user: &LoginSession,
    method: &str,
    path: &str,
    body: Value,
) -> axum::response::Response {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, &user.cookie)
        .header("x-csrf-token", &user.csrf)
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn get_json(app: &Router, user: &LoginSession, path: &str) -> Value {
    response_json(app.clone().oneshot(get_request(path, user)).await.unwrap()).await
}

fn get_request(path: &str, session: &LoginSession) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap()
}

async fn create_local_user(state: &AppState, username: &str, password: &str) {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    user::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        username: Set(username.into()),
        nickname: Set(username.into()),
        email: Set(None),
        role: Set("user".into()),
        password_hash: Set(Some(hash_secret(password).unwrap())),
        pin_hash: Set(None),
        avatar_mime: Set(None),
        avatar_data: Set(None),
        ai_enabled: Set(false),
        auto_lock_minutes: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        last_login_at: Set(None),
    }
    .insert(state.db.connection())
    .await
    .unwrap();
}

async fn check_offline_mail(app: &Router, owner: &LoginSession, other: &LoginSession, id: Uuid) {
    use serde_json::json;
    let inbox = "/api/v1/messages?q=review";
    assert_eq!(get_json(app, other, inbox).await, json!([]));
    assert_eq!(get_json(app, owner, inbox).await[0]["id"], id.to_string());
    assert_eq!(
        get_json(app, owner, "/api/v1/messages?q=%22%20OR%20%22").await,
        json!([])
    );
    let first = get_json(app, owner, "/api/v1/messages?limit=1").await;
    let next = format!(
        "/api/v1/messages?limit=1&before={}",
        first[0]["id"].as_str().unwrap()
    );
    assert_eq!(get_json(app, owner, &next).await[0]["id"], id.to_string());
    let flags = format!("/api/v1/messages/{id}/local");
    let status = "/api/v1/mail-status";
    assert_eq!(
        get_json(app, owner, status).await,
        json!({"unread":1,"pending":0})
    );
    assert_eq!(
        mutate(app, other, "PATCH", &flags, json!({"isRead":true}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    for change in [
        json!({"isRead":true}),
        json!({"isStarred":false}),
        json!({"isStarred":true}),
    ] {
        assert_eq!(
            mutate(app, owner, "PATCH", &flags, change).await.status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        get_json(app, owner, status).await,
        json!({"unread":0,"pending":1})
    );
    assert_eq!(
        get_json(app, other, status).await,
        json!({"unread":0,"pending":0})
    );
    let todos = "/api/v1/todos";
    let input = json!({"title":"Follow up","messageId":id,"due":"2026-12-28"});
    assert_eq!(
        mutate(app, other, "POST", todos, input.clone())
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        mutate(app, owner, "POST", todos, input).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(get_json(app, other, todos).await, json!([]));
    let todo = get_json(app, owner, todos).await;
    let path = format!("{todos}/{}", todo[0]["id"].as_str().unwrap());
    assert_eq!(
        mutate(app, other, "PATCH", &path, json!({"done":true}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        mutate(app, owner, "PATCH", &path, json!({"done":true}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(get_json(app, owner, todos).await[0]["done"], true);
}

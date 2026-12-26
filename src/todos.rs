//! A personal task can outlive the message it came from (ON DELETE SET NULL).
use crate::{
    AppState,
    auth::{MutationSession, require_session},
    error::AppError,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, patch},
};
use sea_orm::{ConnectionTrait, DatabaseBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, FromQueryResult)]
#[serde(rename_all = "camelCase")]
struct Todo {
    id: String,
    title: String,
    due: Option<String>,
    message_id: Option<String>,
    done: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    title: String,
    due: Option<String>,
    message_id: Option<Uuid>,
}
#[derive(Deserialize)]
struct Change {
    done: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/todos", get(list).post(create))
        .route("/todos/{id}", patch(change).delete(remove))
}
async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<Todo>>, AppError> {
    let user = require_session(&state, &headers)?.user_id;
    let rows = state
        .db
        .connection()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "SELECT * FROM todos WHERE user_id=? ORDER BY done,due IS NULL,due,created_at DESC,id",
            [user.to_string().into()],
        ))
        .await?;
    Ok(Json(
        rows.iter()
            .map(|r| Todo::from_query_result(r, ""))
            .collect::<Result<_, _>>()?,
    ))
}
async fn create(
    State(state): State<AppState>,
    session: MutationSession,
    Json(input): Json<Input>,
) -> Result<StatusCode, AppError> {
    let title = input.title.trim();
    if title.is_empty() || title.chars().count() > 300 || title.chars().any(char::is_control) {
        return Err(AppError::Validation("invalid task title".into()));
    }
    if let Some(due) = &input.due
        && (due.len() != 10
            || time::Date::parse(due, &time::format_description::well_known::Iso8601::DEFAULT)
                .is_err())
    {
        return Err(AppError::Validation("invalid due date".into()));
    }
    let id = Uuid::new_v4().to_string();
    let user = session.0.user_id.to_string();
    let message = input.message_id.map(|v| v.to_string());
    let result = state
        .db
        .connection()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "INSERT INTO todos(id,user_id,title,due,message_id,created_at)
         SELECT ?,?,?,?,?,unixepoch() WHERE ? IS NULL OR EXISTS(
             SELECT 1 FROM messages WHERE id=? AND user_id=?)",
            [
                id.into(),
                user.clone().into(),
                title.into(),
                input.due.into(),
                message.clone().into(),
                message.clone().into(),
                message.into(),
                user.into(),
            ],
        ))
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn change(
    State(state): State<AppState>,
    session: MutationSession,
    Path(id): Path<Uuid>,
    Json(change): Json<Change>,
) -> Result<StatusCode, AppError> {
    let result = state
        .db
        .connection()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "UPDATE todos SET done=? WHERE id=? AND user_id=?",
            [
                change.done.into(),
                id.to_string().into(),
                session.0.user_id.to_string().into(),
            ],
        ))
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn remove(
    State(state): State<AppState>,
    session: MutationSession,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let result = state
        .db
        .connection()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Sqlite,
            "DELETE FROM todos WHERE id=? AND user_id=?",
            [id.to_string().into(), session.0.user_id.to_string().into()],
        ))
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

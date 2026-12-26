//! Bounded, read-only Outlook preview. No path supplied by a browser is ever opened.
use crate::{AppState, auth::MutationSession, error::AppError};
use axum::{Json, Router, body::Bytes, routing::post};
use mailcraft_pst::{Properties, PropertyValue, PstFile, PstStore};
use serde::Serialize;
use std::{
    collections::HashSet,
    io::{self, Cursor},
    rc::Rc,
};

const LIMIT: usize = 128 * 1024 * 1024;
static READER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
pub fn routes() -> Router<AppState> {
    Router::new().route("/pst", post(open))
}
#[derive(Serialize, Default)]
struct Archive {
    messages: Vec<Entry>,
    truncated: bool,
}
#[derive(Serialize)]
struct Entry {
    subject: String,
    folder: String,
    sender: String,
    body: String,
}
async fn open(
    _session: MutationSession,
    request: axum::extract::Request,
) -> Result<Json<Archive>, AppError> {
    let permit = READER.try_acquire().map_err(|_| AppError::RateLimited)?;
    let body = axum::body::to_bytes(request.into_body(), LIMIT)
        .await
        .map_err(|_| AppError::Validation("invalid or oversized archive".into()))?;
    let result = tokio::task::spawn_blocking(move || {
        let _guard = permit;
        read(body)
    })
    .await
    .map_err(AppError::internal)?;
    result
        .map(Json)
        .map_err(|_| AppError::Validation("could not open Outlook archive".into()))
}
fn text(p: &Properties, key: u16) -> String {
    let s = match p.get(key) {
        Some(PropertyValue::Unicode(s)) => String::from_utf16_lossy(s.buffer()),
        Some(PropertyValue::String8(s)) => s.buffer().iter().copied().map(char::from).collect(),
        _ => String::new(),
    };
    s.trim_end_matches('\0').to_owned()
}
fn read(body: Bytes) -> io::Result<Archive> {
    let file = PstFile::read_from(Box::new(Cursor::new(body)))?;
    let store = PstStore::read(Rc::new(file))?;
    let mut out = Archive::default();
    let mut seen = HashSet::new();
    let mut folders = vec![store.ipm_subtree()?];
    let mut budget = 16 * 1024 * 1024;
    while let Some(id) = folders.pop() {
        if !seen.insert(id) {
            continue;
        }
        if seen.len() > 2048 {
            out.truncated = true;
            break;
        }
        let f = store.open_folder(id)?;
        let name = f.properties().display_name().unwrap_or_default();
        if let Some(children) = f.read_hierarchy_table()? {
            for row in children.rows_matrix() {
                if folders.len() >= 2048 {
                    out.truncated = true;
                    break;
                }
                folders.push(row.id());
            }
        }
        if let Some(items) = f.read_contents_table()? {
            for row in items.rows_matrix() {
                if out.messages.len() >= 2000 {
                    out.truncated = true;
                    return Ok(out);
                }
                let props =
                    store.message_properties(row.id(), &[0x0037, 0x0c1a, 0x0c1f, 0x1000])?;
                let mut subject = text(&props, 0x0037);
                if subject.starts_with('\u{1}') {
                    subject = subject.chars().skip(2).collect();
                }
                let sender = format!("{} {}", text(&props, 0x0c1a), text(&props, 0x0c1f));
                let body = text(&props, 0x1000);
                let size = subject.len() + sender.len() + body.len() + name.len();
                if size > budget {
                    out.truncated = true;
                    return Ok(out);
                }
                budget -= size;
                out.messages.push(Entry {
                    folder: name.clone(),
                    subject,
                    sender,
                    body,
                });
            }
        }
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opens_outlook_archive_without_rendering_markup() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("example.pst");
        let mail = mailcraft_pst::write::NewMessage {
            subject: "会议",
            sender_name: "Chen",
            sender_email: "chen@example.org",
            recipients: &[],
            body: "<script>literal</script>",
            html_body: None,
            message_id: "<test@example.org>",
            delivery_time: 133_000_000_000_000_000,
            message_class: "IPM.Note",
            properties: &[],
        };
        mailcraft_pst::write::create_with(&path, &["Inbox"], &mail, &[]).unwrap();
        let result = read(std::fs::read(path).unwrap().into()).unwrap();
        assert_eq!(result.messages.len(), 1);
        assert_eq!(result.messages[0].subject, "会议");
        assert_eq!(result.messages[0].body, mail.body);
        assert!(read(Bytes::from_static(b"not a pst")).is_err());
    }
}

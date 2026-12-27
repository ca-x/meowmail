use std::collections::HashMap;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, DerivePartialModel,
    EntityTrait, FromQueryResult, IntoActiveModel, JoinType, QueryFilter, QueryOrder, QuerySelect,
    RelationTrait, Select, Set, TransactionTrait, sea_query::Expr,
};
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    accounts::MailAccount,
    db::{
        Database,
        entities::{message, message_attachment},
    },
    error::AppError,
    mail::{MailAttachment, ParsedMail},
    notifications::NotificationEvent,
};

#[derive(Clone)]
pub struct MessageRepository {
    db: Database,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSummary {
    pub id: Uuid,
    pub account_id: Uuid,
    pub folder: String,
    pub uid: i64,
    #[serde(skip)]
    pub uid_validity: Option<i64>,
    pub sender_name: Option<String>,
    pub sender_email: String,
    pub subject: String,
    pub thread_key: String,
    pub preview: String,
    pub received_at: i64,
    pub is_read: bool,
    pub is_starred: bool,
    pub attachment_count: i32,
    pub raw_size: i64,
    pub is_promotional: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageDetail {
    #[serde(flatten)]
    pub summary: MessageSummary,
    pub message_id: Option<String>,
    pub reply_to_email: Option<String>,
    pub references: Vec<String>,
    pub recipients: Vec<String>,
    pub cc_recipients: Vec<String>,
    pub body_text: String,
    pub body_html: Option<String>,
    pub attachments: Vec<MessageAttachment>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageAttachment {
    pub id: Uuid,
    pub filename: String,
    pub content_type: String,
    pub size: i64,
    pub available: bool,
}

pub struct AttachmentContent {
    pub filename: String,
    pub content_type: String,
    pub content: Vec<u8>,
}

#[derive(DerivePartialModel)]
#[sea_orm(entity = "message::Entity")]
struct SummaryRow {
    id: String,
    account_id: String,
    folder: String,
    uid: i64,
    uid_validity: Option<i64>,
    sender_name: Option<String>,
    sender_email: String,
    subject: String,
    thread_key: String,
    preview: String,
    received_at: i64,
    is_read: bool,
    is_starred: bool,
    attachment_count: i32,
    raw_size: i64,
    is_promotional: bool,
}

#[derive(DerivePartialModel)]
#[sea_orm(entity = "message::Entity")]
struct DetailRow {
    #[sea_orm(nested)]
    summary: SummaryRow,
    message_id: Option<String>,
    reply_to_email: Option<String>,
    references_header: String,
    recipients_json: String,
    cc_recipients_json: String,
    body_text: String,
    body_html: Option<String>,
}

#[derive(DerivePartialModel)]
#[sea_orm(entity = "message::Entity")]
pub(super) struct MailboxMessage {
    account_id: String,
    pub folder: String,
    pub uid: i64,
    pub uid_validity: Option<i64>,
    pub message_id: Option<String>,
}

impl MailboxMessage {
    pub fn account_id(&self) -> Result<Uuid, AppError> {
        Uuid::parse_str(&self.account_id).map_err(AppError::internal)
    }
}

#[derive(FromQueryResult)]
struct AttachmentMetadataRow {
    message_id: String,
    id: String,
    filename: String,
    content_type: String,
    size: i64,
    available: bool,
}

#[derive(Debug, Clone)]
pub struct MessageFilter {
    pub account_id: Option<Uuid>,
    pub folder: String,
    pub unread: bool,
    pub starred: bool,
    pub has_attachment: bool,
    pub query: Option<String>,
    pub limit: u64,
}

pub struct NewMessage {
    pub folder: String,
    pub uid: i64,
    pub uid_validity: Option<i64>,
    pub mail: ParsedMail,
    pub is_read: bool,
    pub is_starred: bool,
}

pub struct MessageInsertResult {
    pub notification: Option<NotificationEvent>,
    pub created: bool,
}

#[derive(Debug, Clone)]
pub struct OutgoingStoredMessage {
    pub recipients: Vec<String>,
    pub cc_recipients: Vec<String>,
    pub bcc_recipients: Vec<String>,
    pub subject: String,
    pub body_text: String,
    pub body_html: Option<String>,
    pub attachments: Vec<MailAttachment>,
}

impl MessageRepository {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    pub async fn list(
        &self,
        user_id: Uuid,
        filter: MessageFilter,
    ) -> Result<Vec<MessageSummary>, AppError> {
        self.list_before(user_id, filter, None).await
    }

    pub(super) async fn list_before(
        &self,
        user_id: Uuid,
        filter: MessageFilter,
        before: Option<Uuid>,
    ) -> Result<Vec<MessageSummary>, AppError> {
        let mut query = message::Entity::find().filter(message::Column::Folder.eq(filter.folder));
        let mut sparse_hits = false;
        // SQLite indexes include rowid as the last key. Break timestamp ties without OFFSET.
        if let Some(id) = before {
            query = query.filter(Expr::cust_with_values(
                "(received_at,rowid) < (SELECT received_at,rowid FROM messages WHERE id=? AND user_id=?)",
                [id.to_string(), user_id.to_string()],
            ));
        }
        // Use the exact predicates of the partial indexes (not bound booleans).
        if filter.unread {
            query = query.filter(Expr::cust("is_read=0"));
        }
        if filter.starred {
            query = query.filter(Expr::cust("is_starred=1"));
        }
        if filter.has_attachment {
            query = query.filter(Expr::cust("attachment_count>0"));
        }
        if let Some(search) = filter.query.filter(|value| !value.is_empty()) {
            // Quote FTS syntax: the search box accepts literal text, not a query language.
            if search.chars().count() >= 3 && !search.contains('\0') {
                let phrase = format!("\"{}\"", search.replace('"', "\"\""));
                // Probe at most 513 matches. For rare terms, sorting a small set of rowids
                // is cheaper than scanning a user's entire mailbox in date order.
                sparse_hits = self
                    .db
                    .connection()
                    .query_one_raw(super::offline::sql(
                        "SELECT 1 FROM mail_search WHERE mail_search MATCH ? LIMIT 1 OFFSET 512",
                        [phrase.clone().into()],
                    ))
                    .await?
                    .is_none();
                query = query.filter(Expr::cust_with_values(
                    "messages.rowid IN (SELECT rowid FROM mail_search WHERE mail_search MATCH ?)",
                    [phrase],
                ));
            } else {
                // Trigrams cannot represent one or two characters (common CJK names).
                query = query.filter(Expr::cust_with_values(
                    "(instr(lower(subject),?) OR instr(lower(sender_name),?) OR instr(lower(sender_email),?) OR instr(lower(preview),?) OR instr(lower(body_text),?))",
                    std::iter::repeat_n(search.to_ascii_lowercase(),5)));
            }
        }
        if sparse_hits {
            // SQLite unary + disqualifies the ordering index, not the ownership predicate.
            // Both operands are TEXT UUIDs. Keep the account and user checks on every path.
            query = query.filter(Expr::cust_with_values("+user_id=?", [user_id.to_string()]));
            if let Some(account_id) = filter.account_id {
                query = query.filter(Expr::cust_with_values(
                    "+account_id=?",
                    [account_id.to_string()],
                ));
            }
        } else {
            query = query.filter(message::Column::UserId.eq(user_id.to_string()));
            if let Some(account_id) = filter.account_id {
                query = query.filter(message::Column::AccountId.eq(account_id.to_string()));
            }
        }
        query
            .order_by_desc(message::Column::ReceivedAt)
            .order_by_desc(Expr::cust("messages.rowid"))
            .limit(filter.limit.min(200))
            .into_partial_model::<SummaryRow>()
            .all(self.db.connection())
            .await?
            .into_iter()
            .map(MessageSummary::try_from)
            .collect()
    }

    fn owned_message(user_id: Uuid, id: Uuid) -> Select<message::Entity> {
        message::Entity::find_by_id(id.to_string())
            .filter(message::Column::UserId.eq(user_id.to_string()))
    }

    pub(super) async fn mailbox_message(
        &self,
        user_id: Uuid,
        id: Uuid,
    ) -> Result<MailboxMessage, AppError> {
        Self::owned_message(user_id, id)
            .into_partial_model::<MailboxMessage>()
            .one(self.db.connection())
            .await?
            .ok_or(AppError::NotFound)
    }

    pub async fn get(&self, user_id: Uuid, id: Uuid) -> Result<MessageDetail, AppError> {
        let transaction = self.db.connection().begin().await?;
        let mut details = read_details(&transaction, Self::owned_message(user_id, id)).await?;
        transaction.commit().await?;
        details.pop().ok_or(AppError::NotFound)
    }

    pub async fn thread(&self, user_id: Uuid, id: Uuid) -> Result<Vec<MessageDetail>, AppError> {
        let transaction = self.db.connection().begin().await?;
        let (account_id, folder, thread_key): (String, String, String) =
            Self::owned_message(user_id, id)
                .select_only()
                .columns([
                    message::Column::AccountId,
                    message::Column::Folder,
                    message::Column::ThreadKey,
                ])
                .into_tuple()
                .one(&transaction)
                .await?
                .ok_or(AppError::NotFound)?;
        let query = if thread_key.is_empty() {
            Self::owned_message(user_id, id)
        } else {
            message::Entity::find()
                .filter(message::Column::UserId.eq(user_id.to_string()))
                .filter(message::Column::AccountId.eq(account_id))
                .filter(message::Column::Folder.eq(folder))
                .filter(message::Column::ThreadKey.eq(thread_key))
                .order_by_asc(message::Column::ReceivedAt)
                .limit(100)
        };
        let details = read_details(&transaction, query).await?;
        transaction.commit().await?;
        Ok(details)
    }

    pub async fn get_attachment(
        &self,
        user_id: Uuid,
        message_id: Uuid,
        attachment_id: Uuid,
    ) -> Result<AttachmentContent, AppError> {
        let attachment = message_attachment::Entity::find()
            .join(
                JoinType::InnerJoin,
                message_attachment::Relation::Message.def(),
            )
            .filter(message::Column::UserId.eq(user_id.to_string()))
            .filter(message_attachment::Column::Id.eq(attachment_id.to_string()))
            .filter(message_attachment::Column::MessageId.eq(message_id.to_string()))
            .one(self.db.connection())
            .await?
            .ok_or(AppError::NotFound)?;
        Ok(AttachmentContent {
            filename: attachment.filename,
            content_type: attachment.content_type,
            content: attachment.content.ok_or(AppError::NotFound)?,
        })
    }

    pub(super) async fn summary(&self, user: Uuid, id: Uuid) -> Result<MessageSummary, AppError> {
        Self::owned_message(user, id)
            .into_partial_model::<SummaryRow>()
            .one(self.db.connection())
            .await?
            .ok_or(AppError::NotFound)?
            .try_into()
    }
    pub async fn update_flags(
        &self,
        user_id: Uuid,
        id: Uuid,
        is_read: Option<bool>,
        is_starred: Option<bool>,
    ) -> Result<MessageSummary, AppError> {
        let mut update = message::Entity::update_many()
            .filter(message::Column::Id.eq(id.to_string()))
            .filter(message::Column::UserId.eq(user_id.to_string()));
        if let Some(value) = is_read {
            update = update.col_expr(message::Column::IsRead, Expr::value(value));
        }
        if let Some(value) = is_starred {
            update = update.col_expr(message::Column::IsStarred, Expr::value(value));
        }
        let transaction = self.db.connection().begin().await?;
        // A newer local edit wins over an older, in-flight legacy remote-first PATCH.
        update
            .filter(Expr::cust(
                "NOT EXISTS(SELECT 1 FROM pending_flags WHERE message_id=messages.id)",
            ))
            .exec(&transaction)
            .await?;
        let summary = Self::owned_message(user_id, id)
            .into_partial_model::<SummaryRow>()
            .one(&transaction)
            .await?
            .ok_or(AppError::NotFound)?
            .try_into()?;
        transaction.commit().await?;
        Ok(summary)
    }

    pub async fn delete_local(&self, user_id: Uuid, id: Uuid) -> Result<(), AppError> {
        let result = message::Entity::delete_many()
            .filter(message::Column::Id.eq(id.to_string()))
            .filter(message::Column::UserId.eq(user_id.to_string()))
            .exec(self.db.connection())
            .await?;
        if result.rows_affected == 0 {
            return Err(AppError::NotFound);
        }
        Ok(())
    }

    pub async fn insert_if_new(
        &self,
        user_id: Uuid,
        account: &MailAccount,
        input: NewMessage,
    ) -> Result<MessageInsertResult, AppError> {
        let NewMessage {
            folder,
            uid,
            uid_validity,
            mail,
            is_read,
            is_starred,
        } = input;
        let sender = mail
            .sender_name
            .clone()
            .unwrap_or_else(|| mail.sender_email.clone());
        let event = NotificationEvent {
            user_id,
            account: account.display_name.clone(),
            email: account.email.clone(),
            sender,
            sender_email: mail.sender_email.clone(),
            subject: mail.subject.clone(),
            preview: mail.preview.clone(),
        };
        // Reserve the SQLite writer before checking the UID. A deferred WAL
        // snapshot cannot be upgraded if another inbox commits in between.
        let transaction = self
            .db
            .connection()
            .begin_with_options(sea_orm::TransactionOptions {
                sqlite_transaction_mode: Some(sea_orm::SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let existing = message::Entity::find()
            .filter(message::Column::UserId.eq(user_id.to_string()))
            .filter(message::Column::AccountId.eq(account.id.to_string()))
            .filter(message::Column::Folder.eq(&folder))
            .filter(message::Column::Uid.eq(uid))
            .one(&transaction)
            .await?;
        // Before UIDVALIDITY was persisted, a reused UID could overwrite an unrelated
        // offline message. Keep the old copy unless Message-ID confirms its identity.
        let existing = match existing {
            Some(old)
                if old.uid_validity.is_none()
                    && uid_validity.is_some()
                    && (old.message_id.is_none() || old.message_id != mail.message_id) =>
            {
                transaction
                    .execute_raw(super::offline::sql(
                        "UPDATE messages SET uid=-rowid WHERE id=?",
                        [old.id.into()],
                    ))
                    .await?;
                None
            }
            other => other,
        };
        if let Some(existing) = existing {
            let message_id = existing.id.clone();
            let validity_changed = existing.uid_validity.is_some()
                && uid_validity.is_some()
                && existing.uid_validity != uid_validity;
            let mut active = existing.into_active_model();
            active.uid_validity = Set(uid_validity);
            active.message_id = Set(mail.message_id.clone());
            active.reply_to_email = Set(mail.reply_to_email.clone());
            active.references_header =
                Set(serde_json::to_string(&mail.references).map_err(AppError::internal)?);
            active.sender_name = Set(mail.sender_name.clone());
            active.sender_email = Set(mail.sender_email.clone());
            active.recipients_json =
                Set(serde_json::to_string(&mail.recipients).map_err(AppError::internal)?);
            active.cc_recipients_json =
                Set(serde_json::to_string(&mail.cc_recipients).map_err(AppError::internal)?);
            active.subject = Set(mail.subject.clone());
            active.thread_key = Set(mail.thread_key.clone());
            active.preview = Set(mail.preview.clone());
            active.body_text = Set(mail.body_text.clone());
            active.body_html = Set(mail.body_html.clone());
            active.received_at = Set(mail.received_at);
            // Re-fetching a body must not overwrite a newer local edit.
            if transaction
                .query_one_raw(super::offline::sql(
                    "SELECT 1 FROM pending_flags WHERE message_id=?",
                    [message_id.clone().into()],
                ))
                .await?
                .is_none()
            {
                active.is_read = Set(is_read);
                active.is_starred = Set(is_starred);
            }
            active.attachment_count = Set(mail.attachment_count as i32);
            active.raw_size = Set(i64::try_from(mail.raw_size).map_err(AppError::internal)?);
            active.is_promotional = Set(mail.is_promotional);
            active.auto_response_allowed = Set(mail.auto_response_allowed);
            active.update(&transaction).await?;
            replace_attachments(&transaction, &message_id, mail.attachments).await?;
            transaction.commit().await?;
            return Ok(MessageInsertResult {
                notification: validity_changed.then_some(event),
                created: false,
            });
        }
        let message_id = Uuid::new_v4().to_string();
        message::ActiveModel {
            id: Set(message_id.clone()),
            user_id: Set(Some(user_id.to_string())),
            account_id: Set(account.id.to_string()),
            folder: Set(folder),
            uid: Set(uid),
            uid_validity: Set(uid_validity),
            message_id: Set(mail.message_id),
            reply_to_email: Set(mail.reply_to_email),
            references_header: Set(
                serde_json::to_string(&mail.references).map_err(AppError::internal)?
            ),
            sender_name: Set(mail.sender_name),
            sender_email: Set(mail.sender_email),
            recipients_json: Set(
                serde_json::to_string(&mail.recipients).map_err(AppError::internal)?
            ),
            cc_recipients_json: Set(
                serde_json::to_string(&mail.cc_recipients).map_err(AppError::internal)?
            ),
            subject: Set(mail.subject),
            thread_key: Set(mail.thread_key),
            preview: Set(mail.preview),
            body_text: Set(mail.body_text),
            body_html: Set(mail.body_html),
            received_at: Set(mail.received_at),
            is_read: Set(is_read),
            is_starred: Set(is_starred),
            attachment_count: Set(mail.attachment_count as i32),
            raw_size: Set(i64::try_from(mail.raw_size).map_err(AppError::internal)?),
            is_promotional: Set(mail.is_promotional),
            auto_response_allowed: Set(mail.auto_response_allowed),
            created_at: Set(OffsetDateTime::now_utc().unix_timestamp()),
        }
        .insert(&transaction)
        .await?;
        replace_attachments(&transaction, &message_id, mail.attachments).await?;
        transaction.commit().await?;
        Ok(MessageInsertResult {
            notification: Some(event),
            created: true,
        })
    }

    pub async fn insert_sent(
        &self,
        user_id: Uuid,
        account: &MailAccount,
        input: OutgoingStoredMessage,
    ) -> Result<(), AppError> {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let message_id = Uuid::new_v4().to_string();
        let thread_key = format!("sent:{message_id}");
        let raw_size = input
            .body_text
            .len()
            .saturating_add(input.body_html.as_deref().map_or(0, str::len))
            .saturating_add(
                input
                    .attachments
                    .iter()
                    .map(|attachment| attachment.size)
                    .sum::<usize>(),
            );
        let attachment_count =
            i32::try_from(input.attachments.len()).map_err(AppError::internal)?;
        let uid = synthetic_sent_uid(now);
        let transaction = self.db.connection().begin().await?;
        message::ActiveModel {
            id: Set(message_id.clone()),
            user_id: Set(Some(user_id.to_string())),
            account_id: Set(account.id.to_string()),
            folder: Set("Sent".into()),
            uid: Set(uid),
            uid_validity: Set(Some(0)),
            message_id: Set(Some(format!("{message_id}@meowmail.local"))),
            reply_to_email: Set(None),
            references_header: Set("[]".into()),
            sender_name: Set(Some(account.display_name.clone())),
            sender_email: Set(account.email.clone()),
            recipients_json: Set(
                serde_json::to_string(&input.recipients).map_err(AppError::internal)?
            ),
            cc_recipients_json: Set(
                serde_json::to_string(&input.cc_recipients).map_err(AppError::internal)?
            ),
            subject: Set(input.subject),
            thread_key: Set(thread_key),
            preview: Set(preview_from_body(&input.body_text)),
            body_text: Set(input.body_text),
            body_html: Set(input.body_html),
            received_at: Set(now),
            is_read: Set(true),
            is_starred: Set(false),
            attachment_count: Set(attachment_count),
            raw_size: Set(i64::try_from(raw_size).map_err(AppError::internal)?),
            is_promotional: Set(false),
            auto_response_allowed: Set(false),
            created_at: Set(now),
        }
        .insert(&transaction)
        .await?;
        replace_attachments(&transaction, &message_id, input.attachments).await?;
        transaction.commit().await?;
        Ok(())
    }
}

async fn read_details(
    transaction: &DatabaseTransaction,
    query: Select<message::Entity>,
) -> Result<Vec<MessageDetail>, AppError> {
    let rows = query
        .into_partial_model::<DetailRow>()
        .all(transaction)
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let metadata = message_attachment::Entity::find()
        .select_only()
        .columns([
            message_attachment::Column::MessageId,
            message_attachment::Column::Id,
            message_attachment::Column::Filename,
            message_attachment::Column::ContentType,
            message_attachment::Column::Size,
        ])
        .column_as(
            sea_orm::ExprTrait::is_not_null(Expr::col(message_attachment::Column::Content)),
            "available",
        )
        .filter(message_attachment::Column::MessageId.is_in(rows.iter().map(|row| &row.summary.id)))
        .order_by_asc(message_attachment::Column::MessageId)
        .order_by_asc(message_attachment::Column::Position)
        .into_model::<AttachmentMetadataRow>()
        .all(transaction)
        .await?;
    let mut by_message = HashMap::<String, Vec<MessageAttachment>>::new();
    for attachment in metadata {
        by_message
            .entry(attachment.message_id.clone())
            .or_default()
            .push(attachment.try_into()?);
    }
    rows.into_iter()
        .map(|row| {
            let attachments = by_message.remove(&row.summary.id).unwrap_or_default();
            Ok(MessageDetail {
                summary: row.summary.try_into()?,
                message_id: row.message_id,
                reply_to_email: row.reply_to_email,
                references: serde_json::from_str(&row.references_header)
                    .map_err(AppError::internal)?,
                recipients: serde_json::from_str(&row.recipients_json)
                    .map_err(AppError::internal)?,
                cc_recipients: serde_json::from_str(&row.cc_recipients_json)
                    .map_err(AppError::internal)?,
                body_text: row.body_text,
                body_html: row.body_html,
                attachments,
            })
        })
        .collect()
}

fn synthetic_sent_uid(timestamp: i64) -> i64 {
    let mut bytes = [0_u8; 8];
    let uuid = Uuid::new_v4();
    bytes.copy_from_slice(&uuid.as_bytes()[..8]);
    let suffix = i64::from_be_bytes(bytes).rem_euclid(1_000_000);
    timestamp.saturating_mul(1_000_000).saturating_add(suffix)
}

fn preview_from_body(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(180)
        .collect()
}

async fn replace_attachments(
    transaction: &DatabaseTransaction,
    message_id: &str,
    attachments: Vec<MailAttachment>,
) -> Result<(), AppError> {
    let existing = message_attachment::Entity::find()
        .filter(message_attachment::Column::MessageId.eq(message_id))
        .order_by_asc(message_attachment::Column::Position)
        .all(transaction)
        .await?;
    let created_at = OffsetDateTime::now_utc().unix_timestamp();
    let mut stale_ids = existing
        .iter()
        .map(|model| model.id.clone())
        .collect::<Vec<_>>();
    for (position, attachment) in attachments.into_iter().enumerate() {
        let position = i32::try_from(position).map_err(AppError::internal)?;
        let size = i64::try_from(attachment.size).map_err(AppError::internal)?;
        if let Some(model) = existing.iter().find(|model| model.position == position) {
            stale_ids.retain(|id| id != &model.id);
            if model.filename != attachment.filename
                || model.content_type != attachment.content_type
                || model.size != size
                || model.content != attachment.content
            {
                let mut active = model.clone().into_active_model();
                active.filename = Set(attachment.filename);
                active.content_type = Set(attachment.content_type);
                active.size = Set(size);
                active.content = Set(attachment.content);
                active.update(transaction).await?;
            }
        } else {
            message_attachment::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                message_id: Set(message_id.to_owned()),
                position: Set(position),
                filename: Set(attachment.filename),
                content_type: Set(attachment.content_type),
                size: Set(size),
                content: Set(attachment.content),
                created_at: Set(created_at),
            }
            .insert(transaction)
            .await?;
        }
    }
    if !stale_ids.is_empty() {
        message_attachment::Entity::delete_many()
            .filter(message_attachment::Column::Id.is_in(stale_ids))
            .exec(transaction)
            .await?;
    }
    Ok(())
}

impl TryFrom<message::Model> for MessageSummary {
    type Error = AppError;

    fn try_from(model: message::Model) -> Result<Self, Self::Error> {
        SummaryRow {
            id: model.id,
            account_id: model.account_id,
            folder: model.folder,
            uid: model.uid,
            uid_validity: model.uid_validity,
            sender_name: model.sender_name,
            sender_email: model.sender_email,
            subject: model.subject,
            thread_key: model.thread_key,
            preview: model.preview,
            received_at: model.received_at,
            is_read: model.is_read,
            is_starred: model.is_starred,
            attachment_count: model.attachment_count,
            raw_size: model.raw_size,
            is_promotional: model.is_promotional,
        }
        .try_into()
    }
}

impl TryFrom<SummaryRow> for MessageSummary {
    type Error = AppError;

    fn try_from(model: SummaryRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: Uuid::parse_str(&model.id).map_err(AppError::internal)?,
            account_id: Uuid::parse_str(&model.account_id).map_err(AppError::internal)?,
            folder: model.folder,
            uid: model.uid,
            uid_validity: model.uid_validity,
            sender_name: model.sender_name,
            sender_email: model.sender_email,
            subject: model.subject,
            thread_key: model.thread_key,
            preview: model.preview,
            received_at: model.received_at,
            is_read: model.is_read,
            is_starred: model.is_starred,
            attachment_count: model.attachment_count,
            raw_size: model.raw_size,
            is_promotional: model.is_promotional,
        })
    }
}

impl TryFrom<AttachmentMetadataRow> for MessageAttachment {
    type Error = AppError;

    fn try_from(model: AttachmentMetadataRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: Uuid::parse_str(&model.id).map_err(AppError::internal)?,
            filename: model.filename,
            content_type: model.content_type,
            size: model.size,
            available: model.available,
        })
    }
}

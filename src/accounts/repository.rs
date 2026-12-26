use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, IntoActiveModel, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use secrecy::SecretString;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    db::{
        Database,
        entities::{mail_account, message, signature},
    },
    error::AppError,
    security::CredentialVault,
};

use super::{
    AccountIdentityInput, AccountInput, AccountSecrets, ConnectionSecurity, MailAccount,
    ProxyConfig, ProxyKind, PublicProxyConfig, ServerConfig,
};

// Separate from the mailbox lock: sync, send and connection tests can all request
// OAuth credentials and must read the latest rotated token before refreshing it.
pub(super) static CREDENTIAL_LOCKS: std::sync::LazyLock<crate::mail::MailboxLocks> =
    std::sync::LazyLock::new(crate::mail::MailboxLocks::default);

#[derive(Clone)]
pub struct AccountRepository {
    db: Database,
    vault: CredentialVault,
}

impl AccountRepository {
    pub fn new(db: Database, vault: CredentialVault) -> Self {
        Self { db, vault }
    }

    pub async fn list(&self, user_id: Uuid) -> Result<Vec<MailAccount>, AppError> {
        mail_account::Entity::find()
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .order_by_desc(mail_account::Column::IsDefault)
            .order_by_asc(mail_account::Column::CreatedAt)
            .all(self.db.connection())
            .await?
            .into_iter()
            .map(MailAccount::try_from)
            .collect()
    }

    pub async fn list_limited(
        &self,
        user_id: Uuid,
        limit: u64,
    ) -> Result<Vec<MailAccount>, AppError> {
        mail_account::Entity::find()
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .order_by_desc(mail_account::Column::IsDefault)
            .order_by_asc(mail_account::Column::CreatedAt)
            .limit(limit.clamp(1, 200))
            .all(self.db.connection())
            .await?
            .into_iter()
            .map(MailAccount::try_from)
            .collect()
    }

    pub async fn get(&self, user_id: Uuid, id: Uuid) -> Result<MailAccount, AppError> {
        MailAccount::try_from(self.get_model(user_id, id).await?)
    }

    pub async fn get_with_secrets(
        &self,
        user_id: Uuid,
        id: Uuid,
    ) -> Result<(MailAccount, AccountSecrets, ProxyConfig), AppError> {
        let _guard = CREDENTIAL_LOCKS.lock(user_id, id).await;
        let model = self.get_model(user_id, id).await?;
        let mut secrets = AccountSecrets {
            password: self
                .vault
                .open(&model.password_cipher)
                .map_err(AppError::internal)?,
            proxy_password: model
                .proxy_password_cipher
                .as_deref()
                .map(|value| self.vault.open(value).map_err(AppError::internal))
                .transpose()?,
        };
        let proxy = proxy_config(&model, secrets.proxy_password.clone())?;
        let account = MailAccount::try_from(model)?;
        if account.protocol.oauth() {
            let (access, rotated) =
                super::oauth::refresh(account.protocol, &secrets.password).await?;
            if let Some(token) = rotated {
                self.save_refresh(user_id, id, &token).await?;
            }
            secrets.password = access;
        }
        Ok((account, secrets, proxy))
    }

    pub(super) async fn save_refresh(
        &self,
        user_id: Uuid,
        id: Uuid,
        token: &str,
    ) -> Result<(), AppError> {
        let cipher = self.vault.seal(token).map_err(AppError::internal)?;
        mail_account::Entity::update_many()
            .filter(mail_account::Column::Id.eq(id.to_string()))
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .col_expr(
                mail_account::Column::PasswordCipher,
                sea_orm::sea_query::Expr::value(cipher),
            )
            .exec(self.db.connection())
            .await?;
        Ok(())
    }
    pub async fn create(
        &self,
        user_id: Uuid,
        mut input: AccountInput,
    ) -> Result<MailAccount, AppError> {
        input.validate(true)?;
        self.ensure_email_available(user_id, &input.email, None)
            .await?;
        let id = Uuid::new_v4();
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let password_cipher = self
            .vault
            .seal(
                input
                    .password
                    .as_deref()
                    .expect("validated password exists"),
            )
            .map_err(AppError::internal)?;
        let proxy_password_cipher = seal_optional(&self.vault, input.proxy.password.as_deref())?;
        let transaction = self.db.connection().begin().await?;
        let count = mail_account::Entity::find()
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .count(&transaction)
            .await?;
        let is_default = input.is_default || count == 0;
        if is_default {
            clear_default(&transaction, user_id).await?;
        }
        mail_account::ActiveModel {
            id: Set(id.to_string()),
            user_id: Set(Some(user_id.to_string())),
            display_name: Set(input.display_name),
            email: Set(input.email),
            username: Set(input.username),
            password_cipher: Set(password_cipher),
            protocol: Set(input.protocol.as_str().to_owned()),
            auto_sync: Set(input.auto_sync),
            imap_host: Set(input.imap.host),
            imap_port: Set(i32::from(input.imap.port)),
            imap_security: Set(input.imap.security.as_str().to_owned()),
            smtp_host: Set(input.smtp.host),
            smtp_port: Set(i32::from(input.smtp.port)),
            smtp_security: Set(input.smtp.security.as_str().to_owned()),
            proxy_kind: Set(input.proxy.kind.as_str().to_owned()),
            proxy_host: Set(input.proxy.host),
            proxy_port: Set(input.proxy.port.map(i32::from)),
            proxy_username: Set(input.proxy.username),
            proxy_password_cipher: Set(proxy_password_cipher),
            signature_id: Set(None),
            is_default: Set(is_default),
            last_synced_at: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&transaction)
        .await?;
        transaction.commit().await?;
        self.get(user_id, id).await
    }

    pub async fn update(
        &self,
        user_id: Uuid,
        id: Uuid,
        mut input: AccountInput,
    ) -> Result<MailAccount, AppError> {
        input.validate(false)?;
        self.ensure_email_available(user_id, &input.email, Some(id))
            .await?;
        let existing = self.get_model(user_id, id).await?;
        if existing.protocol != input.protocol.as_str() {
            return Err(AppError::Validation(
                "add a separate account to switch protocols".into(),
            ));
        }
        if input.protocol.oauth() && (input.password.is_some() || input.email != existing.email) {
            return Err(AppError::Validation("reconnect using OAuth".into()));
        }
        let mailbox_changed = existing.email != input.email
            || existing.username != input.username
            || existing.imap_host != input.imap.host
            || existing.imap_port != i32::from(input.imap.port)
            || existing.imap_security != input.imap.security.as_str();
        if (mailbox_changed
            || existing.smtp_host != input.smtp.host
            || existing.smtp_port != i32::from(input.smtp.port)
            || existing.smtp_security != input.smtp.security.as_str())
            && input.password.is_none()
        {
            return Err(AppError::Validation(
                "re-enter credentials for the new mail server".into(),
            ));
        }
        if existing.proxy_password_cipher.is_some()
            && input.proxy.kind != ProxyKind::Direct
            && input.proxy.password.is_none()
            && (existing.proxy_host != input.proxy.host
                || existing.proxy_port != input.proxy.port.map(i32::from)
                || existing.proxy_kind != input.proxy.kind.as_str()
                || existing.proxy_username != input.proxy.username)
        {
            return Err(AppError::Validation(
                "re-enter credentials for the new proxy".into(),
            ));
        }
        let password_cipher = match input.password.as_deref() {
            Some(password) => Set(self.vault.seal(password).map_err(AppError::internal)?),
            None => sea_orm::ActiveValue::NotSet,
        };
        let proxy_password_cipher = if input.proxy.kind == ProxyKind::Direct {
            None
        } else {
            match input.proxy.password.as_deref() {
                Some(password) => Some(self.vault.seal(password).map_err(AppError::internal)?),
                None => existing.proxy_password_cipher.clone(),
            }
        };
        let transaction = self.db.connection().begin().await?;
        if input.is_default {
            clear_default(&transaction, user_id).await?;
        }
        let mut active = existing.clone().into_active_model();
        active.display_name = Set(input.display_name);
        active.email = Set(input.email);
        active.username = Set(input.username);
        active.password_cipher = password_cipher;
        active.auto_sync = Set(input.auto_sync);
        if mailbox_changed {
            active.last_synced_at = Set(None);
        }
        active.imap_host = Set(input.imap.host);
        active.imap_port = Set(i32::from(input.imap.port));
        active.imap_security = Set(input.imap.security.as_str().to_owned());
        active.smtp_host = Set(input.smtp.host);
        active.smtp_port = Set(i32::from(input.smtp.port));
        active.smtp_security = Set(input.smtp.security.as_str().to_owned());
        active.proxy_kind = Set(input.proxy.kind.as_str().to_owned());
        active.proxy_host = Set(input.proxy.host);
        active.proxy_port = Set(input.proxy.port.map(i32::from));
        active.proxy_username = Set(input.proxy.username);
        active.proxy_password_cipher = Set(proxy_password_cipher);
        active.is_default = Set(input.is_default);
        active.updated_at = Set(OffsetDateTime::now_utc().unix_timestamp());
        active.update(&transaction).await?;
        if mailbox_changed {
            transaction
                .execute_raw(sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Sqlite,
                    "DELETE FROM remote_ids WHERE account_id=?",
                    [id.to_string().into()],
                ))
                .await?;
            message::Entity::delete_many()
                .filter(message::Column::AccountId.eq(id.to_string()))
                .filter(message::Column::UserId.eq(user_id.to_string()))
                .exec(&transaction)
                .await?;
        }
        if !input.is_default && existing.is_default {
            ensure_default(&transaction, user_id).await?;
        }
        transaction.commit().await?;
        self.get(user_id, id).await
    }

    pub async fn delete(&self, user_id: Uuid, id: Uuid) -> Result<(), AppError> {
        let transaction = self.db.connection().begin().await?;
        let result = mail_account::Entity::delete_many()
            .filter(mail_account::Column::Id.eq(id.to_string()))
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .exec(&transaction)
            .await?;
        if result.rows_affected == 0 {
            return Err(AppError::NotFound);
        }
        ensure_default(&transaction, user_id).await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn update_identity(
        &self,
        user_id: Uuid,
        id: Uuid,
        mut input: AccountIdentityInput,
    ) -> Result<MailAccount, AppError> {
        input.normalize()?;
        if let Some(signature_id) = input.signature_id
            && signature::Entity::find()
                .filter(signature::Column::Id.eq(signature_id.to_string()))
                .filter(signature::Column::UserId.eq(user_id.to_string()))
                .one(self.db.connection())
                .await?
                .is_none()
        {
            return Err(AppError::Validation("signature is invalid".into()));
        }
        let existing = self.get_model(user_id, id).await?;
        let transaction = self.db.connection().begin().await?;
        if input.is_default {
            clear_default(&transaction, user_id).await?;
        }
        let was_default = existing.is_default;
        let mut active = existing.into_active_model();
        active.display_name = Set(input.display_name);
        active.signature_id = Set(input.signature_id.map(|value| value.to_string()));
        active.is_default = Set(input.is_default);
        active.updated_at = Set(OffsetDateTime::now_utc().unix_timestamp());
        active.update(&transaction).await?;
        if was_default && !input.is_default {
            ensure_default(&transaction, user_id).await?;
        }
        transaction.commit().await?;
        self.get(user_id, id).await
    }

    pub async fn mark_synced(
        &self,
        user_id: Uuid,
        id: Uuid,
        timestamp: i64,
    ) -> Result<(), AppError> {
        let model = self.get_model(user_id, id).await?;
        let mut active = model.into_active_model();
        active.last_synced_at = Set(Some(timestamp));
        active.updated_at = Set(timestamp);
        active.update(self.db.connection()).await?;
        Ok(())
    }

    async fn get_model(&self, user_id: Uuid, id: Uuid) -> Result<mail_account::Model, AppError> {
        mail_account::Entity::find()
            .filter(mail_account::Column::Id.eq(id.to_string()))
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .one(self.db.connection())
            .await?
            .ok_or(AppError::NotFound)
    }

    async fn ensure_email_available(
        &self,
        user_id: Uuid,
        email: &str,
        except: Option<Uuid>,
    ) -> Result<(), AppError> {
        let existing = mail_account::Entity::find()
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .filter(mail_account::Column::Email.eq(email))
            .one(self.db.connection())
            .await?;
        if existing.is_some_and(|model| except.is_none_or(|except| model.id != except.to_string()))
        {
            return Err(AppError::Conflict);
        }
        Ok(())
    }
}

impl TryFrom<mail_account::Model> for MailAccount {
    type Error = AppError;

    fn try_from(model: mail_account::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            id: Uuid::parse_str(&model.id).map_err(AppError::internal)?,
            display_name: model.display_name,
            email: model.email,
            username: model.username,
            protocol: model.protocol.parse()?,
            auto_sync: model.auto_sync,
            imap: ServerConfig {
                host: model.imap_host,
                port: model.imap_port as u16,
                security: ConnectionSecurity::parse(&model.imap_security)?,
            },
            smtp: ServerConfig {
                host: model.smtp_host,
                port: model.smtp_port as u16,
                security: ConnectionSecurity::parse(&model.smtp_security)?,
            },
            proxy: PublicProxyConfig {
                kind: ProxyKind::parse(&model.proxy_kind)?,
                host: model.proxy_host,
                port: model.proxy_port.map(|value| value as u16),
                username: model.proxy_username,
                has_password: model.proxy_password_cipher.is_some(),
            },
            signature_id: model
                .signature_id
                .map(|value| Uuid::parse_str(&value).map_err(AppError::internal))
                .transpose()?,
            is_default: model.is_default,
            last_synced_at: model.last_synced_at,
            created_at: model.created_at,
            updated_at: model.updated_at,
            has_password: true,
        })
    }
}

fn proxy_config(
    model: &mail_account::Model,
    password: Option<SecretString>,
) -> Result<ProxyConfig, AppError> {
    Ok(ProxyConfig {
        kind: ProxyKind::parse(&model.proxy_kind)?,
        host: model.proxy_host.clone(),
        port: model.proxy_port.map(|value| value as u16),
        username: model.proxy_username.clone(),
        password,
    })
}

fn seal_optional(vault: &CredentialVault, value: Option<&str>) -> Result<Option<String>, AppError> {
    value
        .filter(|value| !value.is_empty())
        .map(|value| vault.seal(value).map_err(AppError::internal))
        .transpose()
}

async fn clear_default(
    connection: &impl sea_orm::ConnectionTrait,
    user_id: Uuid,
) -> Result<(), AppError> {
    mail_account::Entity::update_many()
        .filter(mail_account::Column::UserId.eq(user_id.to_string()))
        .col_expr(
            mail_account::Column::IsDefault,
            sea_orm::sea_query::Expr::value(false),
        )
        .exec(connection)
        .await?;
    Ok(())
}

async fn ensure_default(
    connection: &impl sea_orm::ConnectionTrait,
    user_id: Uuid,
) -> Result<(), AppError> {
    if mail_account::Entity::find()
        .filter(mail_account::Column::UserId.eq(user_id.to_string()))
        .filter(mail_account::Column::IsDefault.eq(true))
        .count(connection)
        .await?
        == 0
        && let Some(model) = mail_account::Entity::find()
            .filter(mail_account::Column::UserId.eq(user_id.to_string()))
            .order_by_asc(mail_account::Column::CreatedAt)
            .one(connection)
            .await?
    {
        let mut active = model.into_active_model();
        active.is_default = Set(true);
        active.update(connection).await?;
    }
    Ok(())
}

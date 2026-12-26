mod api;
mod model;
mod oauth;
pub use oauth::Authorizations;
mod repository;

pub use api::routes;
pub use model::{
    AccountIdentityInput, AccountInput, AccountSecrets, ConnectionSecurity, MailAccount, Protocol,
    ProxyConfig, ProxyInput, ProxyKind, PublicProxyConfig, ServerConfig,
};
pub use repository::AccountRepository;

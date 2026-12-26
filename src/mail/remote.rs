//! Non-IMAP inboxes share the MIME parser and local identities, not IMAP UIDs.
use super::pop3::Pop;
use crate::accounts::{AccountSecrets, MailAccount, Protocol, ProxyConfig};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Client, RequestBuilder, Response};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

pub const MAX_BYTES: usize = 64 * 1024 * 1024;
const GRAPH: &str = "https://graph.microsoft.com/v1.0/me";
const MAIL: &str = "urn:ietf:params:jmap:mail";

pub struct Item {
    pub key: String,
    pub flags: Option<(bool, bool)>,
    locator: String,
}
pub enum Inbox {
    Pop(Pop),
    Graph(Client),
    Jmap(Jmap),
}
pub struct Jmap {
    http: Client,
    origin: Url,
    api: Url,
    download: String,
    account: String,
    inbox: String,
}

async fn bytes(response: Response, max: usize) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "mail server request rejected"
    );
    let mut r = response;
    let mut data = Vec::new();
    while let Some(chunk) = r.chunk().await? {
        ensure!(data.len() + chunk.len() <= max, "response too large");
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
async fn json_response(request: RequestBuilder) -> Result<Value> {
    Ok(serde_json::from_slice(
        &bytes(request.send().await?, 8 * 1024 * 1024).await?,
    )?)
}
fn http(a: &MailAccount, s: &AccountSecrets) -> Result<Client> {
    use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
    let token = s.password.expose_secret();
    let authorization = match a.protocol {
        Protocol::Exchange => format!("Bearer {token}"),
        Protocol::Jmap => format!(
            "Basic {}",
            STANDARD.encode(format!("{}:{token}", a.username))
        ),
        _ => bail!("not an HTTPS mailbox"),
    };
    let mut headers = HeaderMap::new();
    let mut auth = HeaderValue::from_str(&authorization)?;
    auth.set_sensitive(true);
    headers.insert(AUTHORIZATION, auth);
    Ok(Client::builder()
        .default_headers(headers)
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(45))
        .build()?)
}
// A session document or a nextLink must not send credentials to another origin.
fn endpoint(base: &Url, path: &str) -> Result<Url> {
    let target = base.join(path)?;
    ensure!(
        target.origin() == base.origin()
            && target.username().is_empty()
            && target.password().is_none(),
        "untrusted mail endpoint"
    );
    Ok(target)
}
fn text(v: &Value) -> Result<String> {
    Ok(v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .context("missing mail identifier")?
        .to_owned())
}
fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().context("invalid mail result")
}
fn segment(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}
impl Jmap {
    async fn connect(a: &MailAccount, http: Client) -> Result<Self> {
        let origin = Url::parse(&format!("https://{}:{}/", a.imap.host, a.imap.port))?;
        let session = json_response(http.get(origin.join(".well-known/jmap")?)).await?;
        let account = text(&session["primaryAccounts"][MAIL])?;
        let api = endpoint(&origin, &text(&session["apiUrl"])?)?;
        let download = text(&session["downloadUrl"])?;
        endpoint(&origin, &download)?;
        let mut server = Self {
            origin,
            http,
            api,
            download,
            account,
            inbox: String::new(),
        };
        let result = server
            .call("Mailbox/query", json!({"filter":{"role":"inbox"}}))
            .await?;
        server.inbox = text(&result["ids"][0])?;
        Ok(server)
    }
    async fn call(&self, method: &str, mut args: Value) -> Result<Value> {
        args["accountId"] = json!(self.account);
        let mut result = json_response(self.http.post(self.api.clone()).json(
            &json!({"using":["urn:ietf:params:jmap:core",MAIL],"methodCalls":[[method,args,"c"]]}),
        ))
        .await?;
        let reply = &mut result["methodResponses"][0];
        ensure!(reply[0] == method && reply[2] == "c", "JMAP method failed");
        Ok(reply[1].take())
    }
    async fn list(&self, limit: usize) -> Result<Vec<Item>> {
        let mut items = vec![];
        let mut pos = 0;
        while pos < limit {
            let size = (limit - pos).min(50);
            let result = self
                .call(
                    "Email/query",
                    json!({
                        "filter":{"inMailbox":self.inbox}, "position":pos,"limit":size,
                        "sort":[{"property":"receivedAt","isAscending":false}]
                    }),
                )
                .await?;
            let ids = array(&result["ids"])?;
            if ids.is_empty() {
                break;
            }
            pos += ids.len();
            let got = self
                .call(
                    "Email/get",
                    json!({"ids":ids,"properties":["id","blobId","keywords"]}),
                )
                .await?;
            for obj in array(&got["list"])? {
                let kw = &obj["keywords"];
                items.push(Item {
                    key: text(&obj["id"])?,
                    locator: text(&obj["blobId"])?,
                    flags: Some((kw["$seen"] == true, kw["$flagged"] == true)),
                });
            }
            if result["total"].as_u64().is_some_and(|n| pos as u64 >= n) {
                break;
            }
        }
        Ok(items)
    }
}
impl Inbox {
    pub async fn connect(a: &MailAccount, s: &AccountSecrets, p: &ProxyConfig) -> Result<Self> {
        Ok(match a.protocol {
            Protocol::Pop3 => Self::Pop(Pop::login(a, s, p).await?),
            Protocol::Jmap => Self::Jmap(Jmap::connect(a, http(a, s)?).await?),
            Protocol::Exchange => Self::Graph(http(a, s)?),
            _ => bail!("unsupported mailbox"),
        })
    }
    pub async fn list(&mut self, limit: Option<u32>) -> Result<Vec<Item>> {
        let limit = limit.unwrap_or(1_000_000) as usize;
        match self {
            Self::Pop(p) => Ok(p
                .list()
                .await?
                .into_iter()
                .take(limit)
                .map(|(key, n)| Item {
                    key,
                    flags: None,
                    locator: n.to_string(),
                })
                .collect()),
            Self::Jmap(j) => j.list(limit).await,
            Self::Graph(client) => {
                let mut items = vec![];
                let base = Url::parse(GRAPH)?;
                let mut url = Url::parse(&format!(
                    "{GRAPH}/mailFolders/inbox/messages?$select=id,isRead,flag&$orderby=receivedDateTime%20desc&$top={}",
                    limit.min(100)
                ))?;
                loop {
                    let page =
                        json_response(client.get(url).header("Prefer", "IdType=\"ImmutableId\""))
                            .await?;
                    let messages = array(&page["value"])?;
                    for m in messages.iter().take(limit - items.len()) {
                        items.push(Item {
                            key: text(&m["id"])?,
                            locator: String::new(),
                            flags: Some((
                                m["isRead"] == true,
                                m["flag"]["flagStatus"] == "flagged",
                            )),
                        });
                    }
                    if items.len() >= limit || messages.is_empty() {
                        break;
                    }
                    let Some(next) = page["@odata.nextLink"].as_str() else {
                        break;
                    };
                    url = endpoint(&base, next)?;
                }
                Ok(items)
            }
        }
    }
    pub async fn body(&mut self, item: &Item) -> Result<Vec<u8>> {
        let request = match self {
            Self::Pop(p) => return p.retrieve(item.locator.parse()?).await,
            Self::Graph(c) => c.get(format!("{GRAPH}/messages/{}/$value", segment(&item.key))),
            Self::Jmap(j) => {
                let path = j
                    .download
                    .replace("{accountId}", &segment(&j.account))
                    .replace("{blobId}", &segment(&item.locator))
                    .replace("{type}", "message%2Frfc822")
                    .replace("{name}", "message.eml");
                j.http.get(endpoint(&j.origin, &path)?)
            }
        };
        bytes(request.send().await?, MAX_BYTES).await
    }
    pub async fn flags(&mut self, id: &str, read: Option<bool>, star: Option<bool>) -> Result<()> {
        let mut patch = json!({});
        match self {
            Self::Pop(_) => {}
            Self::Graph(c) => {
                if let Some(r) = read {
                    patch["isRead"] = json!(r);
                }
                if let Some(s) = star {
                    patch["flag"] = json!({"flagStatus":if s{"flagged"}else{"notFlagged"}});
                }
                ensure!(
                    c.patch(format!("{GRAPH}/messages/{}", segment(id)))
                        .json(&patch)
                        .send()
                        .await?
                        .status()
                        .is_success(),
                    "Exchange update failed"
                );
            }
            Self::Jmap(j) => {
                for (field, value) in [("keywords/$seen", read), ("keywords/$flagged", star)] {
                    if let Some(set) = value {
                        patch[field] = if set { Value::Bool(true) } else { Value::Null };
                    }
                }
                let r = j.call("Email/set", json!({"update":{(id):patch}})).await?;
                ensure!(r["updated"].get(id).is_some(), "JMAP update failed");
            }
        }
        Ok(())
    }
    pub async fn finish(&mut self) -> Result<()> {
        if let Self::Pop(p) = self {
            p.quit().await?;
        }
        Ok(())
    }
}
pub async fn submit(a: &MailAccount, s: &AccountSecrets, mime: &[u8]) -> Result<()> {
    let response = http(a, s)?
        .post(format!("{GRAPH}/sendMail"))
        .header("Content-Type", "text/plain")
        .body(STANDARD.encode(mime))
        .send()
        .await?;
    ensure!(
        response.status() == reqwest::StatusCode::ACCEPTED,
        "Exchange rejected message"
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_follow_foreign_mail_urls() {
        let base = Url::parse("https://mail.example.org").unwrap();
        assert!(endpoint(&base, "/api").is_ok());
        for p in [
            "//example.org/",
            "http://mail.example.org/",
            "https://mail.example.org:1234/",
            "https://user@mail.example.org/",
        ] {
            assert!(endpoint(&base, p).is_err());
        }
    }
}

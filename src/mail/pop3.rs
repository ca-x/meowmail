//! RFC 1939. Never issue DELE; sequence numbers are only valid inside this connection.
use super::{BoxStream, connect_via_proxy, tls};
use crate::accounts::{AccountSecrets, ConnectionSecurity, MailAccount, ProxyConfig};
use anyhow::{Context, Result, ensure};
use secrecy::ExposeSecret;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub struct Pop(BufReader<BoxStream>);
impl Pop {
    pub async fn login(a: &MailAccount, s: &AccountSecrets, p: &ProxyConfig) -> Result<Self> {
        let host = &a.imap.host;
        let stream = connect_via_proxy(host, a.imap.port, p).await?;
        let mut client = match a.imap.security {
            ConnectionSecurity::Tls => {
                let mut c = Self(BufReader::new(tls::wrap(stream, host).await?));
                c.ok().await?;
                c
            }
            ConnectionSecurity::Starttls => {
                let mut c = Self(BufReader::new(stream));
                c.ok().await?;
                c.command("STLS").await?;
                Self(BufReader::new(tls::wrap(c.0.into_inner(), host).await?))
            }
        };
        client
            .command(&format!("USER {}", a.username))
            .await
            .context("POP3 authentication failed")?;
        client
            .command(&format!("PASS {}", s.password.expose_secret()))
            .await
            .context("POP3 authentication failed")?;
        Ok(client)
    }
    async fn line(&mut self) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        (&mut self.0)
            .take(64 * 1024)
            .read_until(b'\n', &mut buf)
            .await?;
        ensure!(buf.ends_with(b"\r\n"), "incomplete POP3 response");
        Ok(buf)
    }
    async fn ok(&mut self) -> Result<()> {
        let status = self.line().await?;
        ensure!(
            status.starts_with(b"+OK ") || status == b"+OK\r\n",
            "POP3 command rejected"
        );
        Ok(())
    }
    async fn command(&mut self, cmd: &str) -> Result<()> {
        ensure!(!cmd.contains(['\r', '\n']), "invalid POP3 command");
        self.0.write_all(format!("{cmd}\r\n").as_bytes()).await?;
        self.ok().await
    }
    pub async fn list(&mut self) -> Result<Vec<(String, u32)>> {
        self.command("UIDL").await?;
        let mut ids = Vec::new();
        loop {
            let line = self.line().await?;
            if line == b".\r\n" {
                break;
            }
            let (n, id) = std::str::from_utf8(&line)?
                .trim_end()
                .split_once(' ')
                .context("missing UIDL")?;
            ensure!(
                !id.is_empty()
                    && id.len() <= 70
                    && id.bytes().all(|b| b.is_ascii_graphic())
                    && ids.len() < 1_000_000,
                "invalid UIDL"
            );
            ids.push((id.to_owned(), n.parse()?));
        }
        ids.sort_unstable_by_key(|(_, n)| std::cmp::Reverse(*n));
        Ok(ids)
    }
    pub async fn retrieve(&mut self, seq: u32) -> Result<Vec<u8>> {
        self.command(&format!("RETR {seq}")).await?;
        let mut bytes = Vec::new();
        loop {
            let line = self.line().await?;
            if line == b".\r\n" {
                break;
            }
            ensure!(
                bytes.len() + line.len() <= super::remote::MAX_BYTES,
                "POP message too large"
            );
            bytes.extend_from_slice(line.strip_prefix(b".").unwrap_or(&line));
        }
        Ok(bytes)
    }
    pub async fn quit(&mut self) -> Result<()> {
        self.command("QUIT").await
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn retr_uses_session_number_and_unstuffs_dot() {
        let (client, server) = tokio::io::duplex(4096);
        let mut pop = Pop(BufReader::new(Box::new(client)));
        let task = tokio::spawn(async move {
            let mut io = BufReader::new(server);
            for (expected, response) in [
                ("UIDL", "1 first\r\n7 stable\r\n.\r\n"),
                ("RETR 7", "Subject: example\r\n\r\n..text\r\n.\r\n"),
                ("QUIT", ""),
            ] {
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                assert_eq!(line.trim_end(), expected);
                io.write_all(format!("+OK\r\n{response}").as_bytes())
                    .await
                    .unwrap();
            }
        });
        assert_eq!(pop.list().await.unwrap()[0], ("stable".to_owned(), 7));
        assert_eq!(
            pop.retrieve(7).await.unwrap(),
            b"Subject: example\r\n\r\n.text\r\n"
        );
        pop.quit().await.unwrap();
        task.await.unwrap();
    }
}

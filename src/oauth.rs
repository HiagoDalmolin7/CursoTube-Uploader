use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use reqwest::blocking::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use url::Url;

#[derive(Deserialize)]
struct DesktopFile {
    installed: Desktop,
}
#[derive(Deserialize)]
struct Desktop {
    client_id: String,
    client_secret: String,
}
#[derive(Deserialize)]
struct Token {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
}
pub struct Session {
    desktop: Desktop,
    token: Token,
    expiry: Instant,
}
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

fn random() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}
fn exchange(http: &Client, form: &[(&str, &str)]) -> Result<Token> {
    let response = http
        .post(TOKEN_URL)
        .form(form)
        .send()
        .map_err(|_| anyhow!("Falha na conexão HTTPS com o Google."))?;
    if !response.status().is_success() {
        let status = response.status();
        let reason = response
            .json::<serde_json::Value>()
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned));
        bail!(
            "Google OAuth HTTP {status} — {}",
            reason.as_deref().unwrap_or("autorização recusada")
        );
    }
    Ok(response.json()?)
}
impl Session {
    pub fn bearer(&mut self, http: &Client) -> Result<&str> {
        if Instant::now() >= self.expiry {
            let refresh = self
                .token
                .refresh_token
                .as_deref()
                .context("A sessão expirou. Conecte novamente.")?;
            let mut token = exchange(
                http,
                &[
                    ("client_id", &self.desktop.client_id),
                    ("client_secret", &self.desktop.client_secret),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                ],
            )?;
            if token.refresh_token.is_none() {
                token.refresh_token = self.token.refresh_token.take();
            }
            self.expiry = Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(60));
            self.token = token;
        }
        Ok(&self.token.access_token)
    }
}
pub fn connect(
    http: &Client,
    path: &Path,
    cancel: &AtomicBool,
    show: impl FnOnce(String),
) -> Result<Session> {
    let desktop = serde_json::from_slice::<DesktopFile>(&fs::read(path)?)
        .context("Selecione o JSON de um cliente OAuth do tipo App para computador.")?
        .installed;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let redirect = format!("http://127.0.0.1:{}/oauth", listener.local_addr()?.port());
    let verifier = random();
    let state = random();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut auth = Url::parse("https://accounts.google.com/o/oauth2/v2/auth")?;
    auth.query_pairs_mut().extend_pairs([
        ("client_id", desktop.client_id.as_str()),
        ("redirect_uri", &redirect),
        ("response_type", "code"),
        ("access_type", "offline"),
        ("prompt", "select_account consent"),
        ("scope", "https://www.googleapis.com/auth/youtube.force-ssl"),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    show(auth.to_string());
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("Conexão cancelada.");
        }
        if Instant::now() >= deadline {
            bail!("Tempo de conexão esgotado (3 minutos).");
        }
        let (mut stream, _) = match listener.accept() {
            Ok(value) => value,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(60));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_read_timeout(Some(Duration::from_millis(500)))?;
        stream.set_write_timeout(Some(Duration::from_millis(500)))?;
        let mut line = Vec::new();
        let mut reader = BufReader::new(&stream).take(8192);
        if reader.read_until(b'\n', &mut line).is_err() {
            continue;
        }
        let Ok(line) = std::str::from_utf8(&line) else {
            continue;
        };
        let mut words = line.split_whitespace();
        if words.next() != Some("GET") {
            continue;
        }
        let Some(target) = words.next().filter(|t| t.starts_with("/oauth?")) else {
            continue;
        };
        let Ok(callback) = Url::parse(&format!("http://127.0.0.1{target}")) else {
            continue;
        };
        let pairs: std::collections::HashMap<_, _> = callback.query_pairs().collect();
        if pairs.get("state").map(|s| s.as_ref()) != Some(state.as_str()) {
            let _ = stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            continue;
        }
        let body = "Retorno recebido. Volte ao CursoTube Uploader.";
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
        if cancel.load(Ordering::Relaxed) {
            bail!("Conexão cancelada.");
        }
        let code = pairs
            .get("code")
            .context("A conta não concedeu a autorização.")?;
        let token = exchange(
            http,
            &[
                ("client_id", &desktop.client_id),
                ("client_secret", &desktop.client_secret),
                ("code", code.as_ref()),
                ("code_verifier", &verifier),
                ("redirect_uri", &redirect),
                ("grant_type", "authorization_code"),
            ],
        )?;
        if cancel.load(Ordering::Relaxed) {
            bail!("Conexão cancelada.");
        }
        let expiry = Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(60));
        return Ok(Session {
            desktop,
            token,
            expiry,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canceled_connection_never_exchanges_a_token() {
        let path = tempfile::NamedTempFile::new().unwrap();
        fs::write(
            path.path(),
            r#"{"installed":{"client_id":"test","client_secret":"test"}}"#,
        )
        .unwrap();
        let cancel = AtomicBool::new(true);
        let start = Instant::now();
        let error = connect(&Client::new(), path.path(), &cancel, |url| {
            let url = Url::parse(&url).unwrap();
            let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(pairs["code_challenge_method"], "S256");
            assert_ne!(pairs["state"], pairs["code_challenge"]);
            assert!(pairs["redirect_uri"].starts_with("http://127.0.0.1:"));
        })
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "Conexão cancelada.");
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

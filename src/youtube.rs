use crate::{
    model::{self, History, Record},
    oauth::Session,
};
use anyhow::{anyhow, bail, Context, Result};
use reqwest::{
    blocking::{Client, Response},
    Method, StatusCode,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use url::Url;

const API: &str = "https://www.googleapis.com/youtube/v3";
const UPLOAD: &str = "https://www.googleapis.com/upload/youtube/v3/videos";
const CHUNK: u64 = 8 * 1024 * 1024;
const FILE_LIMIT: u64 = 256 * 1024 * 1024 * 1024;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub id: String,
    pub title: String,
    pub uploads: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playlist {
    pub id: String,
    pub title: String,
    pub description: String,
    pub privacy: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub video: String,
    pub title: String,
    pub position: usize,
}

pub struct Youtube {
    http: Client,
    session: Session,
}
#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    items: Vec<Value>,
    #[serde(rename = "nextPageToken")]
    next: Option<String>,
}
fn required(value: &Value, field: &str) -> Result<String> {
    value
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("Resposta do YouTube sem {field}."))
}
fn api_error(response: Response) -> anyhow::Error {
    let status = response.status();
    let value = response.json::<Value>().unwrap_or_default();
    let reason = value["error"]["errors"][0]["reason"].as_str().unwrap_or("");
    let message = value["error"]["message"]
        .as_str()
        .unwrap_or("Falha na solicitação.");
    let hint = match reason {
        "quotaExceeded" | "dailyLimitExceeded" => {
            " Cota da API esgotada. Volte após a renovação da cota."
        }
        "rateLimitExceeded" | "userRateLimitExceeded" => " Aguarde e tente novamente.",
        "uploadLimitExceeded" => " O canal atingiu seu limite de envios.",
        "accessNotConfigured" | "serviceDisabled" => {
            " Ative a YouTube Data API v3 no projeto do JSON."
        }
        "manualSortRequired" => " Configure a ordem da playlist como manual no YouTube.",
        _ => "",
    };
    anyhow!("YouTube HTTP {status} {reason} — {message}{hint}")
}
fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("Operação cancelada. Atualize a lista para verificar as alterações já aplicadas.");
    }
    Ok(())
}
fn checked(response: Response) -> Result<Response> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(api_error(response))
    }
}
impl Youtube {
    pub fn new(http: Client, session: Session) -> Self {
        Self { http, session }
    }
    fn call(
        &mut self,
        method: Method,
        resource: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Response> {
        let mut request = self
            .http
            .request(method, format!("{API}/{resource}"))
            .bearer_auth(self.session.bearer(&self.http)?)
            .query(query);
        if let Some(body) = body {
            request = request.json(&body);
        }
        checked(request.send().map_err(|_| {
            anyhow!("Falha de conexão com o YouTube. Atualize a lista antes de repetir alterações.")
        })?)
    }
    fn pages(
        &mut self,
        resource: &str,
        query: &[(&str, &str)],
        cancel: &AtomicBool,
    ) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        let mut next = None::<String>;
        let mut seen = HashSet::new();
        loop {
            check(cancel)?;
            let mut params = query.to_vec();
            params.push(("maxResults", "50"));
            if let Some(token) = next.as_deref() {
                params.push(("pageToken", token));
            }
            let page: Page = self.call(Method::GET, resource, &params, None)?.json()?;
            items.extend(page.items);
            match page.next {
                Some(token) if seen.len() < 200 && seen.insert(token.clone()) => next = Some(token),
                Some(_) => bail!("Limite de paginação atingido ou resposta repetida."),
                None => return Ok(items),
            }
        }
    }
    pub fn channels(&mut self, cancel: &AtomicBool) -> Result<Vec<Channel>> {
        self.pages(
            "channels",
            &[("part", "snippet,contentDetails"), ("mine", "true")],
            cancel,
        )?
        .into_iter()
        .map(|v| {
            Ok(Channel {
                id: required(&v["id"], "ID do canal")?,
                title: required(&v["snippet"]["title"], "título")?,
                uploads: required(
                    &v["contentDetails"]["relatedPlaylists"]["uploads"],
                    "playlist de envios",
                )?,
            })
        })
        .collect()
    }
    pub fn playlists(&mut self, channel: &str, cancel: &AtomicBool) -> Result<Vec<Playlist>> {
        let mut list: Vec<_> = self
            .pages(
                "playlists",
                &[("part", "snippet,status"), ("mine", "true")],
                cancel,
            )?
            .into_iter()
            .filter(|v| model::owned_by(channel, v["snippet"]["channelId"].as_str()))
            .map(|v| {
                Ok(Playlist {
                    id: required(&v["id"], "ID da playlist")?,
                    title: required(&v["snippet"]["title"], "título")?,
                    description: v["snippet"]["description"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    privacy: required(&v["status"]["privacyStatus"], "visibilidade")?,
                })
            })
            .collect::<Result<_>>()?;
        list.sort_by_cached_key(|p| p.title.to_lowercase());
        Ok(list)
    }
    pub fn save_playlist(
        &mut self,
        id: Option<&str>,
        title: &str,
        description: &str,
        privacy: &str,
    ) -> Result<String> {
        if title.trim().is_empty()
            || title.chars().count() > 150
            || description.chars().count() > 5000
        {
            bail!(
                "Informe um título de até 150 caracteres e uma descrição de até 5.000 caracteres."
            );
        }
        let mut body = json!({"snippet":{"title":title.trim(),"description":description},"status":{"privacyStatus":privacy}});
        let method = if let Some(id) = id {
            body["id"] = json!(id);
            Method::PUT
        } else {
            Method::POST
        };
        let value: Value = self
            .call(
                method,
                "playlists",
                &[("part", "snippet,status")],
                Some(body),
            )?
            .json()?;
        required(&value["id"], "ID da playlist")
    }
    pub fn items(&mut self, playlist: &str, cancel: &AtomicBool) -> Result<Vec<Item>> {
        let mut items = self
            .pages(
                "playlistItems",
                &[("part", "snippet,contentDetails"), ("playlistId", playlist)],
                cancel,
            )?
            .into_iter()
            .map(|v| {
                Ok(Item {
                    id: required(&v["id"], "ID do item")?,
                    video: required(&v["contentDetails"]["videoId"], "ID do vídeo")?,
                    title: v["snippet"]["title"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    position: v["snippet"]["position"]
                        .as_u64()
                        .context("Posição ausente na playlist.")?
                        as usize,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        items.sort_by_key(|i| i.position);
        Ok(items)
    }
    pub fn video(&mut self, channel: &str, id: &str) -> Result<Value> {
        let page: Page = self
            .call(
                Method::GET,
                "videos",
                &[("part", "snippet,status"), ("id", id)],
                None,
            )?
            .json()?;
        page.items
            .into_iter()
            .find(|v| {
                v["id"].as_str() == Some(id)
                    && model::owned_by(channel, v["snippet"]["channelId"].as_str())
            })
            .context("O vídeo está indisponível ou pertence a outro canal.")
    }
    pub fn update_video(
        &mut self,
        channel: &str,
        original: &crate::video::VideoEdit,
        edit: &crate::video::VideoEdit,
    ) -> Result<crate::video::VideoEdit> {
        let current = self.video(channel, &original.id)?;
        if &crate::video::VideoEdit::from_resource(&current)? != original {
            bail!(
                "Os detalhes do vídeo mudaram no YouTube. Feche e abra o editor para atualizá-los."
            );
        }
        let Some((parts, body)) = edit.update_body(original, &current)? else {
            return Ok(edit.clone());
        };
        let response: Value = self
            .call(Method::PUT, "videos", &[("part", &parts)], Some(body))?
            .json()?;
        let mut updated = current;
        for part in parts.split(',') {
            updated[part] = response[part].clone();
        }
        crate::video::VideoEdit::from_resource(&updated)
    }
    pub fn add(&mut self, playlist: &str, video: &str) -> Result<()> {
        let body = json!({"snippet":{"playlistId":playlist,"resourceId":{"kind":"youtube#video","videoId":video}}});
        self.call(
            Method::POST,
            "playlistItems",
            &[("part", "snippet")],
            Some(body),
        )?;
        Ok(())
    }
    pub fn remove(&mut self, items: &[Item], cancel: &AtomicBool) -> Result<()> {
        for (index, item) in items.iter().enumerate() {
            check(cancel)?;
            self.call(Method::DELETE, "playlistItems", &[("id", &item.id)], None)
                .with_context(|| {
                    format!("{index} de {} itens removidos da playlist.", items.len())
                })?;
        }
        Ok(())
    }
    pub fn delete_owned(
        &mut self,
        channel: &str,
        items: &[Item],
        cancel: &AtomicBool,
    ) -> Result<()> {
        let ids: Vec<_> = items
            .iter()
            .map(|i| i.video.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        for chunk in ids.chunks(50) {
            check(cancel)?;
            let joined = chunk.join(",");
            let page: Page = self
                .call(
                    Method::GET,
                    "videos",
                    &[("part", "snippet"), ("id", &joined)],
                    None,
                )?
                .json()?;
            let owned: HashSet<_> = page
                .items
                .iter()
                .filter(|v| model::owned_by(channel, v["snippet"]["channelId"].as_str()))
                .filter_map(|v| v["id"].as_str())
                .collect();
            if chunk.iter().any(|id| !owned.contains(id)) {
                bail!("A propriedade de todos os vídeos precisa ser confirmada. Nenhum vídeo foi excluído.");
            }
        }
        for (index, id) in ids.iter().enumerate() {
            check(cancel)?;
            self.call(Method::DELETE, "videos", &[("id", id)], None)
                .with_context(|| {
                    format!("{index} de {} vídeos excluídos permanentemente.", ids.len())
                })?;
        }
        Ok(())
    }
    pub fn reorder(
        &mut self,
        playlist: &str,
        original: &[Item],
        desired: &[Item],
        cancel: &AtomicBool,
    ) -> Result<()> {
        let mut current = self.items(playlist, cancel)?;
        if current != original {
            bail!("A playlist mudou. Atualize a prévia antes de salvar.");
        }
        for (position, item) in desired.iter().enumerate() {
            if current[position].id == item.id {
                continue;
            }
            check(cancel)?;
            let previous = current
                .iter()
                .position(|i| i.id == item.id)
                .context("Item ausente.")?;
            let body = json!({"id":item.id,"snippet":{"playlistId":playlist,"position":position,"resourceId":{"kind":"youtube#video","videoId":item.video}}});
            self.call(
                Method::PUT,
                "playlistItems",
                &[("part", "snippet")],
                Some(body),
            )
            .context("A ordem pode ter sido aplicada parcialmente.")?;
            let moved = current.remove(previous);
            current.insert(position, moved);
        }
        Ok(())
    }
    pub fn upload(
        &mut self,
        path: &Path,
        history: &mut History,
        metadata: Value,
        cancel: &AtomicBool,
        progress: impl Fn(u64, u64),
    ) -> Result<String> {
        let mut file = File::open(path)?;
        let before = file.metadata()?;
        let length = before.len();
        if length == 0 || length > FILE_LIMIT {
            bail!("O vídeo deve ter entre 1 byte e 256 GiB.");
        }
        let hash = model::hash_file(&mut file, cancel)?;
        if changed(&file, &before)? {
            bail!("O arquivo mudou enquanto era lido.");
        }
        let (session, resumed) = match history.get(&hash) {
            Some(Record::Uploaded(id)) => return Ok(id),
            Some(Record::Pending(session)) => (session, true),
            None => {
                check(cancel)?;
                let response = checked(
                    self.http
                        .post(UPLOAD)
                        .bearer_auth(self.session.bearer(&self.http)?)
                        .query(&[("part", "snippet,status"), ("uploadType", "resumable")])
                        .header("X-Upload-Content-Length", length)
                        .header("X-Upload-Content-Type", "application/octet-stream")
                        .json(&metadata)
                        .send()
                        .map_err(|_| anyhow!("Não foi possível iniciar a sessão de envio."))?,
                )?;
                let session = response
                    .headers()
                    .get("Location")
                    .context("Sessão de envio ausente.")?
                    .to_str()?
                    .to_owned();
                session_url(&session)?;
                history.put(hash.clone(), Record::Pending(session.clone()))?;
                (session, false)
            }
        };
        session_url(&session)?;
        let mut offset = 0;
        let mut probe = resumed;
        let mut retries = 0;
        loop {
            check(cancel)?;
            if changed(&file, &before)? {
                bail!("O arquivo mudou durante o envio.");
            }
            let (range, body) = if probe {
                (format!("bytes */{length}"), Vec::new())
            } else {
                let count = CHUNK.min(length - offset);
                file.seek(SeekFrom::Start(offset))?;
                let mut body = vec![0; count as usize];
                file.read_exact(&mut body)?;
                (
                    format!("bytes {offset}-{}/{length}", offset + count - 1),
                    body,
                )
            };
            let result = self
                .http
                .put(&session)
                .bearer_auth(self.session.bearer(&self.http)?)
                .timeout(Duration::from_secs(90))
                .header("Content-Type", "application/octet-stream")
                .header("Content-Length", body.len())
                .header("Content-Range", range)
                .body(body)
                .send();
            let retry = match result {
                Ok(response) if response.status().is_success() => {
                    let value: Value = response.json()?;
                    let id = required(&value["id"], "ID do vídeo enviado")?;
                    history.put(hash, Record::Uploaded(id.clone()))?;
                    progress(length, length);
                    return Ok(id);
                }
                Ok(response) if response.status().as_u16() == 308 => {
                    let next = next_offset(response.headers().get("Range").map(|v| v.to_str()).transpose()?, length)?;
                    if probe || next > offset {
                        offset = next;
                        progress(offset, length);
                        probe = false;
                        continue;
                    }
                    0
                }
                Ok(response) if matches!(response.status(), StatusCode::NOT_FOUND | StatusCode::GONE) =>
                    bail!("A sessão expirou. Confira o YouTube Studio antes de limpar este registro no histórico para evitar duplicação."),
                Ok(response) if response.status().is_server_error() || response.status().as_u16() == 429 =>
                    response.headers().get("Retry-After").and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
                Ok(response) => return Err(api_error(response)),
                Err(_) => 0,
            };
            retries += 1;
            if retries > 5 {
                bail!("O envio foi interrompido. Execute o lote novamente para retomar.");
            }
            for _ in 0..(retry.max(1 << retries).min(60) * 4) {
                check(cancel)?;
                thread::sleep(Duration::from_millis(250));
            }
            probe = true;
        }
    }
}
fn changed(file: &File, before: &std::fs::Metadata) -> Result<bool> {
    let current = file.metadata()?;
    Ok(current.len() != before.len() || current.modified()? != before.modified()?)
}
fn session_url(value: &str) -> Result<()> {
    let url = Url::parse(value).map_err(|_| anyhow!("Endereço inválido para retomar o envio."))?;
    if url.scheme() != "https"
        || url.host_str() != Some("www.googleapis.com")
        || url.path() != "/upload/youtube/v3/videos"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        bail!("Endereço inesperado para retomar o envio.");
    }
    Ok(())
}
fn next_offset(range: Option<&str>, length: u64) -> Result<u64> {
    let Some(range) = range else {
        return Ok(0);
    };
    range
        .strip_prefix("bytes=0-")
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(|n| n.checked_add(1))
        .filter(|n| *n < length)
        .context("Intervalo inválido retornado na retomada.")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_google_upload_sessions() {
        assert!(
            session_url("https://www.googleapis.com/upload/youtube/v3/videos?upload_id=abc")
                .is_ok()
        );
        assert!(
            session_url("https://www.googleapis.com.example/upload/youtube/v3/videos").is_err()
        );
    }
    #[test]
    fn interprets_resume_offsets() {
        assert_eq!(next_offset(None, 1000).unwrap(), 0);
        assert_eq!(next_offset(Some("bytes=0-255"), 1000).unwrap(), 256);
        assert!(next_offset(Some("bytes=0-999"), 1000).is_err());
    }
}

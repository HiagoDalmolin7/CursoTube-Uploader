use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

#[derive(Clone, PartialEq, Eq)]
pub struct VideoEdit {
    pub id: String,
    pub title: String,
    pub description: String,
    pub tags: String,
    pub privacy: String,
    pub kids: Option<bool>,
    pub embeddable: Option<bool>,
    pub synthetic: Option<bool>,
    pub scheduled: bool,
}
const STATUS_FIELDS: &[&str] = &[
    "privacyStatus",
    "embeddable",
    "license",
    "publicStatsViewable",
    "publishAt",
];
impl VideoEdit {
    pub fn from_resource(resource: &Value) -> Result<Self> {
        let snippet = &resource["snippet"];
        let status = &resource["status"];
        let tags = snippet["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Self {
            id: resource["id"]
                .as_str()
                .context("ID de vídeo ausente.")?
                .into(),
            title: snippet["title"]
                .as_str()
                .context("Título do vídeo ausente.")?
                .into(),
            description: snippet["description"].as_str().unwrap_or_default().into(),
            tags,
            privacy: status["privacyStatus"]
                .as_str()
                .context("Visibilidade ausente.")?
                .into(),
            kids: status["selfDeclaredMadeForKids"].as_bool(),
            embeddable: status["embeddable"].as_bool(),
            synthetic: status["containsSyntheticMedia"].as_bool(),
            scheduled: status["publishAt"].is_string(),
        })
    }
    pub fn update_body(&self, original: &Self, current: &Value) -> Result<Option<(String, Value)>> {
        let mut body = json!({"id":original.id});
        let mut parts = Vec::new();
        if self.title != original.title
            || self.description != original.description
            || self.tags != original.tags
        {
            let title = self.title.trim();
            if title.is_empty()
                || title.chars().count() > 100
                || self.description.len() > 5000
                || title.contains(['<', '>'])
                || self.description.contains(['<', '>'])
            {
                bail!("Use um título de até 100 caracteres e uma descrição de até 5.000 bytes. Evite < e >.");
            }
            let tags: Vec<_> = self
                .tags
                .lines()
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .collect();
            let tag_length = tags
                .iter()
                .map(|tag| tag.chars().count() + if tag.contains(' ') { 2 } else { 0 })
                .sum::<usize>()
                + tags.len().saturating_sub(1);
            if tag_length > 500 {
                bail!("As tags ultrapassam o limite de 500 caracteres do YouTube.");
            }
            body["snippet"] = json!({"title":title, "description":self.description, "tags":tags,
                "categoryId":current["snippet"]["categoryId"].as_str().context("Categoria do vídeo ausente.")?});
            for key in ["defaultLanguage", "defaultAudioLanguage"] {
                if !current["snippet"][key].is_null() {
                    body["snippet"][key] = current["snippet"][key].clone();
                }
            }
            parts.push("snippet");
        }
        if self.privacy != original.privacy
            || self.kids != original.kids
            || self.embeddable != original.embeddable
            || self.synthetic != original.synthetic
        {
            if original.scheduled && self.privacy != original.privacy {
                bail!("Gerencie a visibilidade de vídeos agendados no YouTube Studio.");
            }
            let mut status = json!({});
            for &key in STATUS_FIELDS {
                if !current["status"][key].is_null() {
                    status[key] = current["status"][key].clone();
                }
            }
            if self.privacy != original.privacy {
                status["privacyStatus"] = json!(self.privacy);
            }
            for (key, value, before) in [
                ("selfDeclaredMadeForKids", self.kids, original.kids),
                ("embeddable", self.embeddable, original.embeddable),
                ("containsSyntheticMedia", self.synthetic, original.synthetic),
            ] {
                if value != before {
                    status[key] =
                        json!(value.context("Selecione Sim ou Não para alterar a declaração.")?);
                }
            }
            body["status"] = status;
            parts.push("status");
        }
        Ok((!parts.is_empty()).then(|| (parts.join(","), body)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn resource() -> Value {
        json!({"id":"video", "snippet":{"title":"Original","categoryId":"22","defaultLanguage":"pt"},
            "status":{"privacyStatus":"private","license":"youtube","embeddable":true,"publishAt":"2031-01-01T12:00:00Z"}})
    }
    #[test]
    fn title_edit_preserves_category_and_language_without_sending_status() {
        let resource = resource();
        let original = VideoEdit::from_resource(&resource).unwrap();
        let mut edit = original.clone();
        edit.title = "Revisado".into();
        let (parts, body) = edit.update_body(&original, &resource).unwrap().unwrap();
        assert_eq!(parts, "snippet");
        assert_eq!(body["snippet"]["categoryId"], "22");
        assert_eq!(body["snippet"]["defaultLanguage"], "pt");
        assert!(body.get("status").is_none());
    }
    #[test]
    fn status_edit_preserves_schedule_and_license() {
        let resource = resource();
        let original = VideoEdit::from_resource(&resource).unwrap();
        let mut edit = original.clone();
        edit.kids = Some(false);
        let (parts, body) = edit.update_body(&original, &resource).unwrap().unwrap();
        assert_eq!(parts, "status");
        assert_eq!(body["status"]["publishAt"], resource["status"]["publishAt"]);
        assert_eq!(body["status"]["license"], "youtube");
        assert_eq!(body["status"]["selfDeclaredMadeForKids"], false);
        edit.privacy = "public".into();
        assert!(edit.update_body(&original, &resource).is_err());
    }
}

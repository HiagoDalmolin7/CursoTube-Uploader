use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};
use url::Url;

pub fn episode(name: &str) -> Option<u64> {
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static LEADING: OnceLock<Regex> = OnceLock::new();
    let named = NAMED.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^\p{L}\p{N}])(?:epis[oó]dio|ep|aula|li[cç][aã]o)[ ._#-]*([0-9]+)")
            .unwrap()
    });
    let leading = LEADING.get_or_init(|| Regex::new(r"^\s*([0-9]+)(?:[ ._)-]|$)").unwrap());
    named.captures(name).or_else(|| leading.captures(name))?[1]
        .parse()
        .ok()
}
pub fn sort_key(name: &str) -> (bool, u64, String) {
    let ep = episode(name);
    (ep.is_none(), ep.unwrap_or_default(), name.to_lowercase())
}
pub fn video_id(input: &str) -> Result<String> {
    let input = input.trim();
    let id = if !input.contains('/') {
        input.to_owned()
    } else {
        let url = Url::parse(input)?;
        if !matches!(url.scheme(), "http" | "https") {
            bail!("Link do YouTube inválido.");
        }
        let mut parts = url.path_segments().context("Link inválido.")?;
        match (url.host_str(), parts.next()) {
            (Some("youtu.be"), Some(id)) => id.to_owned(),
            (Some("www.youtube.com" | "m.youtube.com" | "youtube.com"), Some("watch")) => url
                .query_pairs()
                .find(|(k, _)| k == "v")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default(),
            (
                Some("www.youtube.com" | "m.youtube.com" | "youtube.com"),
                Some("shorts" | "live" | "embed"),
            ) => parts.next().unwrap_or_default().to_owned(),
            _ => bail!("Link do YouTube inválido."),
        }
    };
    if id.len() != 11
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        bail!("O ID do vídeo do YouTube precisa ter 11 caracteres.");
    }
    Ok(id)
}
pub fn hash_file(file: &mut File, cancel: &AtomicBool) -> Result<String> {
    use std::io::Read;
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let mut hash = Sha256::new();
    let mut bytes = vec![0; 1024 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("Operação cancelada.");
        }
        let count = reader.read(&mut bytes)?;
        if count == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&bytes[..count]);
    }
}
pub fn videos_in(path: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(path)? {
        if paths.len() == 5000 {
            bail!("Selecione uma pasta com até 5.000 vídeos.");
        }
        let item = entry?;
        if item.file_type()?.is_file()
            && matches!(
                item.path()
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(str::to_lowercase)
                    .as_deref(),
                Some("mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "mpeg" | "mpg" | "wmv")
            )
        {
            paths.push(item.path());
        }
    }
    paths.sort_by_cached_key(|p| sort_key(&p.file_stem().unwrap_or_default().to_string_lossy()));
    Ok(paths)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Record {
    Pending(String),
    Uploaded(String),
}

pub struct History {
    path: PathBuf,
    _lock: File,
    records: BTreeMap<String, Record>,
}
impl History {
    pub fn open(root: &Path, channel: &str) -> Result<Self> {
        if channel.is_empty()
            || !channel
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            bail!("ID de canal inválido.");
        }
        fs::create_dir_all(root)?;
        let path = root.join(format!("{channel}.json"));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .context("O histórico do canal está aberto em outra instância.")?;
        let records = match File::open(&path) {
            Ok(file) => {
                serde_json::from_reader(file).context("O histórico do canal está corrompido.")?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path,
            _lock: lock,
            records,
        })
    }
    pub fn get(&self, hash: &str) -> Option<Record> {
        self.records.get(hash).cloned()
    }
    pub fn put(&mut self, hash: String, record: Record) -> Result<()> {
        self.records.insert(hash, record);
        let mut temp = tempfile::NamedTempFile::new_in(self.path.parent().unwrap())?;
        serde_json::to_writer(temp.as_file_mut(), &self.records)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path)?;
        Ok(())
    }
}
pub fn owned_by(selected: &str, returned: Option<&str>) -> bool {
    !selected.is_empty() && returned == Some(selected)
}
pub fn csv_value(value: &str) -> String {
    if value.starts_with(['\t', '\r', '\n']) || value.trim_start().starts_with(['=', '+', '-', '@'])
    {
        format!("'{value}")
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn episodes_sort_numerically_and_omit_unlabeled() {
        assert_eq!(episode("curso_aula_10"), Some(10));
        let mut names = ["Material 2025", "Aula 21", "02 - Introdução", "Episódio 1"];
        names.sort_by_key(|n| sort_key(n));
        assert_eq!(
            names,
            ["Episódio 1", "02 - Introdução", "Aula 21", "Material 2025"]
        );
    }
    #[test]
    fn url_requires_youtube_and_valid_id() {
        assert_eq!(
            video_id("https://youtu.be/aBcD012_3-x?t=3").unwrap(),
            "aBcD012_3-x"
        );
        assert_eq!(
            video_id("https://www.youtube.com/watch?v=aBcD012_3-x").unwrap(),
            "aBcD012_3-x"
        );
        assert!(video_id("https://youtube.com.example/watch?v=aBcD012_3-x").is_err());
        assert!(video_id("abc").is_err());
    }
    #[test]
    fn history_recovers_and_isolates_channels() {
        let folder = tempfile::tempdir().unwrap();
        let mut history = History::open(folder.path(), "UCA").unwrap();
        assert!(History::open(folder.path(), "UCA").is_err());
        history
            .put("hash".into(), Record::Pending("session".into()))
            .unwrap();
        history
            .put("hash".into(), Record::Uploaded("abc".into()))
            .unwrap();
        drop(history);
        assert!(
            matches!(History::open(folder.path(), "UCA").unwrap().get("hash"), Some(Record::Uploaded(id)) if id == "abc")
        );
        assert!(History::open(folder.path(), "UCB")
            .unwrap()
            .get("hash")
            .is_none());
    }
    #[test]
    fn ownership_must_match_and_be_known() {
        assert!(owned_by("UCA", Some("UCA")));
        assert!(!owned_by("UCA", Some("UCB")));
        assert!(!owned_by("UCA", None));
        assert!(!owned_by("", Some("")));
    }
    #[test]
    fn csv_disables_formulas() {
        assert_eq!(csv_value(" =A1"), "' =A1");
        assert_eq!(csv_value("Aula 1"), "Aula 1");
    }
}

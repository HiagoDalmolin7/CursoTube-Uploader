use crate::{
    model, oauth,
    youtube::{Channel, Item, Playlist, Youtube},
};
use anyhow::{bail, Context, Result};
use eframe::egui::{self, Color32};
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::json;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};

enum Job {
    Connect(PathBuf),
    Channels,
    Choose(Channel),
    Items(String),
    Save(Option<String>, String, String, String),
    Add(String, String),
    Remove(String, Vec<Item>),
    Delete(String, Vec<Item>),
    Reorder(String, Vec<Item>, Vec<Item>),
    Upload(Batch),
}
enum Event {
    Auth(String),
    Channels(Vec<Channel>),
    Playlists(Vec<Playlist>, Option<String>),
    Items(Vec<Item>),
    Progress(String),
    Done(Result<()>),
}
#[derive(Clone)]
struct Batch {
    files: Vec<PathBuf>,
    playlist: String,
    course: String,
    description: String,
    privacy: String,
    made_for_kids: bool,
    sort_after: bool,
}
struct Worker {
    http: Client,
    api: Option<Youtube>,
    channels: Vec<Channel>,
    channel: Option<Channel>,
    cancel: Arc<AtomicBool>,
    sender: mpsc::Sender<Event>,
    ctx: egui::Context,
}
impl Worker {
    fn emit(&self, event: Event) {
        let _ = self.sender.send(event);
        self.ctx.request_repaint();
    }
    fn run(&mut self, job: Job) -> Result<()> {
        let cancel = self.cancel.clone();
        match job {
            Job::Connect(path) => {
                self.api = None;
                self.channel = None;
                self.channels.clear();
                let session = oauth::connect(&self.http, &path, &cancel, |url| {
                    self.emit(Event::Auth(url))
                })?;
                let mut api = Youtube::new(self.http.clone(), session);
                self.channels = api.channels(&cancel)?;
                self.api = Some(api);
                self.emit(Event::Channels(self.channels.clone()));
            }
            Job::Channels => {
                self.channel = None;
                let api = self.api.as_mut().context("Conecte-se ao Google.")?;
                self.channels = api.channels(&cancel)?;
                self.emit(Event::Channels(self.channels.clone()));
            }
            Job::Choose(channel) => {
                self.channel = None;
                if !self.channels.contains(&channel) {
                    bail!("Canal indisponível.");
                }
                let api = self.api.as_mut().context("Conecte-se ao Google.")?;
                let playlists = api.playlists(&channel.id, &cancel)?;
                self.channel = Some(channel);
                self.emit(Event::Playlists(playlists, None));
            }
            job => {
                let api = self.api.as_mut().context("Conecte-se ao Google.")?;
                let channel = self.channel.as_ref().context("Selecione um canal.")?;
                let single = self.channels.len() == 1;
                let playlist = match job {
                    Job::Items(playlist) => playlist,
                    Job::Save(id, title, description, privacy) => {
                        if id.is_none() && !single {
                            bail!("Reconecte-se escolhendo um único canal para criar a playlist.");
                        }
                        let id =
                            api.save_playlist(id.as_deref(), &title, &description, &privacy)?;
                        let playlists = api.playlists(&channel.id, &cancel)?;
                        self.emit(Event::Playlists(playlists, Some(id)));
                        return Ok(());
                    }
                    Job::Add(playlist, input) => {
                        let id = model::video_id(&input)?;
                        if !api.items(&playlist, &cancel)?.iter().any(|i| i.video == id) {
                            api.add(&playlist, &id)?;
                        }
                        playlist
                    }
                    Job::Remove(playlist, items) => {
                        api.remove(&items, &cancel)?;
                        playlist
                    }
                    Job::Delete(playlist, items) => {
                        api.delete_owned(&channel.id, &items, &cancel)?;
                        playlist
                    }
                    Job::Reorder(playlist, current, desired) => {
                        api.reorder(&playlist, &current, &desired, &cancel)?;
                        playlist
                    }
                    Job::Upload(batch) => {
                        if !single {
                            bail!("Reconecte-se escolhendo um único canal para enviar vídeos.");
                        }
                        let channel = channel.id.clone();
                        let playlist = batch.playlist.clone();
                        self.upload(&channel, batch, &cancel)?;
                        playlist
                    }
                    Job::Connect(_) | Job::Channels | Job::Choose(_) => unreachable!(),
                };
                let items = self.api.as_mut().unwrap().items(&playlist, &cancel)?;
                self.emit(Event::Items(items));
            }
        }
        Ok(())
    }
    fn upload(&mut self, channel: &str, batch: Batch, cancel: &AtomicBool) -> Result<()> {
        let folder = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .context("LOCALAPPDATA não está disponível.")?
            .join("CursoTubeUploaderRust")
            .join("history");
        let mut history = model::History::open(&folder, channel)?;
        let api = self.api.as_mut().unwrap();
        let mut present: HashSet<_> = api
            .items(&batch.playlist, cancel)?
            .into_iter()
            .map(|i| i.video)
            .collect();
        let total = batch.files.len();
        let entries = batch.files.iter().map(|file| {
            let stem = file.file_stem().unwrap_or_default().to_string_lossy();
            let episode = model::episode(&stem).with_context(|| format!("Número de episódio ausente em {stem}."))?;
            let title = if batch.course.trim().is_empty() { format!("Aula {episode} — {stem}") }
                else { format!("{} — Aula {episode}", batch.course.trim()) };
            let description = batch.description.replace("{curso}", batch.course.trim())
                .replace("{episodio}", &episode.to_string()).replace("{arquivo}", &stem);
            if title.chars().count() > 100 || description.len() > 5000 || title.contains(['<', '>']) || description.contains(['<', '>']) {
                bail!("Metadados inválidos em {stem}. Limite de 100 caracteres para o título e 5.000 bytes para a descrição. Evite < e >.");
            }
            Ok((file, title, description))
        }).collect::<Result<Vec<_>>>()?;
        for (index, (file, title, description)) in entries.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                bail!("Lote cancelado. Inicie novamente para retomar.");
            }
            let label = format!(
                "{}/{} · {}",
                index + 1,
                total,
                file.file_name().unwrap_or_default().to_string_lossy()
            );
            let _ = self
                .sender
                .send(Event::Progress(format!("{label} · verificando arquivo")));
            self.ctx.request_repaint();
            let metadata = json!({"snippet":{"title":title,"description":description,"categoryId":"27"},
                "status":{"privacyStatus":batch.privacy,"selfDeclaredMadeForKids":batch.made_for_kids}});
            let id = api
                .upload(file, &mut history, metadata, cancel, |done, length| {
                    let _ = self.sender.send(Event::Progress(format!(
                        "{label} · {}%",
                        done * 100 / length
                    )));
                    self.ctx.request_repaint();
                })
                .with_context(|| format!("Envio de {label}"))?;
            if cancel.load(Ordering::Relaxed) {
                bail!("Lote cancelado. Inicie novamente para retomar.");
            }
            if present.insert(id.clone()) {
                api.add(&batch.playlist, &id).with_context(|| format!("{label}: vídeo salvo no histórico. Repita o lote para adicionar à playlist."))?;
            }
        }
        if batch.sort_after {
            let current = api.items(&batch.playlist, cancel)?;
            let mut desired = current.clone();
            desired.sort_by_cached_key(|i| model::sort_key(&i.title));
            api.reorder(&batch.playlist, &current, &desired, cancel)?;
        }
        Ok(())
    }
}

pub struct App {
    sender: mpsc::Sender<Job>,
    receiver: mpsc::Receiver<Event>,
    cancel: Arc<AtomicBool>,
    busy: bool,
    status: String,
    auth: Option<String>,
    channels: Vec<Channel>,
    channel: Option<Channel>,
    playlists: Vec<Playlist>,
    playlist: Option<Playlist>,
    original: Vec<Item>,
    items: Vec<Item>,
    selected: HashSet<String>,
    confirm: Option<String>,
    manager: bool,
    playlist_title: String,
    playlist_description: String,
    playlist_privacy: String,
    url: String,
    folder: Option<PathBuf>,
    files: Vec<PathBuf>,
    course: String,
    description: String,
    privacy: String,
    made_for_kids: Option<bool>,
    sort_after: bool,
}
impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        cc.egui_ctx.style_mut(|style| {
            style.spacing.item_spacing = egui::vec2(10.0, 8.0);
            style.spacing.button_padding = egui::vec2(12.0, 7.0);
            style.visuals.selection.bg_fill = Color32::from_rgb(38, 95, 112);
        });
        let (sender, jobs) = mpsc::channel();
        let (events, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut worker = Worker {
            http: Client::builder()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(8))
                .timeout(Duration::from_secs(20))
                .build()
                .expect("cliente HTTPS"),
            api: None,
            channels: Vec::new(),
            channel: None,
            cancel: cancel.clone(),
            sender: events,
            ctx: cc.egui_ctx.clone(),
        };
        thread::spawn(move || {
            while let Ok(job) = jobs.recv() {
                let result = worker.run(job);
                worker.emit(Event::Done(result));
            }
        });
        Self {
            sender,
            receiver,
            cancel,
            busy: false,
            status: "Conecte-se com o JSON do Google Cloud.".into(),
            auth: None,
            channels: Vec::new(),
            channel: None,
            playlists: Vec::new(),
            playlist: None,
            original: Vec::new(),
            items: Vec::new(),
            selected: HashSet::new(),
            confirm: None,
            manager: false,
            playlist_title: String::new(),
            playlist_description: String::new(),
            playlist_privacy: "private".into(),
            url: String::new(),
            folder: None,
            files: Vec::new(),
            course: String::new(),
            description: "Curso: {curso}\nEpisódio: {episodio}\n\nArquivo: {arquivo}".into(),
            privacy: "private".into(),
            made_for_kids: None,
            sort_after: false,
        }
    }
    fn start(&mut self, job: Job) {
        self.cancel.store(false, Ordering::Relaxed);
        if self.sender.send(job).is_ok() {
            self.busy = true;
            self.status = "Processando…".into();
        } else {
            self.status = "A conexão de trabalho foi encerrada. Reinicie o aplicativo.".into();
        }
    }
    fn clear_items(&mut self) {
        self.items.clear();
        self.original.clear();
        self.selected.clear();
        self.confirm = None;
    }
    fn pick_playlist(&mut self, playlist: Option<Playlist>) {
        self.clear_items();
        if let Some(p) = &playlist {
            self.playlist_title = p.title.clone();
            self.playlist_description = p.description.clone();
            self.playlist_privacy = p.privacy.clone();
        } else {
            self.playlist_title.clear();
            self.playlist_description.clear();
            self.playlist_privacy = "private".into();
        }
        self.playlist = playlist;
    }
    fn poll(&mut self) {
        while let Ok(event) = self.receiver.try_recv() {
            match event {
                Event::Auth(url) => {
                    self.auth = Some(url);
                    self.status = "Abra o link no perfil do navegador que gerencia o canal.".into();
                }
                Event::Channels(channels) => {
                    self.channels = channels;
                    self.channel = None;
                    self.playlists.clear();
                    self.pick_playlist(None);
                }
                Event::Playlists(playlists, id) => {
                    let playlist = id.and_then(|id| playlists.iter().find(|p| p.id == id).cloned());
                    self.playlists = playlists;
                    self.pick_playlist(playlist);
                }
                Event::Items(items) => {
                    self.clear_items();
                    self.original = items.clone();
                    self.items = items;
                }
                Event::Progress(message) => self.status = message,
                Event::Done(result) => {
                    self.busy = false;
                    self.auth = None;
                    self.status = match result {
                        Ok(()) => "Concluído.".into(),
                        Err(error) => format!("{error:#}"),
                    };
                }
            }
        }
    }
    fn selectors(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Conectar com JSON").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Credenciais JSON", &["json"])
                    .pick_file()
                {
                    self.channels.clear();
                    self.channel = None;
                    self.playlists.clear();
                    self.pick_playlist(None);
                    self.start(Job::Connect(path));
                }
            }
            if ui
                .add_enabled(
                    !self.channels.is_empty(),
                    egui::Button::new("Atualizar canais"),
                )
                .clicked()
            {
                self.start(Job::Channels);
            }
            let old = self.channel.clone();
            egui::ComboBox::from_id_salt("channel")
                .width(170.0)
                .selected_text(
                    self.channel
                        .as_ref()
                        .map(|c| c.title.as_str())
                        .unwrap_or("Escolha um canal"),
                )
                .show_ui(ui, |ui| {
                    for channel in &self.channels {
                        ui.selectable_value(
                            &mut self.channel,
                            Some(channel.clone()),
                            &channel.title,
                        )
                        .on_hover_text(&channel.id);
                    }
                });
            if old != self.channel {
                self.playlists.clear();
                self.pick_playlist(None);
                if let Some(channel) = self.channel.clone() {
                    self.start(Job::Choose(channel));
                }
            }
            if ui
                .add_enabled(
                    self.channel.is_some() && !self.busy,
                    egui::Button::new("Atualizar playlists"),
                )
                .clicked()
            {
                if let Some(channel) = self.channel.clone() {
                    self.start(Job::Choose(channel));
                }
            }
            let mut playlist = self.playlist.clone();
            ui.add_enabled_ui(!self.busy, |ui| {
                egui::ComboBox::from_id_salt("playlist")
                    .width(210.0)
                    .selected_text(
                        playlist
                            .as_ref()
                            .map(|p| p.title.as_str())
                            .unwrap_or("Escolha uma playlist"),
                    )
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut playlist, None, "Nova playlist");
                        for p in &self.playlists {
                            ui.selectable_value(&mut playlist, Some(p.clone()), &p.title)
                                .on_hover_text(&p.id);
                        }
                    })
            });
            if playlist != self.playlist {
                self.pick_playlist(playlist);
                if self.manager {
                    if let Some(p) = self.playlist.clone() {
                        self.start(Job::Items(p.id));
                    }
                }
            }
        });
    }
    fn upload_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Enviar vídeos");
        if ui.button("Escolher pasta de vídeos").clicked() {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                self.files.clear();
                self.folder = Some(folder.clone());
                match model::videos_in(&folder) {
                    Ok(files) => self.files = files,
                    Err(error) => self.status = error.to_string(),
                }
            }
        }
        if let Some(folder) = &self.folder {
            ui.label(format!(
                "{} vídeos · {}",
                self.files.len(),
                folder.display()
            ));
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.course)
                .hint_text("Nome do curso")
                .desired_width(380.0),
        );
        ui.label("Modelo de descrição · {curso}, {episodio}, {arquivo}");
        ui.add(
            egui::TextEdit::multiline(&mut self.description)
                .desired_rows(4)
                .desired_width(550.0),
        );
        ui.horizontal_wrapped(|ui| {
            privacy(ui, "video_privacy", &mut self.privacy);
            ui.label("Conteúdo para crianças?");
            ui.selectable_value(&mut self.made_for_kids, Some(true), "Sim");
            ui.selectable_value(&mut self.made_for_kids, Some(false), "Não");
            ui.checkbox(&mut self.sort_after, "Reordenar a playlist após enviar");
        });
        let valid = !self.files.is_empty()
            && self.files.iter().all(|p| {
                model::episode(&p.file_stem().unwrap_or_default().to_string_lossy()).is_some()
            });
        if ui
            .add_enabled(
                valid && self.playlist.is_some() && self.made_for_kids.is_some(),
                egui::Button::new("Iniciar ou retomar lote").fill(Color32::from_rgb(25, 101, 110)),
            )
            .clicked()
        {
            self.start(Job::Upload(Batch {
                files: self.files.clone(),
                playlist: self.playlist.as_ref().unwrap().id.clone(),
                course: self.course.clone(),
                description: self.description.clone(),
                privacy: self.privacy.clone(),
                made_for_kids: self.made_for_kids.unwrap(),
                sort_after: self.sort_after,
            }));
        }
        egui::ScrollArea::vertical().show_rows(ui, 23.0, self.files.len(), |ui, range| {
            for path in &self.files[range] {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                let label = model::episode(&stem)
                    .map(|n| format!("Aula {n}"))
                    .unwrap_or_else(|| "Sem número".into());
                ui.label(format!(
                    "{label} · {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
        });
    }
    fn manager_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Gerenciar playlists");
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.playlist_title)
                    .hint_text("Nome da playlist")
                    .desired_width(240.0),
            );
            privacy(ui, "playlist_privacy", &mut self.playlist_privacy);
            if ui
                .add_enabled(
                    self.channel.is_some() && !self.playlist_title.trim().is_empty(),
                    egui::Button::new(if self.playlist.is_some() {
                        "Salvar edição"
                    } else {
                        "Criar playlist"
                    }),
                )
                .clicked()
            {
                self.start(Job::Save(
                    self.playlist.as_ref().map(|p| p.id.clone()),
                    self.playlist_title.clone(),
                    self.playlist_description.clone(),
                    self.playlist_privacy.clone(),
                ));
            }
            if ui.button("Nova playlist").clicked() {
                self.pick_playlist(None);
            }
        });
        ui.add(
            egui::TextEdit::multiline(&mut self.playlist_description)
                .hint_text("Descrição da playlist")
                .desired_rows(2)
                .desired_width(500.0),
        );
        let Some(playlist) = self.playlist.as_ref().map(|p| p.id.clone()) else {
            return;
        };
        if self.busy {
            return;
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Carregar vídeos").clicked() {
                self.start(Job::Items(playlist.clone()));
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.url)
                    .hint_text("URL ou ID de vídeo")
                    .desired_width(220.0),
            );
            if ui
                .add_enabled(
                    !self.busy && !self.url.trim().is_empty(),
                    egui::Button::new("Adicionar"),
                )
                .clicked()
            {
                self.start(Job::Add(playlist.clone(), self.url.clone()));
            }
            if ui
                .add_enabled(!self.items.is_empty(), egui::Button::new("Exportar CSV"))
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("CSV", &["csv"])
                    .set_file_name("playlist.csv")
                    .save_file()
                {
                    self.status = match export(&path, &self.items) {
                        Ok(()) => format!("CSV salvo em {}", path.display()),
                        Err(e) => format!("{e:#}"),
                    };
                }
            }
        });
        if self.busy {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Episódio ↑").clicked() {
                self.items.sort_by_cached_key(|i| model::sort_key(&i.title));
            }
            if ui.button("Episódio ↓").clicked() {
                self.items.sort_by_cached_key(|i| {
                    (
                        std::cmp::Reverse(model::episode(&i.title)),
                        i.title.to_lowercase(),
                    )
                });
            }
            if ui.button("Título").clicked() {
                self.items.sort_by_cached_key(|i| i.title.to_lowercase());
            }
            if ui
                .add_enabled(
                    self.items != self.original,
                    egui::Button::new("Aplicar ordem"),
                )
                .clicked()
            {
                self.start(Job::Reorder(
                    playlist.clone(),
                    self.original.clone(),
                    self.items.clone(),
                ));
            }
        });
        if self.busy {
            return;
        }
        let picked: Vec<_> = self
            .items
            .iter()
            .filter(|i| self.selected.contains(&i.id))
            .cloned()
            .collect();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Selecionar todos").clicked() {
                self.selected = self.items.iter().map(|i| i.id.clone()).collect();
            }
            if ui.button("Limpar seleção").clicked() {
                self.selected.clear();
            }
            if ui
                .add_enabled(!picked.is_empty(), egui::Button::new("Remover da playlist"))
                .clicked()
            {
                self.start(Job::Remove(playlist.clone(), picked.clone()));
            }
            if ui
                .add_enabled(
                    !self.busy && !picked.is_empty(),
                    egui::Button::new("Excluir do canal…").fill(Color32::from_rgb(128, 36, 49)),
                )
                .clicked()
            {
                self.confirm = Some(String::new());
            }
            ui.label(format!("{} selecionados", self.selected.len()));
        });
        if self.busy {
            return;
        }
        let len = self.items.len();
        let mut movement = None;
        egui::ScrollArea::vertical().show_rows(ui, 32.0, len, |ui, range| {
            for index in range {
                let item = &self.items[index];
                ui.horizontal(|ui| {
                    let mut checked = self.selected.contains(&item.id);
                    if ui
                        .checkbox(&mut checked, format!("{:03}", index + 1))
                        .changed()
                    {
                        if checked {
                            self.selected.insert(item.id.clone());
                        } else {
                            self.selected.remove(&item.id);
                        }
                    }
                    if ui.add_enabled(index > 0, egui::Button::new("↑")).clicked() {
                        movement = Some((index, index - 1));
                    }
                    if ui
                        .add_enabled(index + 1 < len, egui::Button::new("↓"))
                        .clicked()
                    {
                        movement = Some((index, index + 1));
                    }
                    ui.label(&item.title).on_hover_text(&item.video);
                });
            }
        });
        if let Some((a, b)) = movement {
            self.items.swap(a, b);
        }
    }
}
fn privacy(ui: &mut egui::Ui, id: &str, current: &mut String) {
    let label = match current.as_str() {
        "public" => "Público",
        "unlisted" => "Não listado",
        _ => "Privado",
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(label)
        .show_ui(ui, |ui| {
            for (value, label) in [
                ("private", "Privado"),
                ("unlisted", "Não listado"),
                ("public", "Público"),
            ] {
                ui.selectable_value(current, value.into(), label);
            }
        });
}
fn export(path: &Path, items: &[Item]) -> Result<()> {
    let mut csv = csv::WriterBuilder::new().delimiter(b';').from_path(path)?;
    csv.write_record(["posição", "episódio", "título", "vídeo", "URL"])?;
    for (index, item) in items.iter().enumerate() {
        csv.write_record([
            (index + 1).to_string(),
            model::episode(&item.title)
                .map(|n| n.to_string())
                .unwrap_or_default(),
            model::csv_value(&item.title),
            model::csv_value(&item.video),
            format!("https://www.youtube.com/watch?v={}", item.video),
        ])?;
    }
    csv.flush()?;
    Ok(())
}
impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll();
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.heading(
                egui::RichText::new("CursoTube Uploader")
                    .size(27.0)
                    .color(Color32::from_rgb(115, 223, 220)),
            );
            ui.add_enabled_ui(!self.busy && self.confirm.is_none(), |ui| {
                self.selectors(ui)
            });
            ui.add_enabled_ui(!self.busy && self.confirm.is_none(), |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.manager, false, "Enviar vídeos");
                    ui.selectable_value(&mut self.manager, true, "Gerenciar playlists");
                })
            });
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                if self.busy {
                    ui.spinner();
                    if ui.button("Cancelar").clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                        self.status = "Cancelando…".into();
                    }
                }
                ui.label(&self.status);
            });
            if let Some(url) = self.auth.clone() {
                ui.horizontal(|ui| {
                    if ui.button("Abrir navegador padrão").clicked()
                        && webbrowser::open(&url).is_err()
                    {
                        self.status = "Copie o link e abra no navegador.".into();
                    }
                    if ui.button("Copiar link para outro perfil").clicked() {
                        ui.ctx().copy_text(url);
                    }
                });
            }
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_enabled_ui(!self.busy && self.confirm.is_none(), |ui| {
                if self.manager {
                    self.manager_page(ui);
                } else {
                    self.upload_page(ui);
                }
            });
        });
        if let Some(confirm) = &mut self.confirm {
            let items: Vec<_> = self
                .items
                .iter()
                .filter(|i| self.selected.contains(&i.id))
                .cloned()
                .collect();
            let count = items.iter().map(|i| &i.video).collect::<HashSet<_>>().len();
            let mut close = false;
            let mut delete = false;
            egui::Window::new("Excluir vídeos permanentemente").collapsible(false).resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).show(ctx, |ui| {
                    ui.label(format!("{count} vídeos selecionados serão apagados do canal e de todas as playlists."));
                    ui.label("Digite EXCLUIR para confirmar.");
                    ui.text_edit_singleline(confirm);
                    ui.horizontal(|ui| {
                        close = ui.button("Voltar").clicked();
                        delete = ui.add_enabled(confirm == "EXCLUIR" && count > 0, egui::Button::new("Excluir permanentemente")).clicked();
                    });
                });
            if close || delete {
                self.confirm = None;
            }
            if delete {
                if let Some(p) = &self.playlist {
                    self.start(Job::Delete(p.id.clone(), items));
                }
            }
        }
    }
}

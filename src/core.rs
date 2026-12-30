//! Moteur de l'application, sans interface : configuration, installation des modèles,
//! transcription partagée (YouTube / Whisper), traduction et export. L'interface Slint
//! l'appelle directement (pas de serveur HTTP) et reçoit l'avancement par des rappels.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::subs::{self, Cue};
use crate::translate::{self, Engine, Progress};
use crate::{whisper, youtube};

#[derive(Default, Clone, Serialize, Deserialize)]
struct Config {
    /// Ancien emplacement de la clé (en clair) : lu une fois pour migration vers le Trousseau,
    /// jamais réécrit sur disque.
    #[serde(default, skip_serializing)]
    anthropic_key: Option<String>,
    #[serde(default = "default_model")]
    whisper_model: String,
    #[serde(default = "default_nmt")]
    nmt_model: String,
    /// Modèle d'Ollama choisi pour la traduction locale ; vide = NLLB seul.
    #[serde(default)]
    llm: String,
}

fn default_nmt() -> String {
    crate::nmt::DEFAULT_MODEL.into()
}

/// config.json ne contient plus de secret, mais on le garde lisible par l'utilisateur seul.
fn write_config(path: &std::path::Path, cfg: &Config) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(cfg)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Clé API Claude dans le Trousseau macOS (chiffré, lié à la session de l'utilisateur).
mod secrets {
    const SERVICE: &str = "com.younss.ytlt";
    const ACCOUNT: &str = "anthropic-api-key";

    #[cfg(target_os = "macos")]
    pub fn get() -> Option<String> {
        let bytes = security_framework::passwords::get_generic_password(SERVICE, ACCOUNT).ok()?;
        String::from_utf8(bytes).ok().filter(|k| !k.is_empty())
    }

    #[cfg(target_os = "macos")]
    pub fn set(key: Option<&str>) -> anyhow::Result<()> {
        match key {
            Some(k) => security_framework::passwords::set_generic_password(SERVICE, ACCOUNT, k.as_bytes())?,
            None => {
                let _ = security_framework::passwords::delete_generic_password(SERVICE, ACCOUNT);
            }
        }
        Ok(())
    }

    /// Windows : Gestionnaire d'identifiants ; Linux : trousseau Secret Service (GNOME/KDE).
    #[cfg(any(windows, target_os = "linux"))]
    pub fn get() -> Option<String> {
        keyring::Entry::new(SERVICE, ACCOUNT).ok()?.get_password().ok().filter(|k| !k.is_empty())
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub fn set(key: Option<&str>) -> anyhow::Result<()> {
        let entry = keyring::Entry::new(SERVICE, ACCOUNT)?;
        match key {
            Some(k) => entry.set_password(k)?,
            None => {
                let _ = entry.delete_credential();
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    pub fn get() -> Option<String> {
        None
    }

    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    pub fn set(_: Option<&str>) -> anyhow::Result<()> {
        anyhow::bail!("stockage sécurisé indisponible sur ce système")
    }
}

fn default_model() -> String {
    "large-v3-turbo-q5_0".into()
}

/// Publie les sous-titres déjà prêts pendant que le travail continue (affichage progressif).
pub type Publish = Arc<dyn Fn(Vec<Cue>) + Send + Sync>;

/// Exécute l'action quand la valeur est détruite, y compris quand sa tâche tokio est annulée :
/// c'est ce qui arrête les calculs lancés dans `spawn_blocking`, que tokio n'interrompt pas.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// Drapeau d'annulation levé quand la garde renvoyée est détruite.
fn cancel_flag() -> (Arc<AtomicBool>, OnDrop<impl FnMut()>) {
    let flag = Arc::new(AtomicBool::new(false));
    let f = flag.clone();
    (flag, OnDrop(move || f.store(true, Ordering::Relaxed)))
}

/// État partagé du moteur (bon marché à cloner).
#[derive(Clone)]
pub struct AppState {
    config: Arc<Mutex<Config>>,
    http: reqwest::Client,
    /// Transcriptions partagées en cours, par clé (vidéo + mode + langue source).
    transcribing: Arc<Mutex<HashMap<String, Hub>>>,
    /// Position de lecture de chaque vidéo (ms), pour transcrire d'abord la zone regardée.
    playheads: Arc<Mutex<HashMap<String, whisper::Playhead>>>,
    /// Job en cours : un seul à la fois, le suivant l'annule.
    running: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
    rt: tokio::runtime::Handle,
    pub cache_dir: PathBuf,
    config_path: PathBuf,
}

/// Ce que l'interface affiche dans la barre d'état et les réglages.
#[derive(Clone, Debug)]
pub struct Status {
    pub ytdlp: bool,
    pub claude_key: bool,
    pub whisper_model: String,
    pub nmt_model: String,
    pub nmt_ready: bool,
}

impl AppState {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        let cache_dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("youtube-live-translator");
        let config_path = dirs::config_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("youtube-live-translator")
            .join("config.json");
        let mut config: Config = std::fs::read_to_string(&config_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if config.whisper_model.is_empty() {
            config.whisper_model = default_model();
        }
        if config.nmt_model.is_empty() {
            config.nmt_model = default_nmt();
        }
        // Migration : une clé laissée en clair dans config.json part dans le Trousseau.
        let legacy_key = config.anthropic_key.take().filter(|k| !k.trim().is_empty());
        let migrated = legacy_key.is_none_or(|key| secrets::set(Some(&key)).is_ok());
        if migrated && config_path.is_file() {
            let _ = write_config(&config_path, &config);
        }
        // Fichiers temporaires d'une session précédente.
        let _ = std::fs::remove_dir_all(cache_dir.join("work"));
        Self {
            config: Arc::new(Mutex::new(config)),
            http: reqwest::Client::new(),
            transcribing: Default::default(),
            playheads: Default::default(),
            running: Default::default(),
            rt,
            cache_dir,
            config_path,
        }
    }

    fn api_key(&self) -> Option<String> {
        secrets::get().or_else(|| std::env::var("ANTHROPIC_API_KEY").ok().filter(|k| !k.is_empty()))
    }

    pub fn status(&self) -> Status {
        let cfg = self.config.lock().unwrap().clone();
        let models = self.cache_dir.join("models");
        Status {
            ytdlp: youtube::find_bin("yt-dlp").is_some(),
            claude_key: self.api_key().is_some(),
            nmt_ready: crate::nmt::is_ready(&models, &cfg.nmt_model),
            whisper_model: cfg.whisper_model,
            nmt_model: if cfg.llm.is_empty() { cfg.nmt_model } else { cfg.llm },
        }
    }

    /// Enregistre les réglages. `api_key` : `None` = inchangée, `Some("")` = supprimée.
    pub fn save_settings(&self, api_key: Option<String>, whisper_model: String, nmt_model: String) -> Result<()> {
        if let Some(k) = api_key {
            let k = k.trim().to_string();
            secrets::set((!k.is_empty()).then_some(k.as_str())).map_err(|e| anyhow!("Trousseau : {e}"))?;
        }
        let cfg = {
            let mut cfg = self.config.lock().unwrap();
            if crate::nmt::MODELS.iter().any(|(n, _, _)| *n == nmt_model) {
                cfg.nmt_model = nmt_model;
                cfg.llm.clear();
            } else if crate::llm::MODELS.iter().any(|(n, _)| *n == nmt_model) {
                // Le choix de NLLB est gardé : il sert pendant la transcription et en secours.
                cfg.llm = nmt_model;
            }
            if WHISPER_MODELS.contains(&whisper_model.as_str()) {
                cfg.whisper_model = whisper_model;
            }
            cfg.clone()
        };
        write_config(&self.config_path, &cfg)
    }

    pub fn playhead(&self, video: &str) -> whisper::Playhead {
        self.playheads
            .lock()
            .unwrap()
            .entry(video.to_string())
            .or_insert_with(|| Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)))
            .clone()
    }

    /// L'interface signale où en est la lecture : Whisper transcrit cette zone en priorité.
    pub fn set_playhead(&self, video: &str, t: f64) {
        if t.is_finite() && t >= 0.0 {
            self.playhead(video).store((t * 1000.0) as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Lance la génération des sous-titres. `publish` reçoit les sous-titres déjà prêts,
    /// `done` le résultat final. Le job précédent est annulé ; sa transcription continue si
    /// elle sert aussi au nouveau (même vidéo, même source, seule la langue cible change).
    pub fn start_job(
        &self,
        req: JobReq,
        progress: Progress,
        publish: Publish,
        done: impl FnOnce(std::result::Result<Value, String>) + Send + 'static,
    ) {
        let Some(video) = youtube::video_id(&req.url) else {
            done(Err("URL YouTube invalide".into()));
            return;
        };
        let tkey = transcript_key(&video, &req);
        if let Some(previous) = self.running.lock().unwrap().take() {
            previous.abort();
        }
        self.transcribing.lock().unwrap().retain(|k, h| {
            let keep = h.video == video && *k == tkey;
            if !keep {
                h.task.abort();
            }
            keep
        });
        let st = self.clone();
        let task = self.rt.spawn(async move {
            let outcome = run_pipeline(&st, &req, progress, publish).await;
            done(outcome.map_err(|e| format!("{e:#}")));
        });
        *self.running.lock().unwrap() = Some(task.abort_handle());
    }
}

/// Modèles Whisper proposés dans les réglages.
pub const WHISPER_MODELS: [&str; 5] = ["tiny", "base", "small", "medium", "large-v3-turbo-q5_0"];

/// Enregistre les sous-titres en .srt dans Téléchargements ; `which` : "text", "orig" ou "dual".
pub fn export_srt(title: &str, lang: &str, which: &str, cues: &[Cue]) -> Result<PathBuf> {
    let srt = match which {
        "orig" => subs::to_srt(cues, |c| &c.orig),
        "dual" => {
            let dual: Vec<Cue> = cues.iter().map(|c| Cue { text: format!("{}\n{}", c.text, c.orig), ..c.clone() }).collect();
            subs::to_srt(&dual, |c| &c.text)
        }
        _ => subs::to_srt(cues, |c| &c.text),
    };
    let safe: String = title.chars().map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { '_' }).take(80).collect();
    let dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("{}.{}.srt", safe.trim(), lang));
    std::fs::write(&path, srt)?;
    Ok(path)
}

/// Télécharge ce qui manque (modèle Whisper + modèle de traduction NMT) dans le cache
/// partagé. Appelé par l'installateur (`ytlt --setup`) et au lancement de l'app.
pub async fn setup_models(progress: Progress) -> Result<()> {
    let st = AppState::new(tokio::runtime::Handle::current());
    run_setup(&st, progress).await
}

pub async fn run_setup(st: &AppState, progress: Progress) -> Result<()> {
    let models = st.cache_dir.join("models");
    let whisper_model = st.config.lock().unwrap().whisper_model.clone();
    let p = progress.clone();
    let wp: Progress = Arc::new(move |f, s| p(0.5 * f, s));
    whisper::ensure_model(&models, &whisper_model, &wp).await?;
    crate::voice::ensure_model(&models).await?;
    let p = progress.clone();
    let np: Progress = Arc::new(move |f, s| p(0.5 + 0.5 * f, s));
    let nmt_model = st.config.lock().unwrap().nmt_model.clone();
    crate::nmt::ensure_model(&models, &nmt_model, &np).await?;
    progress(1.0, "Modèles prêts".into());
    Ok(())
}

pub fn models_missing(st: &AppState) -> bool {
    let models = st.cache_dir.join("models");
    let whisper_model = st.config.lock().unwrap().whisper_model.clone();
    let nmt_model = st.config.lock().unwrap().nmt_model.clone();
    !whisper::model_path(&models, &whisper_model).is_file()
        || !crate::voice::model_path(&models).is_file()
        || !crate::nmt::is_ready(&models, &nmt_model)
}

/// Demande de sous-titres.
#[derive(Deserialize, Clone, Default)]
pub struct JobReq {
    pub url: String,
    /// "auto" ou un code langue.
    pub source: String,
    pub target: String,
    /// "auto" (sous-titres manuels, puis Whisper, puis automatiques), "youtube" ou "whisper".
    pub mode: String,
    /// "local" (NLLB ou un modèle d'Ollama, selon les réglages), "google", "claude" ou "youtube".
    pub translator: String,
    #[serde(default)]
    pub refresh: bool,
    /// Qui parle : "auto", "female" ou "male" (accords grammaticaux de la traduction).
    #[serde(default = "default_voice")]
    pub voice: String,
    /// À qui / de qui on parle, mêmes valeurs.
    #[serde(default = "default_voice")]
    pub addressee: String,
}

fn default_voice() -> String {
    "auto".into()
}

async fn run_pipeline(st: &AppState, req: &JobReq, progress: Progress, publish: Publish) -> Result<Value> {
    let id = youtube::video_id(&req.url).ok_or_else(|| anyhow!("URL YouTube invalide"))?;
    let target = req.target.as_str();
    if !translate::LANGS.iter().any(|(c, _)| *c == target) {
        bail!("langue cible non supportée : {target}");
    }
    let llm_name = if req.translator == "local" { st.config.lock().unwrap().llm.clone() } else { String::new() };
    let work = st.cache_dir.join("work");
    let cache_file = st.cache_dir.join("subs").join(format!(
        "{id}_{}_{}_{}_{}_{}_{}{}_v{CACHE_VERSION}.json",
        req.mode, req.source, target, req.translator, req.voice, req.addressee,
        if !llm_name.is_empty() {
            format!("_{}", llm_name.replace(':', "-"))
        } else if req.translator == "local" {
            let opus = crate::nmt::opus_dir(&st.cache_dir.join("models")).is_some();
            format!("_{}{}", st.config.lock().unwrap().nmt_model, if opus { "_opus" } else { "" })
        } else {
            String::new()
        }
    ));
    if !req.refresh {
        if let Ok(s) = tokio::fs::read_to_string(&cache_file).await {
            if let Some(v) = serde_json::from_str::<Value>(&s).ok().filter(|v| !is_stopgap(&req.mode, v["origin"].as_str().unwrap_or(""))) {
                progress(1.0, "Chargé depuis le cache".into());
                return Ok(v);
            }
        }
    }
    tokio::fs::create_dir_all(&work).await?;

    // La transcription ne dépend pas de la langue cible : on la garde à part pour que changer
    // de langue (arabe → français…) ne relance ni YouTube ni Whisper, seulement la traduction.
    let tkey = transcript_key(&id, req);
    let transcript_file = st.cache_dir.join("transcripts").join(format!("{tkey}.json"));
    let read_cached = || async {
        tokio::fs::read_to_string(&transcript_file).await.ok().and_then(|s| serde_json::from_str::<Transcript>(&s).ok())
    };
    let cached: Option<Transcript> = if req.refresh { None } else { read_cached().await.filter(|t| !is_stopgap(&req.mode, &t.origin)) };
    let mut meta: Option<youtube::Meta> = None;
    // Ce qui a été traduit et affiché pendant la transcription sert à la passe finale.
    let memo = Arc::new(crate::nmt::Memo::default());
    let mut shown: Vec<Cue> = Vec::new();
    let transcript = match cached {
        Some(t) => {
            progress(0.55, "Transcription déjà faite — traduction seule…".into());
            t
        }
        None => {
            let models = st.cache_dir.join("models");
            let nmt_model = st.config.lock().unwrap().nmt_model.clone();
            let live_dir = (req.translator == "local" && crate::nmt::is_ready(&models, &nmt_model)).then(|| (models.clone(), nmt_model.clone()));
            let rx = join_or_start_hub(st, &id, req, &tkey, work.clone());
            follow_hub(rx, &req.source, target, live_dir, st.playhead(&id), &memo, &mut shown, &progress, &publish).await?
        }
    };
    let Transcript { title, is_live, source_lang, origin, mut cues } = transcript;

    let base = |s: &str| youtube::normalize_lang(s);
    let needs_translation = base(&source_lang) != target;
    let mut translator = "aucun (même langue)".to_string();
    // Pourquoi NLLB a remplacé le modèle d'Ollama, le cas échéant.
    let mut fallback: Option<String> = None;
    if needs_translation {
        match req.translator.as_str() {
            "youtube" => {
                progress(0.6, "Traduction automatique YouTube…".into());
                let meta = match meta.take() {
                    Some(m) => m,
                    None => youtube::metadata(&id).await?,
                };
                let key = youtube::youtube_key(target);
                let track = youtube::Track { key: key.to_string(), lang: target.to_string(), auto: true };
                let manual = meta.subtitles.contains_key(key);
                if !manual && !meta.automatic_captions.contains_key(key) {
                    bail!("YouTube ne propose pas de traduction automatique vers « {target} » pour cette vidéo");
                }
                let track = youtube::Track { auto: !manual, ..track };
                let translated = subs::merge_short(youtube::download_track(&id, &track, &work).await?);
                cues = align(translated, &cues);
                translator = "YouTube".into();
            }
            "local" => {
                let p = progress.clone();
                let sub: Progress = Arc::new(move |f, s| p(0.6 + 0.39 * f, s));
                // On donne au modèle des phrases entières, pas des morceaux de sous-titre, puis on
                // répartit la traduction sur les cues.
                let groups = subs::translation_groups(&cues);
                let lines = spoken_lines(&cues, &groups);
                memo.learn_names(&lines);
                let (src, playhead) = (base(&source_lang), st.playhead(&id));
                let nllb = Nllb {
                    models: st.cache_dir.join("models"),
                    name: st.config.lock().unwrap().nmt_model.clone(),
                    source: src.clone(),
                    target: target.to_string(),
                    memo: memo.clone(),
                };
                let mut llm = None;
                if !llm_name.is_empty() {
                    match crate::llm::Llm::open(st.http.clone(), &llm_name).await {
                        Ok(l) => llm = Some(l),
                        Err(e) => fallback = Some(e.to_string()),
                    }
                }
                let mut texts: Vec<Option<String>> = match llm {
                    // Ce que NLLB a traduit pendant la transcription reste affiché, mais est refait.
                    Some(_) => {
                        tokio::task::spawn_blocking(crate::nmt::release).await?;
                        vec![None; lines.len()]
                    }
                    None => lines.iter().map(|l| crate::nmt::recall(l, &src, target, &memo)).collect(),
                };
                let total = lines.len().max(1);
                // Premier lot plus petit : l'affichage commence plus tôt.
                let mut size = CHUNK / 2;
                loop {
                    // Position relue à chaque lot : la traduction suit l'utilisateur s'il se déplace.
                    let next = next_groups(&cues, &groups, &texts, head_secs(&playhead), size);
                    size = CHUNK;
                    if next.is_empty() {
                        break;
                    }
                    let done = total - texts.iter().filter(|t| t.is_none()).count();
                    let pct = done as f32 / total as f32;
                    let engine = llm.as_ref().map_or("locale", |l| l.label);
                    sub(pct, format!("Traduction {engine} {done}/{total}"));
                    // Une ligne oubliée est redemandée une fois.
                    for _ in 0..2 {
                        let Some(l) = &llm else { break };
                        let left: Vec<usize> = next.iter().copied().filter(|&i| texts[i].is_none()).collect();
                        if left.is_empty() {
                            break;
                        }
                        match l.translate(&lines, &texts, &left, &src, target, &title, &memo).await {
                            Ok(out) => left.into_iter().zip(out).for_each(|(i, t)| texts[i] = t),
                            Err(e) => {
                                fallback = Some(format!("{e:#}"));
                                llm = None;
                            }
                        }
                    }
                    let left: Vec<usize> = next.into_iter().filter(|&i| texts[i].is_none()).collect();
                    if !left.is_empty() {
                        let p = sub.clone();
                        let loading: Progress = Arc::new(move |_, s| p(pct, s));
                        let batch = left.iter().map(|&i| lines[i].clone()).collect();
                        for (i, t) in left.into_iter().zip(nllb.translate(batch, loading).await?) {
                            texts[i] = Some(t);
                        }
                    }
                    publish(assemble(&cues, &groups, &texts, &shown));
                }
                cues = assemble(&cues, &groups, &texts, &[]);
                translator = match (&llm, &fallback) {
                    (Some(l), _) => format!("{} (local)", l.label),
                    (None, Some(why)) => format!("{} — {why}", nllb.label()),
                    (None, None) => nllb.label(),
                };
            }
            engine => {
                let engine = if engine == "claude" { Engine::Claude } else { Engine::Google };
                let label = if engine == Engine::Claude { "Claude" } else { "Google" };
                let p = progress.clone();
                let sub: Progress = Arc::new(move |f, s| p(0.6 + 0.39 * f, s));
                sub(0.0, format!("Traduction via {label}…"));
                let src = if source_lang == "auto" { "auto".to_string() } else { base(&source_lang) };
                let context = translate::TranslationContext {
                    title: title.clone(),
                    voice: req.voice.clone(),
                    addressee: req.addressee.clone(),
                };
                translator = translate::translate_cues(&mut cues, &src, target, engine, st.api_key(), context, sub).await?;
            }
        }
    }

    let result = json!({
        "video_id": id,
        "title": title,
        "is_live": is_live,
        "source_lang": source_lang,
        "target_lang": target,
        "origin": origin,
        "translator": translator,
        "cues": cues,
    });
    // Un dépannage n'est pas gardé : le modèle choisi refera la traduction à la prochaine ouverture.
    if let Some(dir) = cache_file.parent().filter(|_| fallback.is_none()) {
        tokio::fs::create_dir_all(dir).await?;
        tokio::fs::write(&cache_file, serde_json::to_vec(&result)?).await?;
    }
    Ok(result)
}

/// À incrémenter quand le découpage des cues change : les caches écrits avant sont ignorés.
const CACHE_VERSION: u32 = 9;

fn transcript_key(id: &str, req: &JobReq) -> String {
    format!("{id}_{}_{}_v{CACHE_VERSION}", req.mode, req.source)
}

/// Transcription partagée d'une vidéo : lancée une seule fois, suivie par tous les jobs qui en
/// ont besoin (changement de langue en cours de route, regénération…).
struct Hub {
    rx: tokio::sync::watch::Receiver<HubState>,
    task: tokio::task::AbortHandle,
    video: String,
}

#[derive(Default)]
struct HubState {
    /// Segments bruts dans l'ordre d'arrivée (pas forcément chronologique : on commence par
    /// la zone regardée). Liste en ajout seul : un index suffit pour suivre ce qui est nouveau.
    cues: Vec<Cue>,
    lang: Option<String>,
    progress: f32,
    stage: String,
    done: Option<std::result::Result<Arc<Transcript>, String>>,
}

/// Rejoint la transcription en cours pour cette clé, ou en lance une.
fn join_or_start_hub(st: &AppState, id: &str, req: &JobReq, tkey: &str, work: std::path::PathBuf) -> tokio::sync::watch::Receiver<HubState> {
    let mut hubs = st.transcribing.lock().unwrap();
    if let Some(h) = hubs.get(tkey) {
        if !h.task.is_finished() && (!req.refresh || h.rx.borrow().done.is_none()) {
            return h.rx.clone();
        }
    }
    let (tx, rx) = tokio::sync::watch::channel(HubState::default());
    let tx = Arc::new(tx);
    let (st2, id2, req2, tkey2) = (st.clone(), id.to_string(), req.clone(), tkey.to_string());
    let task = tokio::spawn(async move {
        let live = {
            let (t1, t2) = (tx.clone(), tx.clone());
            whisper::Live {
                on_segment: Arc::new(move |c| t1.send_modify(|s| s.cues.push(c))),
                on_language: Arc::new(move |l| {
                    t2.send_modify(|s| {
                        if s.lang.is_none() {
                            s.lang = Some(l);
                        }
                    })
                }),
            }
        };
        let progress: Progress = {
            let t = tx.clone();
            Arc::new(move |f, stage| t.send_modify(|s| {
                s.progress = f;
                s.stage = stage;
            }))
        };
        let result = transcribe_video(&st2, &id2, &req2, &work, &progress, Some(&live)).await;
        let done = match result {
            Ok((t, _meta)) => {
                let file = st2.cache_dir.join("transcripts").join(format!("{tkey2}.json"));
                if let Some(dir) = file.parent() {
                    let _ = tokio::fs::create_dir_all(dir).await;
                }
                let _ = tokio::fs::write(&file, serde_json::to_vec(&t).unwrap_or_default()).await;
                Ok(Arc::new(t))
            }
            Err(e) => Err(format!("{e:#}")),
        };
        tx.send_modify(|s| s.done = Some(done));
    });
    hubs.insert(tkey.to_string(), Hub { rx: rx.clone(), task: task.abort_handle(), video: id.to_string() });
    rx
}

#[derive(Clone, Serialize, Deserialize)]
struct Transcript {
    title: String,
    is_live: bool,
    source_lang: String,
    origin: String,
    cues: Vec<Cue>,
}

/// Les sous-titres automatiques de YouTube, souvent sans ponctuation, se découpent et se
/// traduisent moins bien qu'une transcription Whisper : en mode « auto » ils ne servent que de
/// secours, sauf pour un direct (Whisper a besoin de la vidéo complète).
fn whisper_first(mode: &str, track: &youtube::Track, is_live: bool) -> bool {
    mode == "auto" && track.auto && !is_live
}

/// Résultat de secours en cache (ou écrit par une version qui préférait les sous-titres
/// automatiques) : on ne le réutilise pas, Whisper est retenté.
fn is_stopgap(mode: &str, origin: &str) -> bool {
    mode == "auto" && origin.starts_with("YouTube auto")
}

/// Obtient le texte original : sous-titres manuels de YouTube, sinon Whisper, sinon sous-titres
/// automatiques de YouTube.
async fn transcribe_video(
    st: &AppState,
    id: &str,
    req: &JobReq,
    work: &std::path::Path,
    progress: &Progress,
    live: Option<&whisper::Live>,
) -> Result<(Transcript, youtube::Meta)> {
    progress(0.02, "Lecture des infos YouTube…".into());
    let meta = youtube::metadata(id).await?;
    let is_live = meta.is_live.unwrap_or(false);
    let mut origin = String::new();
    let mut source_lang = req.source.clone();
    let mut cues: Vec<Cue> = Vec::new();

    let track = if req.mode == "whisper" { None } else { youtube::pick_source_track(&meta, &req.source) };
    if track.is_none() && req.mode == "youtube" {
        bail!("Aucun sous-titre YouTube disponible pour cette vidéo — essayez le mode Whisper");
    }
    let (track, fallback) = match track {
        Some(t) if whisper_first(&req.mode, &t, is_live) => (None, Some(t)),
        t => (t, None),
    };
    if let Some(track) = track {
        (cues, origin) = youtube_cues(id, &track, work, progress).await?;
        source_lang = track.lang;
    }

    if cues.is_empty() {
        if is_live {
            bail!("Direct en cours sans sous-titres YouTube : Whisper a besoin de la vidéo complète (réessayez à la fin du live)");
        }
        let whisper = whisper_pipeline(st, id, &req.source, work, progress, live, meta.duration).await;
        match (whisper, fallback) {
            (Ok((whisper_cues, detected)), _) if !whisper_cues.is_empty() => {
                cues = whisper_cues;
                if let (true, Some(lang)) = (source_lang == "auto", detected) {
                    source_lang = lang;
                }
                origin = "Whisper (local)".into();
            }
            // Whisper a échoué ou n'a rien entendu : mieux vaut les sous-titres automatiques que rien.
            (whisper, Some(track)) => {
                let auto = youtube_cues(id, &track, work, progress).await;
                match (auto, whisper) {
                    (Ok((c, o)), _) if !c.is_empty() => (cues, origin, source_lang) = (c, format!("{o}, faute de Whisper"), track.lang),
                    (_, Err(e)) => return Err(e),
                    _ => {}
                }
            }
            (Err(e), None) => return Err(e),
            _ => {}
        }
    }
    if cues.is_empty() {
        bail!("Aucune parole détectée");
    }
    let transcript = Transcript {
        title: meta.title.clone(),
        is_live,
        source_lang,
        origin,
        cues,
    };
    Ok((transcript, meta))
}

/// Télécharge une piste YouTube : sous-titres et libellé de leur origine.
async fn youtube_cues(id: &str, track: &youtube::Track, work: &std::path::Path, progress: &Progress) -> Result<(Vec<Cue>, String)> {
    progress(0.1, format!("Téléchargement des sous-titres YouTube ({})…", track.key));
    let cues = subs::merge_short(youtube::download_track(id, track, work).await?);
    Ok((cues, format!("YouTube {} ({})", if track.auto { "auto" } else { "manuel" }, track.key)))
}

async fn whisper_pipeline(
    st: &AppState,
    id: &str,
    source: &str,
    work: &std::path::Path,
    progress: &Progress,
    live: Option<&whisper::Live>,
    duration: Option<f64>,
) -> Result<(Vec<Cue>, Option<String>)> {
    let size = st.config.lock().unwrap().whisper_model.clone();
    let p = progress.clone();
    let model_progress: Progress = Arc::new(move |f, s| p(0.05 + 0.15 * f, s));
    let model = whisper::ensure_model(&st.cache_dir.join("models"), &size, &model_progress).await?;
    let _ = crate::voice::ensure_model(&st.cache_dir.join("models")).await; // facultatif

    // L'audio est lu en flux, décodé en Rust et transcrit morceau par morceau pendant qu'il arrive.
    progress(0.2, "Connexion au flux audio…".into());
    let stream = Arc::new(whisper::PcmStream::default());
    let feeder = start_audio_feed(id.to_string(), work.to_path_buf(), stream.clone(), st.http.clone());
    // À la fin comme en cas d'annulation : arrête le téléchargement ET la transcription.
    let _guard = OnDrop({
        let stream = stream.clone();
        move || {
            feeder.abort();
            stream.cancel();
        }
    });

    let p = progress.clone();
    let tr_progress: Progress = Arc::new(move |f, s| p(0.2 + 0.4 * f, s));
    let (source, live, s2, head) = (source.to_string(), live.cloned(), stream.clone(), st.playhead(id));
    let asked = source.clone();
    let result = tokio::task::spawn_blocking(move || {
        whisper::transcribe_stream(&model, &s2, &source, duration, &tr_progress, live.as_ref(), &head)
    })
    .await;
    let (cues, lang) = result??;
    // `lang` n'est rempli que si la langue a été détectée.
    let turkish = lang.as_deref().unwrap_or(&asked).starts_with("tr");
    Ok((tidy_cues(cues, turkish), lang))
}

/// Alimente `stream` en PCM 16 kHz, entièrement en Rust (sans ffmpeg) : les segments HLS audio
/// de YouTube sont téléchargés et décodés au fil de l'eau. Si le flux direct échoue, on retombe
/// sur le téléchargement complet de l'audio par yt-dlp, décodé ensuite de la même manière.
fn start_audio_feed(id: String, work: std::path::PathBuf, stream: Arc<whisper::PcmStream>, http: reqwest::Client) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let direct = async {
            let url = youtube::audio_stream_url(&id).await?;
            crate::audio::stream_hls(&http, &url, |pcm| stream.push(pcm)).await
        };
        match direct.await {
            Ok(()) => stream.finish(None),
            Err(_) if stream.len() == 0 => {
                let fallback = async {
                    let path = youtube::download_audio(&id, &work).await?;
                    let pcm = tokio::task::spawn_blocking({
                        let path = path.clone();
                        move || crate::audio::decode_file(&path)
                    })
                    .await?;
                    let _ = tokio::fs::remove_file(&path).await;
                    pcm
                };
                match fallback.await {
                    Ok(pcm) if !pcm.is_empty() => {
                        stream.push(&pcm);
                        stream.finish(None);
                    }
                    Ok(_) => stream.finish(Some("audio vide ou format non pris en charge".into())),
                    Err(e) => stream.finish(Some(format!("{e:#}"))),
                }
            }
            Err(e) => stream.finish(Some(format!("{e:#}"))),
        }
    })
}

/// Segments de Whisper → lignes affichées.
fn tidy_cues(mut raw: Vec<Cue>, turkish: bool) -> Vec<Cue> {
    if turkish {
        subs::repair_turkish(&mut raw);
    }
    subs::merge_short(raw)
}

/// Texte de chaque groupe, avec qui parle et à qui quand la voix l'a dit.
fn spoken_lines(cues: &[Cue], groups: &[std::ops::Range<usize>]) -> Vec<crate::nmt::Line> {
    let who = subs::speakers(cues, groups);
    groups
        .iter()
        .zip(who)
        .map(|(g, (speaker, listener))| crate::nmt::Line { text: subs::group_text(&cues[g.clone()]), speaker, listener })
        .collect()
}

/// Le NMT local et ses réglages pour un job.
struct Nllb {
    models: PathBuf,
    name: String,
    source: String,
    target: String,
    memo: Arc<crate::nmt::Memo>,
}

impl Nllb {
    async fn translate(&self, batch: Vec<crate::nmt::Line>, progress: Progress) -> Result<Vec<String>> {
        crate::nmt::ensure_model(&self.models, &self.name, &progress).await?;
        let (models, name, src, tgt, memo) =
            (self.models.clone(), self.name.clone(), self.source.clone(), self.target.clone(), self.memo.clone());
        let (cancel, _guard) = cancel_flag();
        tokio::task::spawn_blocking(move || {
            crate::nmt::translate_blocking(&models, &name, &batch, &src, &tgt, &memo, &progress, &cancel)
        })
        .await?
    }

    fn label(&self) -> String {
        let opus = self.source == "tr" && crate::nmt::opus_dir(&self.models).is_some();
        format!("NMT local ({}NLLB {})", if opus { "OPUS tr→en + " } else { "" }, self.name)
    }
}

/// Groupes traduits à la fois : assez peu pour suivre la lecture, assez pour un bon débit.
const CHUNK: usize = 16;

/// Position de lecture en secondes (0 si elle est inconnue).
fn head_secs(playhead: &whisper::Playhead) -> f64 {
    match playhead.load(Ordering::Relaxed) {
        u64::MAX => 0.0,
        ms => ms as f64 / 1000.0,
    }
}

/// Prochains groupes à traduire : d'abord à partir de la position de lecture, puis ce qui
/// précède, depuis le début.
fn next_groups(cues: &[Cue], groups: &[std::ops::Range<usize>], texts: &[Option<String>], head: f64, n: usize) -> Vec<usize> {
    let todo = |i: &usize| texts[*i].is_none();
    let split = groups.iter().position(|g| cues[g.end - 1].end > head).unwrap_or(groups.len());
    (split..groups.len()).chain(0..split).filter(todo).take(n).collect()
}

/// Sous-titres à afficher : la traduction des groupes prêts et, pour les autres, ce qui était
/// déjà affiché pendant la transcription (rien ne disparaît de l'écran en attendant).
fn assemble(cues: &[Cue], groups: &[std::ops::Range<usize>], texts: &[Option<String>], shown: &[Cue]) -> Vec<Cue> {
    let mut out = Vec::with_capacity(cues.len());
    for (g, text) in groups.iter().zip(texts) {
        let part = &cues[g.clone()];
        match text {
            Some(t) => {
                let from = out.len();
                out.extend_from_slice(part);
                subs::distribute(t, &mut out[from..]);
            }
            None => {
                let (start, end) = (part[0].start, part[part.len() - 1].end);
                out.extend(shown.iter().filter(|c| (start..end).contains(&((c.start + c.end) / 2.0))).cloned());
            }
        }
    }
    out
}

/// Suit une transcription partagée jusqu'à sa fin. Avec le NMT local, les segments sont traduits
/// au fil de l'eau (ceux proches de la tête de lecture d'abord) et publiés dans le job.
async fn follow_hub(
    mut rx: tokio::sync::watch::Receiver<HubState>,
    source: &str,
    target: &str,
    live_dir: Option<(std::path::PathBuf, String)>,
    playhead: whisper::Playhead,
    memo: &Arc<crate::nmt::Memo>,
    shown: &mut Vec<Cue>,
    progress: &Progress,
    publish: &Publish,
) -> Result<Transcript> {
    let base = |s: &str| youtube::normalize_lang(s);
    let mut seen = 0usize;
    let mut raw: Vec<Cue> = Vec::new();
    loop {
        let (new, lang, done) = {
            let s = rx.borrow_and_update();
            progress(0.2 + 0.4 * s.progress, s.stage.clone());
            (s.cues[seen..].to_vec(), s.lang.clone(), s.done.clone())
        };
        seen += new.len();
        if let Some(done) = done {
            return done.map(|t| (*t).clone()).map_err(|e| anyhow!(e));
        }
        let src = if source == "auto" { lang } else { Some(source.to_string()) };
        if let (Some((models, nllb)), Some(src)) = (&live_dir, src) {
            let fresh = !new.is_empty();
            raw.extend(new);
            raw.sort_by(|a, b| a.start.total_cmp(&b.start));
            // Même découpage que la transcription finale : les phrases coïncident, et la passe
            // finale réutilise leur traduction au lieu de la refaire.
            let cues = tidy_cues(raw.clone(), base(&src) == "tr");
            if base(&src) == target {
                if fresh {
                    *shown = cues;
                    publish(shown.clone());
                }
            } else {
                let groups = subs::translation_groups(&cues);
                let lines = spoken_lines(&cues, &groups);
                memo.learn_names(&lines);
                let mut texts: Vec<Option<String>> = lines.iter().map(|l| crate::nmt::recall(l, &base(&src), target, memo)).collect();
                let next: Vec<usize> = next_groups(&cues, &groups, &texts, head_secs(&playhead), usize::MAX)
                    .into_iter()
                    .filter(|&i| !subs::is_open(&cues, &groups[i]))
                    .take(CHUNK)
                    .collect();
                if !next.is_empty() {
                    let batch: Vec<_> = next.iter().map(|&i| lines[i].clone()).collect();
                    let (models, nllb, src, tgt, memo) = (models.clone(), nllb.clone(), base(&src), target.to_string(), memo.clone());
                    let quiet: Progress = Arc::new(|_, _| {});
                    let (cancel, _guard) = cancel_flag();
                    let out = tokio::task::spawn_blocking(move || {
                        crate::nmt::translate_blocking(&models, &nllb, &batch, &src, &tgt, &memo, &quiet, &cancel)
                    })
                    .await;
                    // En cas d'échec, on attend la suite : la passe finale signalera l'erreur.
                    if let Ok(Ok(out)) = out {
                        for (i, t) in next.into_iter().zip(out) {
                            texts[i] = Some(t);
                        }
                        *shown = assemble(&cues, &groups, &texts, &[]);
                        publish(shown.clone());
                        continue; // encore du travail, peut-être : on n'attend pas Whisper
                    }
                }
            }
        }
        if rx.changed().await.is_err() {
            bail!("transcription interrompue");
        }
    }
}

/// Associe à chaque cue traduite le texte original qui la recouvre dans le temps.
fn align(mut translated: Vec<Cue>, original: &[Cue]) -> Vec<Cue> {
    for t in &mut translated {
        let orig: Vec<&str> = original
            .iter()
            .filter(|o| o.start < t.end && o.end > t.start)
            .map(|o| o.orig.as_str())
            .collect();
        let text = std::mem::take(&mut t.orig);
        t.orig = orig.join(" ");
        t.text = text;
    }
    translated
}


#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start: f64, text: &str) -> Cue {
        Cue { start, end: start + 1.0, orig: text.into(), text: text.into(), voice: None }
    }

    #[test]
    fn whisper_comes_before_automatic_captions() {
        let track = |auto| youtube::Track { key: "en".into(), lang: "en".into(), auto };
        assert!(whisper_first("auto", &track(true), false));
        assert!(!whisper_first("auto", &track(false), false)); // manuels : toujours prioritaires
        assert!(!whisper_first("auto", &track(true), true)); // direct en cours
        assert!(!whisper_first("youtube", &track(true), false));
        assert!(is_stopgap("auto", "YouTube auto (en-orig)") && !is_stopgap("youtube", "YouTube auto (en-orig)"));
        assert!(!is_stopgap("auto", "YouTube manuel (en)") && !is_stopgap("auto", "Whisper (local)"));
    }

    #[test]
    fn translation_starts_at_the_playhead() {
        let cues: Vec<Cue> = (0..5).map(|i| cue(i as f64 * 10.0, "x")).collect();
        let groups: Vec<_> = (0..5).map(|i| i..i + 1).collect();
        let mut texts = vec![None; 5];
        assert_eq!(next_groups(&cues, &groups, &texts, 0.0, 2), [0, 1]);
        assert_eq!(next_groups(&cues, &groups, &texts, 25.0, 3), [3, 4, 0]);
        assert_eq!(next_groups(&cues, &groups, &texts, 999.0, 2), [0, 1]);
        texts[3] = Some("y".into());
        assert_eq!(next_groups(&cues, &groups, &texts, 25.0, 9), [4, 0, 1, 2]);
    }

    #[test]
    fn untranslated_groups_keep_what_was_shown() {
        let cues = vec![cue(0.0, "one"), cue(10.0, "two"), cue(20.0, "three")];
        let groups = vec![0..1, 1..2, 2..3];
        let texts = vec![None, Some("deux".into()), None];
        let live = Cue { text: "un (direct)".into(), ..cue(0.0, "one") };
        let out = assemble(&cues, &groups, &texts, &[live, cue(10.0, "ancien")]);
        assert_eq!(out.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["un (direct)", "deux"]);
    }

    #[tokio::test]
    async fn aborting_a_task_raises_its_cancel_flag() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let (flag, _guard) = cancel_flag();
            let _ = tx.send(flag);
            std::future::pending::<()>().await;
        });
        let flag = rx.await.unwrap();
        assert!(!flag.load(Ordering::Relaxed));
        task.abort();
        let _ = task.await;
        assert!(flag.load(Ordering::Relaxed));
    }
}

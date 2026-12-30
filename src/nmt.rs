//! Traduction neuronale locale (NMT), exécutée par CTranslate2 compilé dans l'app. Hors ligne.
//!
//! - **NLLB-200** (Meta, 200 langues, traduction directe entre toutes) : 600M, 1.3B ou 3.3B,
//!   quantifiés int8.
//! - **OPUS-MT tc-big turc → anglais** (Helsinki, Marian, ~230 Mo) : comprend nettement mieux le
//!   turc (suffixes, subordonnées) que NLLB. Quand la source est le turc, on traduit tr → en avec
//!   OPUS, puis en → langue cible avec NLLB (inutile si la cible est l'anglais).
//!
//! Chaque ligne est découpée en phrases avant traduction : ces modèles ne traduisent souvent
//! que la première (ou la dernière) phrase d'une ligne qui en contient plusieurs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow, bail};
use ct2rs::{ComputeType, Config, TranslationOptions, Translator};
use sentencepiece::SentencePieceProcessor;
use tokio::io::AsyncWriteExt;

use crate::names::{self, Swap};
use crate::translate::Progress;
use crate::voice::Sex;

/// Modèles NLLB proposés : (identifiant, dossier local, dépôt Hugging Face).
pub const MODELS: [(&str, &str, &str); 3] = [
    ("600m", "nllb-200-600m-int8", "JustFrederik/nllb-200-distilled-600M-ct2-int8"),
    ("1.3b", "nllb-200-1.3b-int8", "JustFrederik/nllb-200-distilled-1.3B-ct2-int8"),
    ("3.3b", "nllb-200-3.3b-int8", "OpenNMT/nllb-200-3.3B-ct2-int8"),
];
pub const DEFAULT_MODEL: &str = "1.3b";

/// Tous les NLLB-200 partagent le même SentencePiece ; le dépôt 3.3B ne le fournit pas.
const NLLB_SPM_URL: &str = "https://huggingface.co/JustFrederik/nllb-200-distilled-1.3B-ct2-int8/resolve/main/sentencepiece.bpe.model";

/// Dossier du modèle OPUS-MT tc-big tr → en converti pour CTranslate2 (par l'installateur).
pub const OPUS_TR_EN: &str = "opus-mt-tc-big-tr-en-int8";

fn entry(name: &str) -> (&'static str, &'static str, &'static str) {
    MODELS.iter().copied().find(|(n, _, _)| *n == name).unwrap_or(MODELS[1])
}

/// Fichiers à télécharger pour un modèle NLLB : (nom local, URL).
fn nllb_files(name: &str) -> Vec<(&'static str, String)> {
    let repo = entry(name).2;
    let url = |f: &str| format!("https://huggingface.co/{repo}/resolve/main/{f}");
    if name == "3.3b" {
        vec![
            ("config.json", url("config.json")),
            ("shared_vocabulary.json", url("shared_vocabulary.json")),
            ("sentencepiece.bpe.model", NLLB_SPM_URL.to_string()),
            ("model.bin", url("model.bin")),
        ]
    } else {
        ["config.json", "shared_vocabulary.txt", "sentencepiece.bpe.model", "model.bin"].map(|f| (f, url(f))).to_vec()
    }
}

/// Codes de langue NLLB (FLORES-200).
fn nllb_code(lang: &str) -> Option<&'static str> {
    Some(match lang {
        "ar" => "arb_Arab",
        "fr" => "fra_Latn",
        "en" => "eng_Latn",
        "de" => "deu_Latn",
        "tr" => "tur_Latn",
        "es" => "spa_Latn",
        "pt" => "por_Latn",
        "it" => "ita_Latn",
        "ru" => "rus_Cyrl",
        "pl" => "pol_Latn",
        "nl" => "nld_Latn",
        "fa" => "pes_Arab",
        "ur" => "urd_Arab",
        "hi" => "hin_Deva",
        "bn" => "ben_Beng",
        "ta" => "tam_Taml",
        "te" => "tel_Telu",
        "zh" => "zho_Hans",
        "ja" => "jpn_Jpan",
        "ko" => "kor_Hang",
        "th" => "tha_Thai",
        "vi" => "vie_Latn",
        "id" => "ind_Latn",
        "tl" => "tgl_Latn",
        _ => return None,
    })
}

pub fn model_dir(models_dir: &Path, name: &str) -> PathBuf {
    models_dir.join(entry(name).1)
}

pub fn is_ready(models_dir: &Path, name: &str) -> bool {
    let dir = model_dir(models_dir, name);
    ["config.json", "model.bin", "sentencepiece.bpe.model"].iter().all(|f| dir.join(f).is_file())
        && (dir.join("shared_vocabulary.txt").is_file() || dir.join("shared_vocabulary.json").is_file())
}

/// Modèle OPUS tr → en : dans le cache des modèles, ou livré à côté de l'exécutable
/// (versions Windows / Linux construites par GitHub).
pub fn opus_dir(models_dir: &Path) -> Option<PathBuf> {
    let beside_exe = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("models").join(OPUS_TR_EN)));
    [Some(models_dir.join(OPUS_TR_EN)), beside_exe]
        .into_iter()
        .flatten()
        .find(|d| ["config.json", "model.bin", "source.spm", "target.spm"].iter().all(|f| d.join(f).is_file()))
}

/// Télécharge le modèle NLLB une seule fois dans le cache partagé (hors de l'app :
/// réinstaller l'app ne le retélécharge pas).
pub async fn ensure_model(models_dir: &Path, name: &str, progress: &Progress) -> Result<PathBuf> {
    let dir = model_dir(models_dir, name);
    tokio::fs::create_dir_all(&dir).await?;
    for (file, url) in nllb_files(name) {
        let path = dir.join(file);
        if path.is_file() {
            continue;
        }
        let mut resp = reqwest::get(&url).await?.error_for_status().context("téléchargement du modèle NMT")?;
        let total = resp.content_length().unwrap_or(0);
        let tmp = path.with_extension("part");
        let mut out = tokio::fs::File::create(&tmp).await?;
        let mut got = 0u64;
        while let Some(chunk) = resp.chunk().await? {
            out.write_all(&chunk).await?;
            got += chunk.len() as u64;
            if total > 1 << 20 {
                progress(got as f32 / total as f32, format!("Modèle de traduction : {} / {} Mo", got >> 20, total >> 20));
            }
        }
        out.flush().await?;
        tokio::fs::rename(&tmp, &path).await?;
    }
    Ok(dir)
}

/// NLLB termine souvent les phrases japonaises et chinoises par un point latin : on remet la
/// ponctuation pleine chasse attendue.
fn fix_punctuation(text: &str, target: &str) -> String {
    if !matches!(target, "ja" | "zh") {
        return text.to_string();
    }
    let t = text.trim_end();
    match t.strip_suffix('.').or_else(|| t.strip_suffix("...")) {
        Some(rest) if !rest.ends_with('.') => format!("{rest}。"),
        _ => t.replace("?", "？").replace("!", "！"),
    }
}

/// Découpe une ligne en phrases, en gardant la ponctuation finale avec chaque phrase.
fn split_sentences(line: &str) -> Vec<String> {
    const ENDS: [char; 10] = ['.', '!', '?', '…', '؟', '۔', '。', '！', '？', '।'];
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = line.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        let next = chars.get(i + 1).copied();
        // Fin de phrase : ponctuation suivie d'un espace (ou pleine chasse, qui n'en met pas),
        // hors suite de ponctuations (« ?! », « ... »).
        let full_width = matches!(c, '。' | '！' | '？');
        if ENDS.contains(&c) && next.is_some_and(|n| !ENDS.contains(&n) && (n.is_whitespace() || full_width)) {
            let s = cur.trim().to_string();
            if !s.is_empty() {
                out.push(s);
            }
            cur.clear();
        }
    }
    let s = cur.trim().to_string();
    if !s.is_empty() {
        out.push(s);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Tokeniseur NLLB : `<langue source> pièces… </s>` en entrée ; à la sortie on retire
/// les jetons spéciaux et de langue avant de recoller les pièces SentencePiece.
struct NllbTokenizer {
    sp: SentencePieceProcessor,
    source: Arc<Mutex<&'static str>>,
}

impl ct2rs::Tokenizer for NllbTokenizer {
    fn encode(&self, input: &str) -> Result<Vec<String>> {
        let src = *self.source.lock().map_err(|_| anyhow!("tokeniseur verrouillé"))?;
        let mut tokens = vec![src.to_string()];
        tokens.extend(self.sp.encode(input)?.into_iter().map(|p| p.piece));
        tokens.push("</s>".into());
        Ok(tokens)
    }

    fn decode(&self, tokens: Vec<String>) -> Result<String> {
        let pieces: Vec<String> = tokens.into_iter().filter(|t| !is_special(t) && !is_lang_token(t)).collect();
        Ok(self.sp.decode_pieces(&pieces)?)
    }
}

/// Tokeniseur Marian (OPUS-MT) : SentencePiece source en entrée, cible en sortie.
struct MarianTokenizer {
    source: SentencePieceProcessor,
    target: SentencePieceProcessor,
}

impl ct2rs::Tokenizer for MarianTokenizer {
    fn encode(&self, input: &str) -> Result<Vec<String>> {
        let mut tokens: Vec<String> = self.source.encode(input)?.into_iter().map(|p| p.piece).collect();
        tokens.push("</s>".into());
        Ok(tokens)
    }

    fn decode(&self, tokens: Vec<String>) -> Result<String> {
        let pieces: Vec<String> = tokens.into_iter().filter(|t| !is_special(t)).collect();
        Ok(self.target.decode_pieces(&pieces)?)
    }
}

fn is_special(t: &str) -> bool {
    t.starts_with('<') && t.ends_with('>')
}

fn is_lang_token(t: &str) -> bool {
    // Forme « xxx_Yyyy » (ex. fra_Latn).
    t.len() == 8 && t.as_bytes()[3] == b'_' && t[..3].chars().all(|c| c.is_ascii_lowercase())
}

/// Les modèles sont chargés une fois et restent en mémoire entre deux vidéos.
type Nllb = (PathBuf, Translator<NllbTokenizer>, Arc<Mutex<&'static str>>, SentencePieceProcessor);
static NLLB: Mutex<Option<Nllb>> = Mutex::new(None);
static OPUS: Mutex<Option<(PathBuf, Translator<MarianTokenizer>)>> = Mutex::new(None);
static LAST_USE: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Libère les modèles (0,2–3,5 Go) après 1 min sans traduction ; ils se rechargent en ~1–3 s.
fn start_idle_reaper() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(15));
            let idle = LAST_USE.lock().ok().and_then(|t| *t).is_some_and(|t| t.elapsed().as_secs() > 60);
            if !idle {
                continue;
            }
            // try_lock : on ne libère jamais un modèle en train de traduire.
            let (Ok(mut nllb), Ok(mut opus)) = (NLLB.try_lock(), OPUS.try_lock()) else { continue };
            if nllb.take().is_some() | opus.take().is_some() {
                *LAST_USE.lock().unwrap() = None;
                drop((nllb, opus));
                crate::release_memory();
            }
        });
    });
}

/// Libère tout de suite les modèles s'ils ne servent pas : le modèle d'Ollama a besoin de la place.
pub fn release() {
    if let (Ok(mut nllb), Ok(mut opus)) = (NLLB.try_lock(), OPUS.try_lock()) {
        if nllb.take().is_some() | opus.take().is_some() {
            drop((nllb, opus));
            crate::release_memory();
        }
    }
}

/// Threads de calcul : tous les cœurs jusqu'à 8, puis 4 sur 5 pour laisser de la place à la
/// vidéo et à l'interface. Plafond à 12 : au-delà, aucun gain mesuré (M5 Pro, 15 cœurs).
fn threads(cores: usize) -> usize {
    (cores * 4 / 5).clamp(cores.min(8), 12)
}

fn config() -> Config {
    let threads = threads(std::thread::available_parallelism().map_or(4, |n| n.get()));
    Config { num_threads_per_replica: threads, compute_type: ComputeType::INT8, ..Config::default() }
}

/// Recherche en faisceau plus large = meilleures traductions pour un coût modeste sur des
/// lignes courtes (mesuré : un faisceau de 2 va ~20 % plus vite mais fait des contresens). Pas de pénalité de répétition : dans une chanson, elle est voulue.
fn options() -> TranslationOptions<String, String> {
    TranslationOptions { beam_size: 4, max_decoding_length: 200, ..Default::default() }
}

const BATCH: usize = 16;

/// Le résultat n'intéresse plus personne (autre langue, autre vidéo) : on rend le moteur tout
/// de suite au lieu de finir la traduction.
fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("traduction annulée");
    }
    Ok(())
}

fn nllb_translate(
    dir: &Path,
    sentences: &[Told],
    source: &str,
    target: &str,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    let src = nllb_code(source).ok_or_else(|| anyhow!("langue source inconnue : choisissez-la dans « DE »"))?;
    let tgt = nllb_code(target).ok_or_else(|| anyhow!("langue cible non supportée : {target}"))?;
    let mut guard = NLLB.lock().map_err(|_| anyhow!("moteur de traduction indisponible"))?;
    check(cancel)?; // annulé pendant l'attente du verrou
    if guard.as_ref().is_none_or(|(d, ..)| d != dir) {
        *guard = None; // libère l'ancien modèle avant d'en charger un autre
        progress(0.0, "Chargement du modèle de traduction…".into());
        let sp = SentencePieceProcessor::open(dir.join("sentencepiece.bpe.model"))?;
        let pieces = SentencePieceProcessor::open(dir.join("sentencepiece.bpe.model"))?;
        let source = Arc::new(Mutex::new(src));
        let tokenizer = NllbTokenizer { sp, source: source.clone() };
        *guard = Some((dir.to_path_buf(), Translator::with_tokenizer(dir, tokenizer, &config())?, source, pieces));
    }
    let (_, engine, source, pieces) = guard.as_ref().unwrap();
    *source.lock().unwrap_or_else(|e| e.into_inner()) = src;
    let mut out = Vec::with_capacity(sentences.len());
    for chunk in sentences.chunks(BATCH) {
        check(cancel)?;
        let mut texts = Vec::with_capacity(chunk.len());
        let mut prefixes = Vec::with_capacity(chunk.len());
        for told in chunk {
            let (text, start) = told.frame();
            let mut prefix = vec![tgt.to_string()];
            if !start.is_empty() {
                prefix.extend(pieces.encode(&start)?.into_iter().map(|p| p.piece));
            }
            texts.push(text);
            prefixes.push(prefix);
        }
        // Le début imposé n'est pas répété dans le résultat.
        let res = engine.translate_batch_with_target_prefix(&texts, &prefixes, &options(), None)?;
        if res.len() != chunk.len() {
            bail!("le moteur a renvoyé {} lignes au lieu de {}", res.len(), chunk.len());
        }
        let mut done: Vec<String> = res.into_iter().map(|(text, _)| text.trim().to_string()).collect();
        // Sur une phrase très courte, le propos rapporté revient parfois vide : on la refait nue.
        let empty: Vec<usize> = (0..chunk.len()).filter(|&i| done[i].is_empty() && chunk[i].who.is_some()).collect();
        if !empty.is_empty() {
            let texts: Vec<&str> = empty.iter().map(|&i| chunk[i].text.as_str()).collect();
            let prefixes = vec![vec![tgt.to_string()]; texts.len()];
            for (&i, (text, _)) in empty.iter().zip(engine.translate_batch_with_target_prefix(&texts, &prefixes, &options(), None)?) {
                done[i] = text.trim().to_string();
            }
        }
        out.extend(done.iter().map(|t| fix_punctuation(t, target)));
    }
    Ok(out)
}

fn opus_translate(dir: &Path, sentences: &[String], progress: &Progress, cancel: &AtomicBool) -> Result<Vec<String>> {
    let mut guard = OPUS.lock().map_err(|_| anyhow!("moteur OPUS indisponible"))?;
    check(cancel)?;
    if guard.as_ref().is_none_or(|(d, _)| d != dir) {
        progress(0.0, "Chargement du modèle turc (OPUS-MT)…".into());
        let tokenizer = MarianTokenizer {
            source: SentencePieceProcessor::open(dir.join("source.spm"))?,
            target: SentencePieceProcessor::open(dir.join("target.spm"))?,
        };
        *guard = Some((dir.to_path_buf(), Translator::with_tokenizer(dir, tokenizer, &config())?));
    }
    let (_, engine) = guard.as_ref().unwrap();
    let mut out = Vec::with_capacity(sentences.len());
    for chunk in sentences.chunks(BATCH) {
        check(cancel)?;
        let res = engine.translate_batch(chunk, &options(), None)?;
        if res.len() != chunk.len() {
            bail!("le moteur OPUS a renvoyé {} lignes au lieu de {}", res.len(), chunk.len());
        }
        out.extend(res.into_iter().map(|(text, _)| text.trim().to_string()));
    }
    Ok(out)
}

/// Texte à traduire, avec le genre de qui parle et de qui écoute quand on le connaît.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub text: String,
    pub speaker: Option<Sex>,
    pub listener: Option<Sex>,
}

/// Phrase prête pour le moteur. Deux phrases identiques dites par des voix différentes peuvent
/// s'accorder autrement : elles sont donc distinctes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Unit {
    text: String,
    /// Prénoms turcs protégés dans `masked`.
    masked: String,
    swaps: Vec<Swap>,
    who: Option<(Sex, Sex)>,
}

/// Phrase donnée à NLLB. En arabe, « je » et « tu » s'accordent en genre, ce que ni le turc ni
/// l'anglais ne disent : on présente la phrase comme un propos rapporté (« Zainab told Ahmad: … »)
/// et on impose ce même début à la traduction, que le moteur retire ensuite.
struct Told {
    text: String,
    /// (qui parle, à qui)
    who: Option<(Sex, Sex)>,
}

impl Told {
    fn plain(text: String) -> Self {
        Self { text, who: None }
    }

    /// Texte source encadré et début imposé de la traduction.
    fn frame(&self) -> (String, String) {
        let Some((speaker, listener)) = self.who.filter(|_| !self.text.is_empty()) else { return (self.text.clone(), String::new()) };
        let (from, said) = match speaker {
            Sex::Female => ("Zainab", "قالت زينب"),
            Sex::Male => ("Mustafa", "قال مصطفى"),
        };
        let (to, whom) = match listener {
            Sex::Female => ("Fatima", "لفاطمة"),
            Sex::Male => ("Ahmad", "لأحمد"),
        };
        (format!("{from} told {to}: {}", self.text), format!("{said} {whom}:"))
    }
}

/// Phrases déjà traduites pendant un job. Ces modèles traduisent chaque phrase isolément : la
/// même phrase n'a jamais besoin d'être traduite deux fois (affichage en direct puis passe
/// finale, refrains…). Valable pour un seul couple de langues.
#[derive(Default)]
pub struct Memo {
    done: Mutex<HashMap<Unit, String>>,
    /// Mots courants qui, dans cette vidéo, sont des prénoms.
    names: Mutex<HashSet<usize>>,
}

impl Memo {
    pub fn learn_names(&self, lines: &[Line]) {
        let mut known = self.names.lock().unwrap_or_else(|e| e.into_inner());
        lines.iter().for_each(|l| names::learn(&l.text, &mut known));
    }

    /// Prénoms turcs cités dans ces lignes, sans doublon : (prénom, écriture arabe, genre).
    pub fn names_in(&self, lines: &[Line]) -> Vec<(&'static str, &'static str, Sex)> {
        let known = self.names.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<(&str, &str, Sex)> = Vec::new();
        for name in lines.iter().flat_map(|l| names::found(&l.text, &known)) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    fn done(&self) -> std::sync::MutexGuard<'_, HashMap<Unit, String>> {
        self.done.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn units(&self, line: &Line, source: &str, target: &str) -> Vec<Unit> {
        let known = self.names.lock().unwrap_or_else(|e| e.into_inner());
        split_sentences(&line.text)
            .into_iter()
            .map(|text| {
                let turkish = source == "tr";
                let (masked, swaps) = if turkish { names::mask(&text, &known) } else { (text.clone(), Vec::new()) };
                let called = if turkish { names::called(&text) } else { None };
                // Seul l'arabe utilise l'indice : ailleurs, il ferait traduire deux fois pour rien.
                // Il faut connaître les deux personnes : avec le seul locuteur, NLLB donne son
                // genre aussi à « tu » (une femme qui parle à un homme lui dirait « tu » au féminin).
                let who = line.speaker.zip(called.or(line.listener)).filter(|_| target == "ar");
                Unit { text, masked, swaps, who }
            })
            .collect()
    }
}

/// Traduction de la ligne si toutes ses phrases sont déjà connues.
pub fn recall(line: &Line, source: &str, target: &str, memo: &Memo) -> Option<String> {
    let joiner = if matches!(target, "zh" | "ja" | "th") { "" } else { " " };
    let units = memo.units(line, source, target);
    let done = memo.done();
    let parts: Option<Vec<&str>> =
        units.iter().map(|u| if u.text.is_empty() { Some("") } else { done.get(u).map(String::as_str) }).collect();
    Some(parts?.join(joiner).trim().to_string())
}

/// Phrases des lignes qui restent à traduire, sans doublon, dans l'ordre.
fn missing_units(lines: &[Line], source: &str, target: &str, memo: &Memo) -> Vec<Unit> {
    let mut seen = HashSet::new();
    let all: Vec<Unit> = lines.iter().flat_map(|l| memo.units(l, source, target)).collect();
    let done = memo.done();
    all.into_iter().filter(|u| !u.text.is_empty() && !done.contains_key(u) && seen.insert(u.clone())).collect()
}

/// NLLB met volontiers les noms entre parenthèses, les propos entre guillemets et une espace
/// avant la virgule arabe.
fn tidy_arabic(text: &str, source: &str) -> String {
    let text = if source.contains(['(', ')']) { text.to_string() } else { text.replace(['(', ')'], "") };
    let text = if source.contains(['"', '“', '«']) { text } else { text.replace('"', "") };
    text.replace(" ،", "،").replace(" ؟", "؟").trim().to_string()
}

/// Phrases d'un texte anglais, sans couper après « Mr. ».
fn split_english(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in split_sentences(text) {
        match out.last_mut().filter(|l| ["Mr.", "Mrs.", "Ms.", "Dr."].iter().any(|t| l.split_whitespace().last() == Some(t))) {
            Some(last) => *last = format!("{last} {s}"),
            None => out.push(s),
        }
    }
    out
}

/// Anglais → arabe, phrase par phrase : une ligne turque sans ponctuation donne souvent plusieurs
/// phrases anglaises, et NLLB n'en traduirait qu'une.
fn english_to_arabic(nllb: &Path, input: &[Told], progress: &Progress, cancel: &AtomicBool) -> Result<Vec<String>> {
    let parts: Vec<Vec<Told>> =
        input.iter().map(|t| split_english(&t.text).into_iter().map(|text| Told { text, who: t.who }).collect()).collect();
    let counts: Vec<usize> = parts.iter().map(Vec::len).collect();
    let flat: Vec<Told> = parts.into_iter().flatten().collect();
    let mut done = nllb_translate(nllb, &flat, "en", "ar", progress, cancel)?.into_iter();
    Ok(counts.into_iter().map(|n| done.by_ref().take(n).collect::<Vec<_>>().join(" ")).collect())
}

/// Turc : OPUS tr → en, puis NLLB en → cible, en gardant les prénoms.
fn translate_turkish(
    opus: &Path,
    nllb: &Path,
    units: &[Unit],
    target: &str,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    let masked: Vec<String> = units.iter().map(|u| u.masked.clone()).collect();
    let masked_en = opus_translate(opus, &masked, progress, cancel)?;
    // Anglais avec les vrais prénoms ; si un remplaçant s'est perdu, on traduit la phrase telle quelle.
    let mut english: Vec<Option<String>> = units.iter().zip(&masked_en).map(|(u, en)| names::unmask(en, &u.swaps, false)).collect();
    let lost: Vec<usize> = (0..units.len()).filter(|&i| english[i].is_none()).collect();
    if !lost.is_empty() {
        let raw: Vec<String> = lost.iter().map(|&i| units[i].text.clone()).collect();
        for (&i, en) in lost.iter().zip(opus_translate(opus, &raw, progress, cancel)?) {
            english[i] = Some(en);
        }
    }
    let english: Vec<String> = english.into_iter().map(Option::unwrap_or_default).collect();
    if target == "en" {
        return Ok(english);
    }
    let told = |i: usize, text: &str| Told { text: text.to_string(), who: units[i].who };
    if target != "ar" {
        let input: Vec<Told> = english.into_iter().map(Told::plain).collect();
        return nllb_translate(nllb, &input, "en", target, progress, cancel);
    }
    // Arabe : les remplaçants restent jusqu'au bout, NLLB écorche les prénoms turcs.
    let kept = |i: usize| !units[i].swaps.is_empty() && !lost.contains(&i);
    let input: Vec<Told> = (0..units.len()).map(|i| told(i, if kept(i) { &masked_en[i] } else { &english[i] })).collect();
    let mut out = english_to_arabic(nllb, &input, progress, cancel)?;
    let mut again = Vec::new();
    for i in (0..units.len()).filter(|&i| kept(i)) {
        match names::unmask(&out[i], &units[i].swaps, true) {
            Some(t) => out[i] = t,
            None => again.push(i),
        }
    }
    if !again.is_empty() {
        let input: Vec<Told> = again.iter().map(|&i| told(i, &english[i])).collect();
        for (&i, t) in again.iter().zip(english_to_arabic(nllb, &input, progress, cancel)?) {
            out[i] = t;
        }
    }
    Ok(out)
}

/// Traduit les lignes (bloquant : à appeler depuis `spawn_blocking`) avec le NLLB `nllb`
/// (et OPUS quand la source est le turc). Seules les phrases absentes de `memo` sont calculées,
/// et elles y sont ajoutées. `progress` n'annonce que le chargement des modèles.
pub fn translate_blocking(
    models_dir: &Path,
    nllb: &str,
    lines: &[Line],
    source: &str,
    target: &str,
    memo: &Memo,
    progress: &Progress,
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    check(cancel)?;
    let missing = missing_units(lines, source, target, memo);
    if !missing.is_empty() {
        start_idle_reaper();
        // Aussi au début : après une annulation ou une erreur, le modèle doit quand même être libéré.
        *LAST_USE.lock().unwrap() = Some(std::time::Instant::now());
        let nllb_dir = model_dir(models_dir, nllb);
        let mut translated = match (source == "tr").then(|| opus_dir(models_dir)).flatten() {
            Some(opus) => translate_turkish(&opus, &nllb_dir, &missing, target, progress, cancel)?,
            None => {
                // L'indice de genre est rédigé en anglais : il ne sert que si la source l'est.
                let told = |u: &Unit| Told { text: u.text.clone(), who: u.who.filter(|_| source == "en") };
                let input: Vec<Told> = missing.iter().map(told).collect();
                nllb_translate(&nllb_dir, &input, source, target, progress, cancel)?
            }
        };
        if target == "ar" {
            translated.iter_mut().zip(&missing).for_each(|(t, u)| *t = tidy_arabic(t, &u.text));
        }
        *LAST_USE.lock().unwrap() = Some(std::time::Instant::now());
        memo.done().extend(missing.into_iter().zip(translated));
    }
    lines.iter().map(|l| recall(l, source, target, memo).ok_or_else(|| anyhow!("phrase non traduite"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_count_scales_with_cores() {
        assert_eq!([1, 4, 8, 10, 12, 15, 24].map(super::threads), [1, 4, 8, 8, 9, 12, 12]);
    }

    #[test]
    fn cjk_final_period() {
        assert_eq!(super::fix_punctuation("明天我会在车站等你.", "zh"), "明天我会在车站等你。");
        assert_eq!(super::fix_punctuation("Hello.", "fr"), "Hello.");
    }

    fn line(text: &str) -> Line {
        Line { text: text.into(), ..Default::default() }
    }

    fn know(memo: &Memo, l: &Line, translations: &[&str]) {
        let units = memo.units(l, "en", "fr");
        memo.done().extend(units.into_iter().zip(translations.iter().map(|t| t.to_string())));
    }

    #[test]
    fn memo_skips_known_sentences() {
        let memo = Memo::default();
        know(&memo, &line("Hello."), &["Bonjour."]);
        let lines = [line("Hello. Come here."), line("Come here."), line("")];
        let missing: Vec<String> = missing_units(&lines, "en", "fr", &memo).into_iter().map(|u| u.text).collect();
        assert_eq!(missing, ["Come here."]);
        assert_eq!(recall(&lines[0], "en", "fr", &memo), None);
        know(&memo, &line("Come here."), &["Viens ici."]);
        assert_eq!(recall(&lines[0], "en", "fr", &memo).as_deref(), Some("Bonjour. Viens ici."));
        assert_eq!(recall(&line(""), "en", "fr", &memo).as_deref(), Some(""));
        // Tout est connu : aucun modèle n'est chargé (le dossier n'existe pas).
        let quiet: super::Progress = std::sync::Arc::new(|_, _| {});
        let out = super::translate_blocking("/absent".as_ref(), "1.3b", &lines, "en", "fr", &memo, &quiet, &Default::default());
        assert_eq!(out.unwrap(), ["Bonjour. Viens ici.", "Viens ici.", ""]);
    }

    #[test]
    fn voices_only_matter_in_arabic() {
        let memo = Memo::default();
        let by = |v| Line { speaker: v, listener: Some(Sex::Female), ..line("Yorgunum.") };
        let both = [by(Some(Sex::Male)), by(Some(Sex::Female))];
        assert_eq!(missing_units(&both, "tr", "ar", &memo).len(), 2);
        assert_eq!(missing_units(&both, "tr", "fr", &memo).len(), 1);
        // Une personne interpellée dans la phrase l'emporte sur la déduction par les voix.
        let l = Line { text: "Gel, oğlum.".into(), ..by(Some(Sex::Male)) };
        assert_eq!(memo.units(&l, "tr", "ar")[0].who, Some((Sex::Male, Sex::Male)));
        // Interlocuteur inconnu : pas d'indice.
        let l = Line { speaker: Some(Sex::Female), ..line("Yorgunum.") };
        assert_eq!(memo.units(&l, "tr", "ar")[0].who, None);
    }

    #[test]
    fn arabic_is_tidied() {
        assert_eq!(tidy_arabic("(آليا) ، أين أنتِ ؟", "Alya, neredesin?"), "آليا، أين أنتِ؟");
        assert_eq!(tidy_arabic("نعم (ضحك)", "Evet (gülüyor)"), "نعم (ضحك)");
        assert_eq!(tidy_arabic("\"أنتِ محقة\".", "Haklısın."), "أنتِ محقة.");
    }

    #[test]
    fn english_titles_do_not_end_a_sentence() {
        assert_eq!(split_english("Come here, Mr. Ferit. We need to talk."), ["Come here, Mr. Ferit.", "We need to talk."]);
    }

    #[test]
    fn splits_multi_sentence_lines() {
        assert_eq!(split_sentences("Bunu sana kim söyledi? Ben hiçbir şey bilmiyorum."), ["Bunu sana kim söyledi?", "Ben hiçbir şey bilmiyorum."]);
        assert_eq!(split_sentences("Ne?! Hayır... Gel buraya."), ["Ne?!", "Hayır...", "Gel buraya."]);
        assert_eq!(split_sentences("一个。两个。"), ["一个。", "两个。"]);
        assert_eq!(split_sentences("Pas de ponctuation"), ["Pas de ponctuation"]);
        assert_eq!(split_sentences("3.5 kilo aldım."), ["3.5 kilo aldım."]);
    }
}

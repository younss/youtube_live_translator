//! Traduction par un modèle de langage qui tourne sur ce Mac dans Ollama. Contrairement à NLLB,
//! il lit le dialogue : les répliques voisines, qui parle à qui, les prénoms.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::names;
use crate::nmt::{Line, Memo};
use crate::translate::lang_name;
use crate::voice::Sex;

/// Ollama n'écoute que sur cet ordinateur : rien ne part sur Internet.
const OLLAMA: &str = "http://127.0.0.1:11434";
/// Modèles proposés : nom dans Ollama, nom affiché.
pub const MODELS: &[(&str, &str)] = &[(GEMMA, "Gemma 4"), (HY_MT, "Hy-MT3 7B")];
pub const GEMMA: &str = "gemma4:12b";
/// Modèle spécialisé en traduction : une réplique à la fois, avec la consigne prévue par ses auteurs.
const HY_MT: &str = "hy-mt3:7b";
/// Répliques données pour le contexte, avant et après celles à traduire.
const BEFORE: usize = 8;
const AFTER: usize = 3;

pub struct Llm {
    http: reqwest::Client,
    model: &'static str,
    pub label: &'static str,
}

impl Llm {
    /// Vérifie qu'Ollama est ouvert et que le modèle y est installé.
    pub async fn open(http: reqwest::Client, name: &str) -> Result<Self> {
        let &(model, label) = MODELS.iter().find(|m| m.0 == name).ok_or_else(|| anyhow!("modèle inconnu : {name}"))?;
        let tags = http.get(format!("{OLLAMA}/api/tags")).timeout(Duration::from_secs(3)).send().await;
        let tags: Value = tags.map_err(|_| anyhow!("Ollama est fermé"))?.json().await?;
        let found = tags["models"].as_array().is_some_and(|l| l.iter().any(|m| m["name"] == model));
        if !found {
            bail!("{model} n'est pas installé dans Ollama");
        }
        Ok(Self { http, model, label })
    }

    /// Traduit les lignes `todo`. `done` : traductions déjà faites, pour rester cohérent. Une
    /// ligne oubliée ou visiblement ratée revient à `None`.
    pub async fn translate(
        &self,
        lines: &[Line],
        done: &[Option<String>],
        todo: &[usize],
        source: &str,
        target: &str,
        title: &str,
        memo: &Memo,
    ) -> Result<Vec<Option<String>>> {
        let names = if (source, target) == ("tr", "ar") { memo.names_in(&lines[window(todo, lines.len())]) } else { Vec::new() };
        if self.model == HY_MT {
            let mut out = Vec::with_capacity(todo.len());
            for &i in todo {
                let prompt = single(lines, i, source, target, title, &names);
                let text = self.chat(json!([{ "role": "user", "content": prompt }]), None, 300).await?;
                out.push(accept(&arabic_names(&text, &names), &lines[i].text, target));
            }
            return Ok(out);
        }
        let keys: Vec<String> = todo.iter().map(|&i| key(i, &lines[i].text)).collect();
        let fields: serde_json::Map<String, Value> = keys.iter().map(|k| (k.clone(), json!({ "type": "string" }))).collect();
        let messages = json!([
            { "role": "system", "content": instructions(lines, todo, source, target, title, memo) },
            { "role": "user", "content": dialogue(lines, done, todo, source) },
        ]);
        let text = self.chat(messages, Some(json!({ "type": "object", "properties": fields, "required": keys })), 3000).await?;
        // Une réponse coupée n'est plus du JSON : toutes ses lignes sont à refaire.
        let out: HashMap<String, String> = serde_json::from_str(&text).unwrap_or_default();
        let answer = |i: usize| out.get(&key(i, &lines[i].text)).and_then(|t| accept(&arabic_names(t, &names), &lines[i].text, target));
        Ok(todo.iter().map(|&i| answer(i)).collect())
    }

    async fn chat(&self, messages: Value, format: Option<Value>, max: u32) -> Result<String> {
        let mut body = json!({
            "model": self.model,
            "stream": false,
            "keep_alive": "2m",
            "options": { "temperature": 0, "num_ctx": 6144, "num_predict": max },
            "messages": messages,
        });
        if let Some(format) = format {
            body["format"] = format;
            body["think"] = json!(false);
        }
        let resp = self.http.post(format!("{OLLAMA}/api/chat")).timeout(Duration::from_secs(180)).json(&body).send().await;
        let resp = resp.context("Ollama ne répond plus")?;
        let status = resp.status();
        let v: Value = resp.json().await.context("réponse d'Ollama illisible")?;
        if !status.is_success() {
            bail!("Ollama : {}", v["error"].as_str().unwrap_or("erreur inconnue"));
        }
        Ok(v["message"]["content"].as_str().unwrap_or("").to_string())
    }
}

/// Consigne de Hy-MT3 pour la réplique `i`.
fn single(lines: &[Line], i: usize, source: &str, target: &str, title: &str, names: &[(&str, &str, Sex)]) -> String {
    let who = |s: Option<Sex>| match s {
        Some(Sex::Male) => "a man",
        Some(Sex::Female) => "a woman",
        None => "someone",
    };
    // Sans cette précision, il répond souvent en dialecte égyptien ou levantin.
    let style = if target == "ar" {
        " Use only formal written Arabic (العربية الفصحى), as in news and books, never Egyptian or Levantine dialect."
    } else {
        ""
    };
    let mut s = format!("[Background Information]\nDialogue of the video \"{}\".", title.replace('"', "'"));
    if !names.is_empty() {
        let list: Vec<String> = names.iter().map(|n| format!("{} = {}", n.0, n.1)).collect();
        let _ = write!(s, " First names, never translated: {}.", list.join(", "));
    }
    for (label, range) in [("Previous", i.saturating_sub(6)..i), ("Next", (i + 1).min(lines.len())..(i + 3).min(lines.len()))] {
        let _ = write!(s, "\n{label} lines:");
        for l in &lines[range] {
            let _ = write!(s, "\n{}: {}", who(l.speaker), l.text);
        }
    }
    let l = &lines[i];
    let called = if source == "tr" { names::called(&l.text) } else { None };
    let (speaker, listener) = (l.speaker, called.or(l.listener));
    if speaker.is_some() || listener.is_some() {
        let _ = write!(s, "\nThe line to translate is spoken by {} to {}: make \"I\" and \"you\" agree with it.", who(speaker), who(listener));
    }
    let _ = write!(
        s,
        "\n\nPlease translate the following text into {to}, taking the provided background information into consideration.{style} \
         Only output the translation of the source text.\n\n[Source Text]\n{}",
        l.text,
        to = lang_name(target),
    );
    s
}

/// Il arrive au modèle de laisser un prénom en lettres latines.
fn arabic_names(text: &str, names: &[(&str, &str, Sex)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars().chain(['\n']) {
        if c.is_alphabetic() && !('\u{0600}'..='\u{06FF}').contains(&c) {
            word.push(c);
            continue;
        }
        out.push_str(names.iter().find(|n| n.0 == word).map_or(word.as_str(), |n| n.1));
        word.clear();
        out.push(c);
    }
    out
}

/// Numéro de ligne à largeur fixe. Le modèle doit répondre dans l'ordre des clés du schéma, qui est
/// alphabétique : « 100 » passerait avant « 88 » et décalerait toutes les traductions.
fn id(i: usize) -> String {
    format!("{i:05}")
}

/// Clé de réponse : le numéro et le début de la réplique. En la recopiant, le modèle a sous les yeux
/// ce qu'il traduit ; avec le numéro seul, il lui arrive de se décaler d'une ligne.
fn key(i: usize, text: &str) -> String {
    let start: String = text.chars().filter(|c| c.is_alphanumeric() || *c == ' ').take(30).collect();
    format!("{} {}", id(i), start.trim())
}

fn accept(text: &str, original: &str, target: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let arabic = |c: char| ('\u{0600}'..='\u{06FF}').contains(&c);
    let worded = |t: &str| t.chars().any(char::is_alphabetic);
    let readable = if worded(original) { worded(&text) && (target != "ar" || text.chars().any(arabic)) } else { true };
    // Le modèle a recopié la question (« 00012 [m>f] … ») au lieu d'y répondre.
    let copied = ["[m>", "[f>", "[->"].iter().any(|t| text.contains(t));
    (!text.is_empty() && readable && !copied).then_some(text)
}

fn instructions(lines: &[Line], todo: &[usize], source: &str, target: &str, title: &str, memo: &Memo) -> String {
    let to = if target == "ar" { "Modern Standard Arabic (never a dialect)" } else { lang_name(target) };
    let mut s = format!(
        "You translate the {from} subtitles of the video \"{title}\" into natural {to}.\n\
         The text may come from speech recognition: when a word was misheard, translate what was most likely said.\n\
         Each line is marked [speaker>listener]: m = man, f = woman, - = unknown. Make \"I\" and \"you\" agree with it \
         wherever {to} marks gender.\n\
         Translate idioms by their meaning, not word by word. Keep each translation short. Give exactly one per line id: \
         never merge, skip or explain lines.",
        from = lang_name(source),
        title = title.replace('"', "'"),
    );
    let names = if source == "tr" { memo.names_in(&lines[window(todo, lines.len())]) } else { Vec::new() };
    if !names.is_empty() {
        // Le genre est donné à part : écrit à côté du prénom, il finit dans la traduction.
        if target == "ar" {
            let list: Vec<String> = names.iter().map(|(name, arabic, _)| format!("{name} = {arabic}")).collect();
            let _ = write!(s, "\nFirst names, always written in Arabic exactly so: {}.", list.join(", "));
        } else {
            s.push_str("\nKeep first names as they are, never translate them.");
        }
        for (sex, label) in [(Sex::Female, "women"), (Sex::Male, "men")] {
            let list: Vec<&str> = names.iter().filter(|n| n.2 == sex).map(|n| n.0).collect();
            if !list.is_empty() {
                let _ = write!(s, " These are {label}: {}.", list.join(", "));
            }
        }
    }
    if source == "tr" && target == "ar" {
        s.push_str("\nAfter a name, Hanım = السيدة, Bey = السيد, Ağa = آغا.");
    }
    s
}

/// Les lignes à traduire et leur voisinage.
fn window(todo: &[usize], len: usize) -> std::ops::Range<usize> {
    let (first, last) = (todo.iter().min().copied().unwrap_or(0), todo.iter().max().copied().unwrap_or(0));
    first.saturating_sub(BEFORE)..(last + 1 + AFTER).min(len)
}

fn dialogue(lines: &[Line], done: &[Option<String>], todo: &[usize], source: &str) -> String {
    let sex = |s: Option<Sex>| match s {
        Some(Sex::Male) => 'm',
        Some(Sex::Female) => 'f',
        None => '-',
    };
    let line = |i: usize| {
        let l = &lines[i];
        let called = if source == "tr" { names::called(&l.text) } else { None };
        format!("{} [{}>{}] {}", id(i), sex(l.speaker), sex(called.or(l.listener)), l.text)
    };
    // `todo` peut sauter de la fin de la vidéo au début : seul le voisinage immédiat sert.
    let near = |i: &usize| todo.iter().any(|&t| (*i < t && t - i <= BEFORE) || (*i > t && i - t <= AFTER));
    let mut s = String::from("Neighbouring lines, for context only:\n");
    for i in window(todo, lines.len()).filter(|i| !todo.contains(i)).filter(near) {
        s.push_str(&line(i));
        if let Some(t) = &done[i] {
            let _ = write!(s, "  =>  {t}");
        }
        s.push('\n');
    }
    s.push_str("\nTranslate these lines:\n");
    for &i in todo {
        s.push_str(&line(i));
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, speaker: Option<Sex>, listener: Option<Sex>) -> Line {
        Line { text: text.into(), speaker, listener }
    }

    #[test]
    fn the_model_gets_context_voices_and_names() {
        let (m, f) = (Some(Sex::Male), Some(Sex::Female));
        let mut lines = vec![line("Tamam.", None, None); 20];
        lines[10] = line("Neden yaptın?", f, m);
        lines[11] = line("Sebebini oğlun bilir sadakat hanım", m, None);
        let mut done = vec![None; 20];
        done[10] = Some("لماذا فعلت ذلك؟".to_string());
        let text = dialogue(&lines, &done, &[11], "tr");
        assert!(text.contains("00010 [f>m] Neden yaptın?  =>  لماذا فعلت ذلك؟\n"));
        // Personne interpellée par son nom : on sait à qui il parle.
        assert!(text.ends_with("Translate these lines:\n00011 [m>f] Sebebini oğlun bilir sadakat hanım\n"));
        assert!(!text.contains("\n00002 [") && text.contains("\n00014 [") && !text.contains("\n00015 ["));
        let rules = instructions(&lines, &[11], "tr", "ar", "Uzak Şehir", &Memo::default());
        assert!(rules.contains("exactly so: Sadakat = صداقت.") && rules.contains("women: Sadakat.") && rules.contains("never a dialect"));
        assert!(!instructions(&lines, &[11], "tr", "fr", "x", &Memo::default()).contains("صداقت"));
    }

    #[test]
    fn hy_mt_translates_one_line_with_its_neighbours() {
        let mut lines = vec![line("Tamam.", None, None); 3];
        lines[1] = line("Sebebini oğlun bilir sadakat hanım", Some(Sex::Male), None);
        let text = single(&lines, 1, "tr", "ar", "Uzak Şehir", &[("Sadakat", "صداقت", Sex::Female)]);
        assert!(text.contains("Sadakat = صداقت") && text.contains("spoken by a man to a woman") && text.contains("never Egyptian"));
        assert!(text.ends_with("[Source Text]\nSebebini oğlun bilir sadakat hanım"));
        assert!(!single(&lines, 2, "tr", "ar", "x", &[]).contains("spoken by"));
    }

    #[test]
    fn latin_names_become_arabic() {
        let names = [("Sadakat", "صداقت", Sex::Female), ("Can", "جان", Sex::Male)];
        assert_eq!(arabic_names("يا سيدة Sadakat.", &names).trim(), "يا سيدة صداقت.");
        assert_eq!(arabic_names("Canan و Can", &names).trim(), "Canan و جان");
    }

    #[test]
    fn bad_answers_are_refused() {
        assert_eq!(accept(" نعم\n يا سيدي ", "Evet efendim", "ar").as_deref(), Some("نعم يا سيدي"));
        assert_eq!(accept("Evet efendim", "Evet efendim", "ar"), None);
        assert_eq!(accept("1, 2, 3", "1, 2, 3", "ar").as_deref(), Some("1, 2, 3"));
        assert_eq!(accept("  ", "Evet", "fr"), None);
        assert_eq!(accept("92 [m>-] Beter oğlum. -> يا بني", "Dön.", "ar"), None);
        assert_eq!(accept("[", "Vicdan dedik ya.", "ar"), None);
        assert!(key(88, "Dön.") < key(100, "Ara"));
        assert_eq!(key(7, "\"Kaya!\" dedi"), "00007 Kaya dedi");
    }
}

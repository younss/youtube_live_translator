//! Cues de sous-titres : parsing (WebVTT, json3 YouTube), regroupement et export SRT.

use serde::{Deserialize, Serialize};

use crate::voice::Sex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cue {
    /// Début en secondes.
    pub start: f64,
    /// Fin en secondes.
    pub end: f64,
    /// Texte affiché (traduit si une traduction a été faite).
    pub text: String,
    /// Texte dans la langue d'origine.
    pub orig: String,
    /// Voix d'homme ou de femme, quand la transcription locale a pu l'entendre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<Sex>,
}

impl Cue {
    fn new(start: f64, end: f64, text: String) -> Self {
        Self { start, end, orig: text.clone(), text, voice: None }
    }
}

/// Parse un fichier WebVTT, y compris les sous-titres automatiques "roll-up"
/// de YouTube où chaque cue répète la ligne précédente.
pub fn parse_vtt(src: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut prev_lines: Vec<String> = Vec::new();
    let mut lines = src.lines().peekable();

    while let Some(line) = lines.next() {
        let Some((start, end)) = parse_timing_line(line) else { continue };
        let mut text_lines = Vec::new();
        while let Some(l) = lines.peek() {
            if l.trim().is_empty() && !text_lines.is_empty() {
                break;
            }
            if parse_timing_line(l).is_some() {
                break;
            }
            let clean = strip_tags(lines.next().unwrap()).trim().to_string();
            if !clean.is_empty() {
                text_lines.push(clean);
            }
        }
        // Les cues de 10 ms servent seulement de transition dans les auto-captions.
        if end - start < 0.05 {
            continue;
        }
        let fresh: Vec<&String> = text_lines.iter().filter(|l| !prev_lines.contains(l)).collect();
        if !fresh.is_empty() {
            let text = fresh.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ");
            cues.push(Cue::new(start, end, decode_entities(&text)));
        }
        prev_lines = text_lines;
    }
    clip_overlaps(&mut cues);
    cues
}

fn parse_timing_line(line: &str) -> Option<(f64, f64)> {
    let (a, rest) = line.split_once("-->")?;
    let b = rest.trim().split_whitespace().next()?;
    Some((parse_ts(a.trim())?, parse_ts(b)?))
}

fn parse_ts(s: &str) -> Option<f64> {
    let s = s.replace(',', ".");
    let parts: Vec<&str> = s.split(':').collect();
    let (h, m, sec) = match parts.as_slice() {
        [h, m, s] => (h.parse::<f64>().ok()?, m.parse::<f64>().ok()?, s.parse::<f64>().ok()?),
        [m, s] => (0.0, m.parse::<f64>().ok()?, s.parse::<f64>().ok()?),
        _ => return None,
    };
    Some(h * 3600.0 + m * 60.0 + sec)
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

/// Parse le format json3 de YouTube (`events[].segs[].utf8`).
pub fn parse_json3(src: &str) -> anyhow::Result<Vec<Cue>> {
    #[derive(Deserialize)]
    struct Doc {
        #[serde(default)]
        events: Vec<Event>,
    }
    #[derive(Deserialize)]
    struct Event {
        #[serde(rename = "tStartMs", default)]
        start: f64,
        #[serde(rename = "dDurationMs", default)]
        dur: f64,
        #[serde(default)]
        segs: Vec<Seg>,
    }
    #[derive(Deserialize)]
    struct Seg {
        #[serde(default)]
        utf8: String,
    }

    let doc: Doc = serde_json::from_str(src)?;
    let mut cues: Vec<Cue> = doc
        .events
        .into_iter()
        .filter_map(|e| {
            let text: String = e.segs.iter().map(|s| s.utf8.as_str()).collect();
            let text = text.replace('\n', " ").trim().to_string();
            (!text.is_empty()).then(|| Cue::new(e.start / 1000.0, (e.start + e.dur) / 1000.0, text))
        })
        .collect();
    clip_overlaps(&mut cues);
    Ok(cues)
}

fn clip_overlaps(cues: &mut [Cue]) {
    for i in 0..cues.len().saturating_sub(1) {
        let next_start = cues[i + 1].start;
        if cues[i].end > next_start {
            cues[i].end = next_start.max(cues[i].start + 0.2);
        }
    }
}

fn ends_sentence(text: &str) -> bool {
    // Latin, arabe/persan/ourdou (؟ ۔), CJK pleine chasse (。！？｡), devanagari (। ॥).
    text.trim_end().ends_with(['.', '!', '?', '…', '؟', '۔', '。', '！', '？', '｡', '।', '॥'])
}

/// Largeur d'affichage approximative : un idéogramme CJK / un caractère coréen ou japonais
/// pleine chasse occupe la place de deux lettres latines.
pub fn display_width(text: &str) -> usize {
    text.chars()
        .map(|c| match c as u32 {
            0x1100..=0x115F | 0x2E80..=0x9FFF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFF00..=0xFF60 => 2,
            _ => 1,
        })
        .sum()
}

/// Découpe une traduction en unités à répartir sur plusieurs lignes : des mots pour les
/// écritures avec espaces, des graphèmes pour le chinois, le japonais et le thaï (qui n'en
/// ont pas ; les graphèmes gardent les voyelles et tons thaïs attachés à leur consonne).
fn units(text: &str) -> (Vec<String>, &'static str) {
    use unicode_segmentation::UnicodeSegmentation;
    // Écritures sans espaces entre les mots : chinois, japonais (kana), thaï, lao, khmer, birman.
    let unspaced = |c: char| {
        matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x0E00..=0x0EFF | 0x1780..=0x17FF | 0x1000..=0x109F)
    };
    let total = text.chars().filter(|c| !c.is_whitespace()).count().max(1);
    if text.chars().filter(|&c| unspaced(c)).count() * 2 < total {
        return (text.split_whitespace().map(String::from).collect(), " ");
    }
    (text.graphemes(true).filter(|g| !g.trim().is_empty()).map(String::from).collect(), "")
}

/// Whisper oublie parfois toute ponctuation : un segment turc sans point final, suivi d'un segment
/// qui commence par une majuscule, finit une phrase. Sans ce point, plusieurs phrases (parfois de
/// personnes différentes) seraient traduites d'un bloc.
///
/// Il entend aussi « öldün mü kaldın mı » (« es-tu mort ou vif ? ») à la première personne.
///
/// Enfin, il écorche les prénoms dits seuls (voir [`crate::names::repair_lone`]).
pub fn repair_turkish(cues: &mut [Cue]) {
    let names = crate::names::repair_lone(cues.iter().map(|c| c.orig.as_str()));
    for (c, line) in cues.iter_mut().zip(names) {
        if let Some(line) = line {
            c.text = line.clone();
            c.orig = line;
        }
    }
    for c in cues.iter_mut() {
        for (heard, said) in [("ldüm mü kaldım mı", "ldün mü kaldın mı"), ("ldüm mü kaldı mı", "ldün mü kaldın mı")] {
            if c.orig.contains(heard) {
                c.orig = c.orig.replace(heard, said);
                c.text = c.orig.clone();
            }
        }
    }
    for i in 1..cues.len() {
        let (a, b) = cues.split_at_mut(i);
        let (prev, next) = (&mut a[i - 1], &b[0]);
        let starts = next.orig.trim_start().starts_with(char::is_uppercase) && !crate::names::starts_with_name(&next.orig);
        // Au-delà de 30 s, la suite n'est pas encore transcrite (voir [`is_open`]).
        let follows = next.start - prev.end < 30.0;
        if starts && follows && prev.orig.trim_end().ends_with(char::is_alphanumeric) {
            prev.orig = format!("{}.", prev.orig.trim_end());
            prev.text = prev.orig.clone();
        }
    }
}

/// Deux voix différentes : ce ne sont pas les mots d'une même personne.
fn other_voice(a: &Cue, b: &Cue) -> bool {
    a.voice.zip(b.voice).is_some_and(|(a, b)| a != b)
}

/// Regroupe les fragments très courts (auto-captions mot à mot) en lignes lisibles.
/// Les lignes restent courtes (~2 lignes à l'écran, ≤ 5 s) pour rester calées sur la voix :
/// le contexte nécessaire à la traduction est reconstitué à part, par [`translation_groups`].
pub fn merge_short(cues: Vec<Cue>) -> Vec<Cue> {
    const MAX_CHARS: usize = 84;
    const MAX_SECS: f64 = 5.0;
    let mut out: Vec<Cue> = Vec::new();
    for cue in cues {
        if let Some(last) = out.last_mut() {
            let fits = display_width(&last.orig) + display_width(&cue.orig) < MAX_CHARS
                && cue.end - last.start <= MAX_SECS
                && cue.start - last.end < 1.0
                && !other_voice(last, &cue);
            if fits && !ends_sentence(&last.orig) {
                last.orig = format!("{} {}", last.orig, cue.orig);
                last.text = last.orig.clone();
                last.end = cue.end;
                last.voice = one_voice([last.voice, cue.voice]);
                continue;
            }
        }
        out.push(cue);
    }
    out
}

/// La voix commune à plusieurs morceaux ; `None` s'ils se contredisent.
fn one_voice(voices: impl IntoIterator<Item = Option<Sex>>) -> Option<Sex> {
    let mut known = voices.into_iter().flatten();
    let first = known.next()?;
    known.all(|v| v == first).then_some(first)
}

/// Pour chaque groupe : qui parle, et à qui (déduit de la réplique la plus proche dite par une
/// voix de l'autre genre, à moins de 10 s : dans un dialogue, c'est l'interlocuteur).
pub fn speakers(cues: &[Cue], groups: &[std::ops::Range<usize>]) -> Vec<(Option<Sex>, Option<Sex>)> {
    const NEAR: f64 = 10.0;
    let voices: Vec<Option<Sex>> = groups.iter().map(|g| one_voice(cues[g.clone()].iter().map(|c| c.voice))).collect();
    let answered = |i: usize| {
        let me = voices[i]?;
        let (start, end) = (cues[groups[i].start].start, cues[groups[i].end - 1].end);
        let before = (0..i).rev().take_while(|&j| start - cues[groups[j].end - 1].end < NEAR);
        let after = (i + 1..groups.len()).take_while(|&j| cues[groups[j].start].start - end < NEAR);
        before.chain(after).find_map(|j| voices[j].filter(|&v| v != me))
    };
    (0..groups.len()).map(|i| (voices[i], answered(i))).collect()
}

/// Silence (s) qui sépare deux unités de traduction.
const PAUSE: f64 = 1.2;

/// Découpe les cues en unités de traduction : des phrases entières quand la ponctuation le
/// permet, sinon des blocs bornés par les pauses de la voix. Traduire une ligne isolée (souvent
/// une moitié de phrase) donne des contresens ; traduire la phrase entière, beaucoup moins.
pub fn translation_groups(cues: &[Cue]) -> Vec<std::ops::Range<usize>> {
    const MAX_CHARS: usize = 160;
    const MAX_SECS: f64 = 10.0;
    let mut groups = Vec::new();
    let mut start = 0;
    let mut chars = 0;
    for (i, c) in cues.iter().enumerate() {
        let n = display_width(&c.orig);
        if i > start {
            let prev = &cues[i - 1];
            let split = ends_sentence(&prev.orig)
                || other_voice(prev, c)
                || c.start - prev.end > PAUSE
                || chars + n > MAX_CHARS
                || c.end - cues[start].start > MAX_SECS;
            if split {
                groups.push(start..i);
                start = i;
                chars = 0;
            }
        }
        chars += n + 1;
    }
    if start < cues.len() {
        groups.push(start..cues.len());
    }
    groups
}

/// Phrase peut-être inachevée : pas de ponctuation finale, et la suite n'est pas transcrite
/// (rien après, ou seulement une autre zone de la vidéo, à plus d'une fenêtre Whisper de 30 s).
/// Pendant la transcription, on attend la suite plutôt que de traduire une moitié de phrase.
pub fn is_open(cues: &[Cue], group: &std::ops::Range<usize>) -> bool {
    let last = &cues[group.end - 1];
    !ends_sentence(&last.orig) && cues.get(group.end).is_none_or(|n| n.start - last.end > 30.0)
}

/// Texte source d'un groupe, sur une seule ligne.
pub fn group_text(cues: &[Cue]) -> String {
    cues.iter().map(|c| c.orig.trim()).collect::<Vec<_>>().join(" ").replace('\n', " ")
}

/// Répartit la traduction d'un groupe sur ses cues, au prorata de la longueur du texte source
/// de chacune (coupure entre deux mots) : chaque morceau s'affiche pendant que la phrase
/// correspondante est prononcée, au lieu d'afficher toute la phrase d'avance.
pub fn distribute(translation: &str, cues: &mut [Cue]) {
    let translation = translation.trim();
    let (words, sep) = units(translation);
    if cues.len() <= 1 || words.len() < cues.len() {
        for c in cues.iter_mut() {
            c.text = translation.to_string();
        }
        return;
    }
    let weights: Vec<f64> = cues.iter().map(|c| display_width(&c.orig).max(1) as f64).collect();
    let total_w: f64 = weights.iter().sum();
    let lens: Vec<usize> = words.iter().map(|w| display_width(w) + sep.len()).collect();
    let total_len = lens.iter().sum::<usize>() as f64;
    let (mut from, mut len, mut acc_w) = (0usize, 0usize, 0.0);
    let last = cues.len() - 1;
    for (i, cue) in cues.iter_mut().enumerate() {
        let to = if i == last {
            words.len()
        } else {
            acc_w += weights[i];
            let target = acc_w / total_w * total_len;
            // Au moins un mot par cue, et un mot au moins pour chacune des suivantes.
            let max_to = words.len() - (last - i);
            let mut to = from + 1;
            len += lens[from];
            while to < max_to && ((len + lens[to]) as f64 - target).abs() <= (len as f64 - target).abs() {
                len += lens[to];
                to += 1;
            }
            to
        };
        cue.text = words[from..to].join(sep);
        from = to;
    }
}

pub fn to_srt(cues: &[Cue], field: impl Fn(&Cue) -> &str) -> String {
    fn ts(t: f64) -> String {
        let ms = (t * 1000.0).round() as u64;
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    }
    let mut out = String::new();
    for (i, c) in cues.iter().enumerate() {
        out.push_str(&format!("{}\n{} --> {}\n{}\n\n", i + 1, ts(c.start), ts(c.end), field(c)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vtt_rollup_is_deduplicated() {
        let src = "WEBVTT\n\n00:00:12.559 --> 00:00:14.350 align:start\n \nso<00:00:12.759><c> in</c>\n\n\
                   00:00:14.350 --> 00:00:14.360\nso in\n \n\n\
                   00:00:14.360 --> 00:00:17.029\nso in\ncollege<00:00:15.360><c> I</c>\n";
        let cues = parse_vtt(src);
        let texts: Vec<_> = cues.iter().map(|c| c.orig.as_str()).collect();
        assert_eq!(texts, ["so in", "college I"]);
        assert!((cues[1].start - 14.36).abs() < 1e-6);
    }

    #[test]
    fn merge_joins_fragments_until_punctuation() {
        let cues = vec![
            Cue::new(0.0, 1.0, "Bonjour à".into()),
            Cue::new(1.0, 2.0, "tous.".into()),
            Cue::new(2.0, 3.0, "Suite".into()),
        ];
        let merged = merge_short(cues);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].orig, "Bonjour à tous.");
    }

    #[test]
    fn groups_follow_sentences_and_pauses() {
        let cues = vec![
            Cue::new(0.0, 1.0, "I don't know".into()),
            Cue::new(1.0, 2.0, "why you left.".into()),
            Cue::new(2.1, 3.0, "Come back".into()),
            Cue::new(5.0, 6.0, "tomorrow".into()),
        ];
        assert_eq!(translation_groups(&cues), [0..2, 2..3, 3..4]);
        // « Come back » est suivi d'un silence, pas d'un trou : la phrase est finie.
        assert!(!is_open(&cues, &(0..2)) && !is_open(&cues, &(2..3)) && is_open(&cues, &(3..4)));
        assert_eq!(group_text(&cues[0..2]), "I don't know why you left.");
    }

    #[test]
    fn distribute_splits_by_source_length() {
        let mut cues = vec![Cue::new(0.0, 1.0, "I don't know".into()), Cue::new(1.0, 2.0, "why you left me here.".into())];
        distribute("Je ne sais pas pourquoi tu m'as laissé ici.", &mut cues);
        assert_eq!(cues[0].text, "Je ne sais pas");
        assert_eq!(cues[1].text, "pourquoi tu m'as laissé ici.");
        // Traduction trop courte pour être répartie : chaque cue reçoit tout.
        distribute("Non.", &mut cues);
        assert!(cues.iter().all(|c| c.text == "Non."));
    }

    #[test]
    fn srt_timestamps() {
        let srt = to_srt(&[Cue::new(3661.5, 3662.25, "x".into())], |c| &c.text);
        assert!(srt.contains("01:01:01,500 --> 01:01:02,250"));
    }
}

#[cfg(test)]
mod script_tests {
    use super::*;

    fn cue(s: f64, e: f64, t: &str) -> Cue {
        Cue { start: s, end: e, text: t.into(), orig: t.into(), voice: None }
    }

    #[test]
    fn distributes_cjk_without_spaces() {
        let mut cues = vec![cue(0.0, 1.0, "hello there"), cue(1.0, 2.0, "my friend")];
        distribute("こんにちは友達", &mut cues);
        assert!(!cues[0].text.is_empty() && !cues[1].text.is_empty());
        assert_eq!(format!("{}{}", cues[0].text, cues[1].text), "こんにちは友達");
    }

    #[test]
    fn thai_keeps_combining_marks_attached() {
        let mut cues = vec![cue(0.0, 1.0, "aaaa"), cue(1.0, 2.0, "bbbb")];
        distribute("สวัสดีครับ", &mut cues);
        assert_eq!(format!("{}{}", cues[0].text, cues[1].text), "สวัสดีครับ");
        // Aucune ligne ne commence par une voyelle ou un ton isolé (U+0E31, U+0E34..U+0E3A, U+0E47..U+0E4E).
        for c in &cues {
            let first = c.text.chars().next().unwrap() as u32;
            assert!(!(first == 0x0E31 || (0x0E34..=0x0E3A).contains(&first) || (0x0E47..=0x0E4E).contains(&first)));
        }
    }

    #[test]
    fn width_and_sentence_ends() {
        assert_eq!(display_width("ab"), 2);
        assert_eq!(display_width("日本"), 4);
        assert!(ends_sentence("ありがとう。") && ends_sentence("क्या हाल है।") && ends_sentence("好吗？"));
    }

    #[test]
    fn missing_periods_and_voices_split_lines() {
        use Sex::{Female as F, Male as M};
        let say = |s: f64, t: &str, v| Cue { voice: v, ..cue(s, s + 1.0, t) };
        let mut cues = vec![
            say(0.0, "neden yaptın", Some(F)),
            say(1.0, "Sebebini oğlun", Some(M)),
            say(2.0, "Cihan bilir", Some(M)),
            say(3.0, "ama söylemez", Some(F)),
        ];
        repair_turkish(&mut cues);
        let texts: Vec<&str> = cues.iter().map(|c| c.orig.as_str()).collect();
        let mut idiom = [say(0.0, "Öldüm mü kaldı mı diye koştum geldim.", None)];
        repair_turkish(&mut idiom);
        assert_eq!(idiom[0].orig, "Öldün mü kaldın mı diye koştum geldim.");
        // « Cihan » : une majuscule de prénom ne commence pas forcément une phrase.
        assert_eq!(texts, ["neden yaptın.", "Sebebini oğlun", "Cihan bilir", "ama söylemez"]);
        assert_eq!(translation_groups(&cues), [0..1, 1..3, 3..4]);
        assert_eq!(merge_short(cues).len(), 3);
    }

    #[test]
    fn dialogue_tells_who_talks_to_whom() {
        use Sex::{Female as F, Male as M};
        let say = |s: f64, v| Cue { voice: v, ..cue(s, s + 1.0, "Tamam.") };
        let cues = [say(0.0, Some(M)), say(2.0, Some(F)), say(4.0, None), say(30.0, Some(F))];
        let groups = translation_groups(&cues);
        assert_eq!(speakers(&cues, &groups), [(Some(M), Some(F)), (Some(F), Some(M)), (None, None), (Some(F), None)]);
        assert_eq!(one_voice([Some(M), None, Some(F)]), None);
        assert_eq!(one_voice([None, Some(F)]), Some(F));
    }
}

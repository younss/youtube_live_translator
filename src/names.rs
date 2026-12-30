//! Prénoms turcs : les traducteurs les prennent pour des mots (Yağmur → « pluie », Umut →
//! « espoir ») ou les écorchent. On les remplace, le temps de la traduction, par des prénoms que
//! les modèles rendent toujours de la même façon, puis on remet le vrai.

use std::collections::{HashMap, HashSet};

use crate::voice::Sex::{self, Female as F, Male as M};

/// (prénom, écriture arabe, genre — celui des héros de série les plus courants pour les prénoms
/// mixtes, est-ce aussi un mot courant ?)
type Name = (&'static str, &'static str, Sex, bool);
const NAMES: &[Name] = &[
    ("Alya", "عليا", F, false), ("Aslı", "أصلي", F, false), ("Asya", "آسيا", F, false), ("Aylin", "أيلين", F, false),
    ("Ayla", "أيلا", F, false), ("Ayşe", "عائشة", F, false), ("Aysel", "أيسل", F, false), ("Azra", "عذراء", F, false),
    ("Bahar", "بهار", F, true), ("Banu", "بانو", F, false), ("Begüm", "بيغوم", F, false), ("Belgin", "بلغين", F, false),
    ("Beren", "بيرين", F, false), ("Berrin", "بيرين", F, false), ("Büşra", "بشرى", F, false), ("Buse", "بوسيه", F, false),
    ("Canan", "جنان", F, false), ("Cemre", "جمرة", F, false), ("Ceren", "جيرين", F, false), ("Ceyda", "جيدا", F, false),
    ("Damla", "داملا", F, true), ("Defne", "دفنة", F, true), ("Derya", "ديريا", F, true), ("Didem", "ديدم", F, false),
    ("Dilara", "ديلارا", F, false), ("Dilan", "ديلان", F, false), ("Duygu", "دويغو", F, true), ("Ebru", "إيبرو", F, false),
    ("Ece", "إيجه", F, false), ("Eda", "إيدا", F, false), ("Elif", "إليف", F, false), ("Emine", "أمينة", F, false),
    ("Esma", "أسماء", F, false), ("Esra", "إسراء", F, false), ("Eylül", "أيلول", F, true), ("Ezgi", "إزغي", F, true),
    ("Fatma", "فاطمة", F, false), ("Feride", "فريدة", F, false), ("Feyza", "فايزة", F, false), ("Fidan", "فيدان", F, true),
    ("Gamze", "غمزة", F, true), ("Gizem", "غيزم", F, true), ("Gonca", "غونجا", F, true), ("Gül", "جول", F, true),
    ("Gülsüm", "كلثوم", F, false), ("Hande", "هاندا", F, false), ("Hatice", "خديجة", F, false), ("Hazal", "هازال", F, false),
    ("Hülya", "هوليا", F, true), ("Hürrem", "هُرّم", F, false), ("İpek", "إيبك", F, true), ("İrem", "إيرم", F, false),
    ("Kader", "قدر", F, true), ("Lale", "لاله", F, true), ("Leyla", "ليلى", F, false), ("Melek", "ملك", F, true),
    ("Melike", "مليكة", F, false), ("Meltem", "ملتم", F, true), ("Meryem", "مريم", F, false), ("Mine", "مينا", F, false),
    ("Naz", "ناز", F, true), ("Nazlı", "نازلي", F, true), ("Nare", "ناره", F, false), ("Nermin", "نرمين", F, false),
    ("Neslihan", "نسليهان", F, false), ("Nihan", "نيهان", F, false), ("Nilgün", "نيلغون", F, false), ("Nur", "نور", F, true),
    ("Özge", "أوزغه", F, false), ("Özlem", "أوزلم", F, true), ("Pınar", "بينار", F, true), ("Reyhan", "ريحان", F, true),
    ("Reyyan", "ريان", F, false), ("Sedef", "صدف", F, true), ("Selin", "سيلين", F, false), ("Selma", "سلمى", F, false),
    ("Serap", "سراب", F, true), ("Sevda", "سيفدا", F, true), ("Seyran", "سيران", F, false), ("Sıla", "سيلا", F, true),
    ("Sibel", "سيبيل", F, false), ("Songül", "سونغول", F, false), ("Suna", "سونا", F, false), ("Şirin", "شيرين", F, true),
    ("Tuğba", "توبا", F, false), ("Yağmur", "ياغمور", F, true), ("Yasemin", "ياسمين", F, true), ("Yıldız", "يلدز", F, true),
    ("Zehra", "زهرة", F, false), ("Zerrin", "زرين", F, false), ("Zeynep", "زينب", F, false), ("Züleyha", "زليخة", F, false),
    ("Ahmet", "أحمد", M, false), ("Ali", "علي", M, false), ("Alihan", "عليهان", M, false), ("Alp", "ألب", M, false),
    ("Aras", "أراس", M, false), ("Arda", "أردا", M, false), ("Aslan", "أصلان", M, true), ("Ateş", "أتيش", M, true),
    ("Aziz", "عزيز", M, true), ("Baran", "باران", M, false), ("Barış", "باريش", M, true), ("Berk", "بيرك", M, false),
    ("Boran", "بوران", M, false), ("Burak", "بوراك", M, false), ("Can", "جان", M, true), ("Cem", "جيم", M, false),
    ("Cemal", "جمال", M, false), ("Cemil", "جميل", M, false), ("Cihan", "جيهان", M, true), ("Demir", "دمير", M, true),
    ("Deniz", "دنيز", M, true), ("Devran", "دوران", M, false), ("Doğan", "دوغان", M, true), ("Ecmel", "أجمل", M, false),
    ("Efe", "إيفه", M, false), ("Emir", "أمير", M, true), ("Emre", "إمره", M, false), ("Engin", "إنجين", M, true),
    ("Ercan", "إرجان", M, false), ("Erdem", "أردم", M, true), ("Eren", "إيرين", M, false), ("Erhan", "إرهان", M, false),
    ("Erkan", "إركان", M, false), ("Fatih", "فاتح", M, true), ("Ferhat", "فرهاد", M, false), ("Ferit", "فريد", M, false),
    ("Fırat", "فرات", M, true), ("Fikret", "فكرت", M, false), ("Hakan", "هاكان", M, true), ("Halil", "خليل", M, false),
    ("Halis", "خالص", M, true), ("Hasan", "حسن", M, false), ("Hüseyin", "حسين", M, false), ("İbrahim", "إبراهيم", M, false),
    ("İlyas", "إلياس", M, false), ("İsmail", "إسماعيل", M, false), ("Kadir", "قدير", M, true), ("Kaan", "كان", M, false),
    ("Kaya", "كايا", M, true), ("Kemal", "كمال", M, false), ("Kenan", "كنان", M, false), ("Kerem", "كرم", M, true),
    ("Kerim", "كريم", M, false), ("Koray", "كوراي", M, false), ("Levent", "ليفنت", M, false), ("Mahmut", "محمود", M, false),
    ("Mehmet", "محمد", M, false), ("Mert", "مرت", M, true), ("Metin", "متين", M, true), ("Miran", "ميران", M, false),
    ("Murat", "مراد", M, false), ("Mustafa", "مصطفى", M, false), ("Nuh", "نوح", M, false), ("Oğuz", "أوغوز", M, false),
    ("Onur", "أونور", M, true), ("Orhan", "أورهان", M, false), ("Osman", "عثمان", M, false), ("Ozan", "أوزان", M, true),
    ("Ömer", "عمر", M, false), ("Özgür", "أوزغور", M, true), ("Polat", "بولات", M, false), ("Poyraz", "بويراز", M, true),
    ("Ramazan", "رمضان", M, true), ("Rüzgar", "روزغار", M, true), ("Sadakat", "صداقت", F, true), ("Sancar", "سنجر", M, false),
    ("Savaş", "سافاش", M, true), ("Selim", "سليم", M, false), ("Serdar", "سردار", M, false), ("Serkan", "سركان", M, false),
    ("Sinan", "سنان", M, false), ("Süleyman", "سليمان", M, false), ("Şahin", "شاهين", M, true), ("Tarık", "طارق", M, false),
    ("Timur", "تيمور", M, false), ("Tolga", "تولغا", M, false), ("Umut", "أوموت", M, true), ("Volkan", "فولكان", M, true),
    ("Yaman", "يامان", M, true), ("Yavuz", "ياووز", M, true), ("Yiğit", "ييت", M, true), ("Yılmaz", "يلماز", M, true),
    ("Yusuf", "يوسف", M, false), ("Zafer", "ظفر", M, true),
    ("Mirza", "ميرزا", M, false), ("Bora", "بورا", M, false), ("Albora", "ألبورا", M, false), ("Yalçın", "يالتشين", M, false),
    ("Nadim", "نديم", M, false), ("Nedim", "نديم", M, false), ("Pakize", "باكيزة", F, false), ("Mercan", "مرجان", F, true),
    ("Abdullah", "عبد الله", M, false), ("Abidin", "عابدين", M, false), ("Kazım", "كاظم", M, false), ("Orhun", "أورهون", M, false),
    ("Hira", "هيرا", F, false), ("İfakat", "إفاقت", F, false), ("Latif", "لطيف", M, false), ("Asuman", "أسومان", F, false),
    ("Şermin", "شرمين", F, false), ("Tahir", "طاهر", M, false), ("Vedat", "وداد", M, false), ("Nefes", "نفس", F, true),
    ("Hancer", "خنجر", F, false), ("Hançer", "خنجر", F, true), ("Şakir", "شاكر", M, false), ("Cevdet", "جودت", M, false),
    ("Rıza", "رضا", M, false), ("Nihat", "نهاد", M, false), ("Azize", "عزيزة", F, false), ("Harun", "هارون", M, false),
    ("Gülizar", "غوليزار", F, false), ("Kudret", "قدرت", M, true),
];

/// Remplaçants rendus à l'identique par OPUS-MT et NLLB (vérifié avec les suffixes turcs).
const STANDINS: [(&str, &str, Sex); 4] =
    [("Leyla", "ليلى", F), ("Fatma", "فاطمة", F), ("Mustafa", "مصطفى", M), ("Karim", "كريم", M)];

/// Mots par lesquels on interpelle quelqu'un, et son genre.
const CALLS: &[(&str, Sex)] = &[
    ("kızım", F), ("abla", F), ("ablacığım", F), ("anne", F), ("anneciğim", F), ("hanımefendi", F), ("karıcığım", F),
    ("teyze", F), ("yenge", F), ("hala", F), ("hanım", F), ("hanımım", F),
    ("oğlum", M), ("abi", M), ("ağabey", M), ("baba", M), ("babacığım", M), ("beyefendi", M), ("kocacığım", M),
    ("amca", M), ("dayı", M), ("bey", M), ("ağa", M), ("ağam", M), ("beyim", M),
];
const TITLES: [&str; 7] = ["bey", "hanım", "ağa", "abi", "abla", "hoca", "efendi"];

/// Prénom protégé : indices dans [`STANDINS`] et [`NAMES`].
pub type Swap = (usize, usize);

fn find(word: &str) -> Option<usize> {
    NAMES.iter().position(|n| n.0 == word)
}

/// Le mot suivant est-il un titre (« Nare hanım ») ? Whisper n'y met pas toujours la majuscule.
fn titled(s: &str, all: &[(usize, usize)], i: usize) -> bool {
    all.get(i + 1).is_some_and(|&(c, d)| s[all[i].1..c].trim().is_empty() && TITLES.contains(&s[c..d].to_lowercase().as_str()))
}

/// Prénom au rang `i` de la phrase. Devant un titre, il peut être écrit sans majuscule
/// (« sadakat hanım »).
fn name_at(s: &str, all: &[(usize, usize)], i: usize) -> Option<usize> {
    let word = &s[all[i].0..all[i].1];
    find(word).or_else(|| {
        let first = word.chars().next().filter(|c| c.is_lowercase() && titled(s, all, i))?;
        let upper = match first {
            'i' => 'İ'.to_string(),
            c => c.to_uppercase().collect(),
        };
        find(&(upper + &word[first.len_utf8()..]))
    })
}

/// Mots de la phrase : (début, fin) en octets.
fn words(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices().chain([(s.len(), ' ')]) {
        match (c.is_alphabetic(), start) {
            (true, None) => start = Some(i),
            (false, Some(a)) => {
                out.push((a, i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// Le mot est-il ici un prénom à coup sûr ? (majuscule en milieu de phrase, suffixe après
/// apostrophe, « Yağmur, … », « Umut Bey »)
fn evident(s: &str, all: &[(usize, usize)], i: usize) -> bool {
    let (a, b) = all[i];
    i > 0 && !s[..a].trim_end().ends_with(['.', '!', '?', '…', ':', '"'])
        || s[b..].starts_with(['\'', '’', ','])
        || titled(s, all, i)
}

pub fn starts_with_name(s: &str) -> bool {
    words(s).first().is_some_and(|&(a, b)| find(&s[a..b]).is_some())
}

/// Prénoms-mots courants dont le texte prouve ailleurs que ce sont des prénoms.
pub fn learn(text: &str, known: &mut HashSet<usize>) {
    let all = words(text);
    for i in 0..all.len() {
        if let Some(n) = name_at(text, &all, i).filter(|&n| NAMES[n].3) {
            if !known.contains(&n) && evident(text, &all, i) {
                known.insert(n);
            }
        }
    }
}

/// Prénom à protéger au rang `i` : un mot courant ne compte que si le texte prouve que c'en est un.
fn protected(s: &str, all: &[(usize, usize)], i: usize, known: &HashSet<usize>) -> Option<usize> {
    name_at(s, all, i).filter(|n| !NAMES[*n].3 || known.contains(n) || evident(s, all, i))
}

/// Prénoms de la phrase : (prénom, écriture arabe, genre).
pub fn found(s: &str, known: &HashSet<usize>) -> Vec<(&'static str, &'static str, Sex)> {
    let all = words(s);
    (0..all.len()).filter_map(|i| protected(s, &all, i, known)).map(|n| (NAMES[n].0, NAMES[n].1, NAMES[n].2)).collect()
}

/// Remplace les prénoms de la phrase turque (deux par genre au plus).
pub fn mask(s: &str, known: &HashSet<usize>) -> (String, Vec<Swap>) {
    let all = words(s);
    let mut swaps: Vec<Swap> = Vec::new();
    let mut out = String::with_capacity(s.len());
    let mut from = 0;
    for (i, &(a, b)) in all.iter().enumerate() {
        let Some(n) = protected(s, &all, i, known) else { continue };
        let standin = match swaps.iter().find(|w| w.1 == n) {
            Some(w) => w.0,
            None => {
                let free = (0..STANDINS.len()).find(|&k| STANDINS[k].2 == NAMES[n].2 && !swaps.iter().any(|w| w.0 == k));
                let Some(k) = free else { continue };
                swaps.push((k, n));
                k
            }
        };
        out.push_str(&s[from..a]);
        out.push_str(STANDINS[standin].0);
        from = b;
        // Sans majuscule, « ağa bak » se lit « regarde le réseau ».
        if let Some(&(c, d)) = all.get(i + 1).filter(|&&(c, d)| &s[c..d] == "ağa" && titled(s, &all, i)) {
            out.push_str(&s[b..c]);
            out.push_str("Ağa");
            from = d;
        }
    }
    out.push_str(&s[from..]);
    (out, swaps)
}

/// Remet les vrais prénoms dans une traduction (`arabic` : écriture arabe). `None` si un
/// remplaçant s'est perdu en route.
pub fn unmask(s: &str, swaps: &[Swap], arabic: bool) -> Option<String> {
    let mut out = s.to_string();
    // En deux temps : un vrai prénom peut être aussi un remplaçant.
    let mark = |i: usize| char::from_u32(0xE000 + i as u32).unwrap_or(' ').to_string();
    for (i, &(k, _)) in swaps.iter().enumerate() {
        let standin = if arabic { STANDINS[k].1 } else { STANDINS[k].0 };
        if !out.contains(standin) {
            return None;
        }
        out = out.replace(standin, &mark(i));
    }
    for (i, &(_, n)) in swaps.iter().enumerate() {
        out = out.replace(&mark(i), if arabic { NAMES[n].1 } else { NAMES[n].0 });
    }
    Some(out)
}

/// Genre de la personne interpellée dans la phrase (« Alya, neredesin? », « Gel, oğlum. »,
/// « Nankör sensin Nare hanım »).
pub fn called(s: &str) -> Option<Sex> {
    // Le verbe finit la phrase turque : un nom suivi d'un titre après lui interpelle quelqu'un.
    let all = words(s);
    if all.len() > 2 && titled(s, &all, all.len() - 2) {
        let (a, b) = all[all.len() - 1];
        let title = s[a..b].to_lowercase();
        if let Some(call) = CALLS.iter().find(|c| c.0 == title) {
            return Some(call.1);
        }
    }
    if !s.contains(',') {
        return None;
    }
    s.split(',').find_map(|part| {
        let w: Vec<&str> = words(part).into_iter().map(|(a, b)| &part[a..b]).collect();
        let last = *w.last().filter(|_| w.len() <= 3)?;
        let call = CALLS.iter().find(|c| c.0 == last.to_lowercase()).map(|c| c.1);
        call.or_else(|| find(last).filter(|_| w.len() == 1).map(|n| NAMES[n].2))
    })
}

/// Vrais mots, souvent dits seuls, qui ressemblent à un prénom de [`NAMES`].
const REAL_WORDS: &[&str] = &[
    "ara", "arama", "asla", "bana", "bari", "belki", "belli", "burada", "burası", "buraya", "burda", "cemaat", "defol",
    "deme", "demek", "demin", "devam", "doğru", "duydum", "duydun", "duydunuz", "duyma", "duyuyorum", "elim", "emin",
    "eminim", "engel", "erkek", "erken", "eyle", "güldü", "güldüm", "hadi", "hakim", "haklı", "haklısın", "hala", "hani",
    "hanım", "haram", "hasta", "hastane", "hayır", "hazır", "kadar", "kadın", "kaydı", "kaydır", "kaybol", "kayıp", "kayıt",
    "kaza", "kendi", "kendim", "kendin", "kork", "korkma", "merak", "merhaba", "merhem", "mermi", "neden", "nedir", "nefret",
    "neren", "neyse", "nihayet", "oğul", "oğlum", "onu", "onun", "özledim", "özür", "polis", "savcı", "sana", "selam", "serin",
    "serum", "sevdim", "sevgi", "sevin", "şahit", "şaka", "tahmin", "tamam", "umarım", "yalan", "yalnız", "yarın", "yavaş",
    "yavrum", "yılan", "zehir", "zerre",
];

fn lower(word: &str) -> String {
    word.replace('I', "ı").replace('İ', "i").to_lowercase()
}

/// Nombre de lettres à changer, ajouter ou retirer pour passer d'un mot à l'autre.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(x != y)).min(above + 1).min(row[j] + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

/// Whisper écorche les prénoms appelés seuls, faute de phrase autour (« Kayın. » pour « Kaya. »).
/// Corrige les lignes faites d'un seul mot, éventuellement répété, quand il ressemble à un prénom
/// entendu au moins [`HEARD`] fois dans la vidéo. Les phrases ne sont jamais touchées.
pub fn repair_lone<'a>(lines: impl Iterator<Item = &'a str> + Clone) -> Vec<Option<String>> {
    const HEARD: usize = 5;
    let mut heard: HashMap<usize, usize> = HashMap::new();
    for line in lines.clone() {
        for n in words(line).into_iter().filter_map(|(a, b)| find(&line[a..b])) {
            *heard.entry(n).or_default() += 1;
        }
    }
    let names: Vec<(usize, Vec<char>)> =
        heard.into_iter().filter(|h| h.1 >= HEARD).map(|h| (h.0, lower(NAMES[h.0].0).chars().collect())).collect();
    let meant = |word: &str| {
        let w: Vec<char> = lower(word).chars().collect();
        if REAL_WORDS.contains(&lower(word).as_str()) || NAMES.iter().any(|n| lower(n.0).chars().eq(w.iter().copied())) {
            return None;
        }
        // Un prénom suivi d'un suffixe (« Kayaya », « Canım ») a été bien entendu.
        let close = |n: &[char]| n.len() >= 4 && w.len() >= 3 && w[..3] == n[..3] && !w.starts_with(n) && distance(&w, n) <= 2;
        let mut found = names.iter().filter(|n| close(&n.1));
        // Deux prénoms possibles : on ne tranche pas.
        found.next().filter(|_| found.next().is_none()).map(|n| NAMES[n.0].0)
    };
    lines
        .map(|line| {
            let all = words(line);
            let &(a, b) = all.first()?;
            let word = &line[a..b];
            all.iter().all(|&(c, d)| &line[c..d] == word).then(|| meant(word)).flatten().map(|name| line.replace(word, name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misheard_name_alone_is_repaired() {
        let fix = |heard: usize, line: &str| {
            let mut lines = vec!["Kaya, Cihan ve Yalçın geldi."; heard];
            lines.push(line);
            repair_lone(lines.iter().copied()).pop().unwrap()
        };
        assert_eq!(fix(5, "Kayın.").as_deref(), Some("Kaya."));
        assert_eq!(fix(5, "CİHA!").as_deref(), Some("Cihan!"));
        assert_eq!(fix(5, "Cihal! Cihal!").as_deref(), Some("Cihan! Cihan!"));
        // Trop peu entendu, phrase, vrai mot, prénom avec suffixe, autre prénom.
        assert_eq!(fix(4, "Kayın."), None);
        for line in ["Kayın ağacı.", "Yalan!", "Yalnız.", "Kayıp.", "Kayaya.", "Kaya.", "Selim.", "...", ""] {
            assert_eq!(fix(5, line), None, "{line}");
        }
    }

    #[test]
    fn names_are_masked_and_restored() {
        let mut known = HashSet::new();
        assert_eq!(mask("Umut'u gördün mü?", &known).0, "Mustafa'u gördün mü?");
        assert_eq!(mask("Dün Kaya ile Demir kavga etmiş.", &known).0, "Dün Mustafa ile Karim kavga etmiş.");
        // En tête de phrase, « Deniz » peut être la mer… sauf si la vidéo en fait un prénom.
        assert_eq!(mask("Deniz bugün gelmedi.", &known).0, "Deniz bugün gelmedi.");
        learn("Nerede kaldı Deniz?", &mut known);
        let (masked, swaps) = mask("Deniz bugün gelmedi.", &known);
        assert_eq!(masked, "Mustafa bugün gelmedi.");
        assert_eq!(unmask("لم يأت مصطفى اليوم", &swaps, true).as_deref(), Some("لم يأت دنيز اليوم"));
        assert_eq!(unmask("Mustafa didn't come.", &swaps, false).as_deref(), Some("Deniz didn't come."));
        assert_eq!(unmask("He didn't come.", &swaps, false), None);
        // Vrai prénom identique à un remplaçant.
        let (masked, swaps) = mask("Alya ile Leyla geldi.", &known);
        assert_eq!(masked, "Leyla ile Fatma geldi.");
        assert_eq!(unmask("Leyla and Fatma came.", &swaps, false).as_deref(), Some("Alya and Leyla came."));
        assert_eq!(mask("deniz çok güzel, umut var.", &known).1, []);
    }

    #[test]
    fn titles_reveal_names_without_capitals() {
        let mut known = HashSet::new();
        assert_eq!(mask("Sebebini oğlun bilir sadakat hanım", &known).0, "Sebebini oğlun bilir Leyla hanım");
        assert_eq!(mask("Cihan ağa bak.", &known).0, "Mustafa Ağa bak.");
        assert_eq!(mask("sadakat önemli", &known).1, []);
        learn("sadakat hanım", &mut known);
        assert_eq!(mask("Sadakat nerede?", &known).0, "Leyla nerede?");
    }

    #[test]
    fn called_person_gives_the_gender() {
        assert_eq!(called("Alya, neredesin?"), Some(F));
        assert_eq!(called("Gel buraya, oğlum."), Some(M));
        assert_eq!(called("Tamam, Cihan Bey, geliyorum."), Some(M));
        assert_eq!(called("Alya gelmedi, bekliyoruz."), None);
        assert_eq!(called("Neredesin?"), None);
        assert_eq!(called("Sebebini oğlun bilir sadakat hanım"), Some(F));
        assert_eq!(called("Nare hanım geldi."), None);
    }
}

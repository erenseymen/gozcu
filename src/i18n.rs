//! Translations come from ordinary .po files compiled into the binary, so an
//! uninstalled build is translated too.
use std::collections::HashMap;
use std::sync::OnceLock;

struct Lang {
    /// Matched against the whole locale ("pt_PT") first, then against its language ("pt").
    code: &'static str,
    po: &'static str,
    comma: bool,
    percent: &'static str,
}

struct Catalog {
    map: HashMap<String, String>,
    comma: bool,
    percent: &'static str,
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();
/// The percent sign follows a no-break space in many languages.
const SPACED: &str = "{}\u{a0}%";
const LANGS: &[Lang] = &[
    Lang { code: "tr", po: include_str!("../po/tr.po"), comma: true, percent: "%{}" },
    Lang { code: "de", po: include_str!("../po/de.po"), comma: true, percent: SPACED },
    Lang { code: "fr", po: include_str!("../po/fr.po"), comma: true, percent: SPACED },
    Lang { code: "es", po: include_str!("../po/es.po"), comma: true, percent: SPACED },
    // Brazilian, but better than English in Portugal too.
    Lang { code: "pt", po: include_str!("../po/pt_BR.po"), comma: true, percent: "{}%" },
    Lang { code: "ru", po: include_str!("../po/ru.po"), comma: true, percent: SPACED },
];
/// Spanish-speaking countries that write 1.5, not 1,5.
const ES_POINT: &[&str] = &["CU", "DO", "GT", "HN", "MX", "NI", "PA", "PE", "PR", "SV", "US"];

fn unquote(s: &str) -> String {
    let s = s.trim().trim_start_matches('"');
    let s = s.strip_suffix('"').unwrap_or(s);
    s.replace("\\n", "\n").replace("\\\"", "\"")
}

fn parse_po(src: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let (mut id, mut st, mut in_str) = (String::new(), String::new(), false);
    for l in src.lines().chain(["msgid \"\""]) {
        if let Some(v) = l.strip_prefix("msgid ") {
            if !id.is_empty() && !st.is_empty() {
                map.insert(std::mem::take(&mut id), std::mem::take(&mut st));
            }
            (id, st, in_str) = (unquote(v), String::new(), false);
        } else if let Some(v) = l.strip_prefix("msgstr ") {
            (st, in_str) = (unquote(v), true);
        } else if l.starts_with('"') {
            if in_str { &mut st } else { &mut id }.push_str(&unquote(l));
        }
    }
    map
}

/// The first language in the user's order that is English or has a translation.
fn pick(languages: &[String]) -> Option<(&'static Lang, bool)> {
    for l in languages {
        let locale = l.split(['.', '@']).next().unwrap_or("");
        let (code, region) = locale.split_once('_').unwrap_or((locale, ""));
        if code == "en" || code == "C" {
            return None;
        }
        if let Some(x) = LANGS.iter().find(|x| x.code == locale).or_else(|| LANGS.iter().find(|x| x.code == code)) {
            return Some((x, x.comma && !(code == "es" && ES_POINT.contains(&region))));
        }
    }
    None
}

pub fn init(languages: &[String]) {
    if let Some((l, comma)) = pick(languages) {
        let _ = CATALOG.set(Catalog { map: parse_po(l.po), comma, percent: l.percent });
    }
}

pub fn t(s: &str) -> String {
    CATALOG.get().and_then(|c| c.map.get(s).cloned()).unwrap_or_else(|| s.to_string())
}

/// Marks a string that is translated later, where a call is not possible.
#[allow(non_snake_case)]
pub const fn N_(s: &str) -> &str {
    s
}

/// Translate, then fill each `{}` in order.
pub fn tf(s: &str, args: &[&str]) -> String {
    let t = t(s);
    let mut parts = t.split("{}");
    let mut out = parts.next().unwrap_or("").to_string();
    for (i, p) in parts.enumerate() {
        out.push_str(args.get(i).unwrap_or(&""));
        out.push_str(p);
    }
    out
}

pub fn comma_decimal() -> bool {
    CATALOG.get().is_some_and(|c| c.comma)
}

/// Where the percent sign goes, with `{}` for the number.
pub fn percent_format() -> &'static str {
    CATALOG.get().map_or("{}%", |c| c.percent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ui_string_is_translated() {
        let map = parse_po(LANGS[0].po);
        let mut missing = Vec::new();
        for f in walk("src".as_ref()) {
            let src = std::fs::read_to_string(&f).unwrap();
            for start in ["t(\"", "tf(\"", "N_(\""] {
                for (i, _) in src.match_indices(start) {
                    // skip identifiers that merely end in t( / tf(
                    if src[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.') {
                        continue;
                    }
                    let rest = &src[i + start.len()..];
                    let id = unquote(&rest[..rest.find('"').unwrap()]);
                    match map.get(&id) {
                        None => missing.push(id),
                        Some(v) => assert_eq!(id.matches("{}").count(), v.matches("{}").count(), "{id}"),
                    }
                }
            }
        }
        missing.retain(|m| m != "{}" && !m.contains("//"));
        assert!(missing.is_empty(), "untranslated: {missing:#?}");
    }

    /// These may lag behind: what they lack is shown in English.
    #[test]
    fn other_languages_fit() {
        let tr = parse_po(LANGS[0].po);
        for l in &LANGS[1..] {
            let map = parse_po(l.po);
            assert!(!map.is_empty(), "{}", l.code);
            for (id, v) in map {
                assert!(tr.contains_key(&id), "{}: no longer used: {id}", l.code);
                assert_eq!(id.matches("{}").count(), v.matches("{}").count(), "{}: {id}", l.code);
            }
        }
    }

    #[test]
    fn picks_a_language() {
        let pick = |l: &[&str]| {
            pick(&l.iter().map(|s| s.to_string()).collect::<Vec<_>>()).map(|(l, comma)| (l.code, comma))
        };
        assert_eq!(pick(&["de_AT.UTF-8", "de_AT", "de", "C"]), Some(("de", true)));
        assert_eq!(pick(&["pt_PT.UTF-8", "pt"]), Some(("pt", true)));
        assert_eq!(pick(&["es_MX.UTF-8", "es"]), Some(("es", false)));
        assert_eq!(pick(&["nl_NL", "nl", "fr", "C"]), Some(("fr", true)));
        assert_eq!(pick(&["en_US.UTF-8", "tr"]), None);
        assert_eq!(pick(&["ja_JP", "C"]), None);
    }

    fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .flat_map(|e| if e.path().is_dir() { walk(&e.path()) } else { vec![e.path()] })
            .filter(|p| p.extension().is_some_and(|e| e == "rs") && !p.ends_with("i18n.rs"))
            .collect()
    }
}

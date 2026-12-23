//! Translations come from ordinary .po files compiled into the binary, so an
//! uninstalled build is translated too.
use std::collections::HashMap;
use std::sync::OnceLock;

struct Catalog {
    lang: String,
    map: HashMap<String, String>,
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();
const LANGS: &[(&str, &str)] = &[("tr", include_str!("../po/tr.po"))];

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

pub fn init(languages: &[String]) {
    let mut chosen = Catalog { lang: "en".into(), map: HashMap::new() };
    for l in languages {
        let code = l.split(['_', '.', '@']).next().unwrap_or("");
        if code == "en" || code == "C" {
            break;
        }
        if let Some((_, po)) = LANGS.iter().find(|x| x.0 == code) {
            chosen = Catalog { lang: code.into(), map: parse_po(po) };
            break;
        }
    }
    let _ = CATALOG.set(chosen);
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
    CATALOG.get().is_some_and(|c| c.lang == "tr")
}

/// Turkish writes the percent sign in front.
pub fn percent_first() -> bool {
    comma_decimal()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ui_string_is_translated() {
        let map = parse_po(LANGS[0].1);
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

    fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .flat_map(|e| if e.path().is_dir() { walk(&e.path()) } else { vec![e.path()] })
            .filter(|p| p.extension().is_some_and(|e| e == "rs") && !p.ends_with("i18n.rs"))
            .collect()
    }
}

//! String catalogue and culture-dependent formatting.
//!
//! Languages are JSON files: `{ "_meta": { "code", "nativeName", "englishName", "rtl" }, "Key": "Text" }`.
//! The built-in ones are embedded; files in the languages folder add new languages or override single
//! keys. Missing keys fall back to en-US.
use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use std::collections::HashMap;
use std::sync::LazyLock;

pub const FALLBACK: &str = "en-US";

macro_rules! languages {
    ($($code:literal)*) => { &[$(($code, include_str!(concat!("../languages/", $code, ".json")))),*] };
}
#[rustfmt::skip]
const BUILT_IN: &[(&str, &str)] = languages!(
    "ar" "be-BY" "bg-BG" "bs-BA" "ca-ES" "cs-CZ" "cy-GB" "da-DK" "de-DE" "el-GR" "en-GB" "en-US" "es-ES" "et-EE" "eu-ES" "fi-FI"
    "fr-FR" "ga-IE" "gl-ES" "hi-IN" "hr-HR" "hu-HU" "is-IS" "it-IT" "ja-JP" "ko-KR" "lb-LU" "lt-LT" "lv-LV" "mk-MK" "mt-MT" "nb-NO"
    "nl-NL" "pl-PL" "pt-PT" "ro-RO" "ru-RU" "sk-SK" "sl-SI" "sq-AL" "sr-RS" "sv-SE" "tr-TR" "uk-UA" "zh-Hans" "zh-Hant"
);

#[derive(Clone, Debug, PartialEq)]
pub struct Language {
    pub code: String,
    pub native_name: String,
    pub english_name: String,
    pub rtl: bool,
}

pub struct Localizer {
    tables: HashMap<String, HashMap<String, String>>,
    languages: Vec<Language>,
    current: usize,
}

impl Localizer {
    pub fn load(user_dir: Option<&std::path::Path>) -> Self {
        let mut l = Localizer { tables: HashMap::new(), languages: vec![], current: 0 };
        for (_, text) in BUILT_IN {
            l.merge(text);
        }
        for file in user_dir.and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten() {
            if file.path().extension().is_some_and(|e| e == "json") {
                // Malformed user files are ignored.
                if let Ok(text) = std::fs::read_to_string(file.path()) {
                    l.merge(&text);
                }
            }
        }
        l.languages.sort_by_key(|l| l.english_name.to_lowercase());
        l.set_language(FALLBACK);
        l
    }

    fn merge(&mut self, text: &str) -> Option<()> {
        let root: serde_json::Map<String, serde_json::Value> = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        let meta = root.get("_meta")?;
        let code = meta.get("code")?.as_str()?.to_string();
        let name = |k: &str| meta.get(k).and_then(|v| v.as_str()).unwrap_or(&code).to_string();
        let existing = self.languages.iter().find(|l| l.code.eq_ignore_ascii_case(&code)).map(|l| l.code.clone());
        let key = existing.unwrap_or_else(|| {
            self.languages.push(Language {
                code: code.clone(),
                native_name: name("nativeName"),
                english_name: name("englishName"),
                rtl: meta.get("rtl").and_then(|v| v.as_bool()).unwrap_or(false),
            });
            code.clone()
        });
        let table = self.tables.entry(key).or_default();
        for (k, v) in root {
            if let serde_json::Value::String(s) = v {
                table.insert(k, s);
            }
        }
        Some(())
    }

    pub fn languages(&self) -> &[Language] {
        &self.languages
    }

    pub fn current(&self) -> &Language {
        &self.languages[self.current]
    }

    pub fn current_index(&self) -> usize {
        self.current
    }

    /// Best match for a culture name: exact, then the same neutral language, then English.
    pub fn resolve(&self, culture: &str) -> &str {
        let find = |f: &dyn Fn(&str) -> bool| self.languages.iter().map(|l| l.code.as_str()).find(|c| f(c));
        let culture = culture.replace('_', "-");
        if let Some(c) = find(&|c| c.eq_ignore_ascii_case(&culture)) {
            return c;
        }
        let neutral = culture.split('-').next().unwrap_or_default().to_lowercase();
        if neutral == "zh" {
            let traditional = culture.contains("Hant") || ["TW", "HK", "MO"].iter().any(|r| culture.ends_with(r));
            let wanted = if traditional { "zh-Hant" } else { "zh-Hans" };
            if let Some(c) = find(&|c| c == wanted) {
                return c;
            }
        }
        if neutral.is_empty() {
            return FALLBACK;
        }
        find(&|c| c.split('-').next().unwrap_or_default().eq_ignore_ascii_case(&neutral)).unwrap_or(FALLBACK)
    }

    pub fn set_language(&mut self, code: &str) {
        let code = self.resolve(code).to_string();
        self.current = self.languages.iter().position(|l| l.code == code).unwrap_or(0);
    }

    pub fn tr<'a>(&'a self, key: &'a str) -> &'a str {
        let get = |code: &str| self.tables.get(code).and_then(|t| t.get(key));
        get(&self.current().code).or_else(|| get(FALLBACK)).map_or(key, |s| s.as_str())
    }

    pub fn format(&self, key: &str, args: &[&dyn std::fmt::Display]) -> String {
        // One pass, so that braces inside an argument are left alone.
        let mut out = String::new();
        let mut rest = self.tr(key);
        while let Some(i) = rest.find('{') {
            out.push_str(&rest[..i]);
            let placeholder = rest[i + 1..].split_once('}').and_then(|(n, tail)| Some((args.get(n.parse::<usize>().ok()?)?, tail)));
            match placeholder {
                Some((arg, tail)) => {
                    out.push_str(&arg.to_string());
                    rest = tail;
                }
                None => {
                    out.push('{');
                    rest = &rest[i + 1..];
                }
            }
        }
        out + rest
    }
}

/// Language of the user interface chosen in the operating system.
pub fn system_language() -> String {
    sys_locale::get_locale().unwrap_or_else(|| FALLBACK.into())
}

/// Date, time and number formats of the system's regional settings (table exported from .NET/ICU):
/// short date, short time, AM, PM, date separator, time separator, decimal separator.
struct Culture([String; 7]);

static CULTURE: LazyLock<Culture> = LazyLock::new(|| Culture::named(&regional_format()));

fn regional_format() -> String {
    // On POSIX systems the formats can differ from the language of the interface.
    #[cfg(all(unix, not(target_os = "macos")))]
    for var in ["LC_ALL", "LC_TIME", "LANG"] {
        if let Some(v) = std::env::var(var).ok().filter(|v| !v.is_empty()) {
            return v.split(['.', '@']).next().unwrap_or_default().to_string();
        }
    }
    system_language()
}

impl Culture {
    fn named(name: &str) -> Self {
        let mut all: HashMap<String, [String; 7]> = serde_json::from_str(include_str!("../cultures.json")).expect("valid culture table");
        let name = name.replace('_', "-");
        let neutral = format!("{}-", name.split('-').next().unwrap_or_default());
        let key = if all.contains_key(&name) {
            name
        } else {
            // "sr-RS" is listed as "sr-Cyrl-RS", "it" as "it-IT".
            let region = name.rsplit('-').next().unwrap_or_default().to_string();
            let mut same: Vec<_> = all.keys().filter(|k| k.starts_with(&neutral)).cloned().collect();
            same.sort_by_key(|k| (!k.ends_with(&region), !k.eq_ignore_ascii_case(&format!("{neutral}{}", neutral.trim_end_matches('-'))), k.clone()));
            same.into_iter().next().unwrap_or_else(|| "en-US".into())
        };
        Culture(all.remove(&key).expect("known culture"))
    }

    fn date_time(&self, t: DateTime<Local>) -> String {
        format!("{} {}", self.pattern(&self.0[0], t), self.pattern(&self.0[1], t))
    }

    fn pattern(&self, pattern: &str, t: DateTime<Local>) -> String {
        let mut out = String::new();
        let mut chars = pattern.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                out.extend(chars.by_ref().take_while(|c| *c != '\''));
                continue;
            }
            let mut n = 1;
            while "dMyHhmst".contains(c) && chars.next_if_eq(&c).is_some() {
                n += 1;
            }
            let mut number = |v: u32| out.push_str(&if n >= 2 { format!("{v:02}") } else { v.to_string() });
            match c {
                'd' => number(t.day()),
                'M' => number(t.month()),
                'y' if n <= 2 => number(t.year() as u32 % 100),
                'y' => out.push_str(&t.year().to_string()),
                'H' => number(t.hour()),
                'h' => number(t.hour12().1),
                'm' => number(t.minute()),
                's' => number(t.second()),
                't' => out.push_str(&self.0[if t.hour() < 12 { 2 } else { 3 }]),
                '/' => out.push_str(&self.0[4]),
                ':' => out.push_str(&self.0[5]),
                _ => out.push(c),
            }
        }
        out
    }

    fn bytes(&self, bytes: u64) -> String {
        const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
        if bytes < 1024 {
            return format!("{bytes} B");
        }
        let (mut v, mut u) = (bytes as f64, 0);
        while v >= 1024.0 && u < UNITS.len() - 1 {
            v /= 1024.0;
            u += 1;
        }
        let digits = if v < 10.0 { 1 } else { 0 };
        // Round half away from zero, like .NET.
        let scale = 10f64.powi(digits);
        let text = format!("{:.*}", digits as usize, (v * scale).round() / scale);
        format!("{} {}", text.replace('.', &self.0[6]), UNITS[u])
    }
}

/// Short date and time in the local time zone and the system's regional format.
pub fn date_time(t: DateTime<Utc>) -> String {
    CULTURE.date_time(t.with_timezone(&Local))
}

pub fn bytes(n: u64) -> String {
    CULTURE.bytes(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn every_language_has_every_key() {
        let l = Localizer::load(None);
        assert_eq!(l.languages.len(), 46);
        let en = &l.tables[FALLBACK];
        for (code, table) in &l.tables {
            for (k, v) in en {
                let t = table.get(k).unwrap_or_else(|| panic!("{code} lacks {k}"));
                for p in ["{0}", "{1}"] {
                    assert_eq!(v.contains(p), t.contains(p), "{code} {k}");
                }
            }
        }
    }

    #[test]
    fn resolves_cultures() {
        let l = Localizer::load(None);
        for (input, expected) in [("it", "it-IT"), ("it_IT", "it-IT"), ("zh-TW", "zh-Hant"), ("zh-CN", "zh-Hans"), ("ar-EG", "ar"), ("xx-YY", "en-US"), ("", "en-US")] {
            assert_eq!(l.resolve(input), expected);
        }
    }

    #[test]
    fn formats_like_dotnet() {
        let t = Local.with_ymd_and_hms(2026, 10, 3, 17, 4, 0).unwrap();
        assert_eq!(Culture::named("it_IT").date_time(t), "03/10/2026 17:04");
        assert_eq!(Culture::named("en-US").date_time(t), "10/3/2026 5:04\u{202f}PM");
        assert_eq!(Culture::named("it-IT").bytes(6_606_029), "6,3 MB");
        assert_eq!(Culture::named("en-US").bytes(14 * 1024), "14 KB");
        assert_eq!(Culture::named("en-US").bytes(1023), "1023 B");
    }

    #[test]
    fn format_ignores_braces_in_arguments() {
        let l = Localizer::load(None);
        assert_eq!(l.format("Browser.Items", &[&"{0}"]), "{0} items");
        assert_eq!(l.format("Browser.Items", &[]), "{0} items");
    }
}

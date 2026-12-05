//! The F1 menu's language (after JustCity fab0c43 and cfde0c0): [`tr`] gives a text the menu
//! shows in the language of Windows' display (`DILIH_LANG=<code>` wins, `en` for English), from
//! that language's table in [`TABLES`], or as the code has it, in English, where the table has
//! none: a text is never blank. Only English for now: [`TABLES`] is empty. A language is added as
//! a table of (English, its text) pairs; the menu's 5x7 font draws ASCII only, so a table's texts
//! must be drawable (the test below), with accents left out where the font has none.

/// A language's texts by their English.
type Table = &'static [(&'static str, &'static str)];

/// Per language, by its ISO 639-1 code: its table.
const TABLES: &[(&str, Table)] = &[];

/// The ISO 639-1 code of a Windows primary language id (the low 10 bits of a LANGID); `None`
/// for one not listed (then English).
fn code_of_primary(primary: u16) -> Option<&'static str> {
    Some(match primary {
        0x04 => "zh",
        0x07 => "de",
        0x09 => "en",
        0x0a => "es",
        0x0c => "fr",
        0x10 => "it",
        0x11 => "ja",
        0x12 => "ko",
        0x13 => "nl",
        0x15 => "pl",
        0x16 => "pt",
        0x19 => "ru",
        0x1f => "tr",
        _ => return None,
    })
}

/// Windows' display language, as a code.
fn windows_code() -> &'static str {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // SAFETY: a plain query.
    code_of_primary(unsafe { GetUserDefaultUILanguage() } & 0x3ff).unwrap_or("en")
}

/// The table of `code` (`None`: English, or a language without one).
fn table_of(code: &str) -> Option<Table> {
    TABLES.iter().find(|(c, _)| c.eq_ignore_ascii_case(code.trim())).map(|(_, t)| *t)
}

/// `text` in `table`, or itself.
fn in_table(table: Option<Table>, text: &'static str) -> &'static str {
    table.and_then(|t| t.iter().find(|(en, _)| *en == text)).map_or(text, |(_, own)| own)
}

/// `text` in the menu's language ([`TABLES`]), or itself (English).
pub(crate) fn tr(text: &'static str) -> &'static str {
    static TABLE: std::sync::OnceLock<Option<Table>> = std::sync::OnceLock::new();
    let table = *TABLE.get_or_init(|| {
        let code = std::env::var("DILIH_LANG").ok().filter(|c| !c.trim().is_empty()).unwrap_or_else(|| windows_code().to_owned());
        let table = table_of(&code);
        tracing::info!(language = %code, table = table.is_some(), "settings menu: language (DILIH_LANG; English where it has no text)");
        table
    });
    in_table(table, text)
}

#[cfg(test)]
mod tests {
    use super::super::font::drawable;
    use super::*;

    #[test]
    fn english_is_the_fallback() {
        assert_eq!(code_of_primary(0x09), Some("en"));
        assert_eq!(code_of_primary(0x3ff), None);
        assert!(table_of("en").is_none());
        let made_up: Table = &[("OFF", "AUS")];
        assert_eq!(in_table(Some(made_up), "OFF"), "AUS");
        assert_eq!(in_table(Some(made_up), "ON"), "ON", "a text the table lacks stays English");
        assert_eq!(in_table(None, "OFF"), "OFF");
    }

    /// Every glyph a language's texts need is one the menu's font draws, and no text is blank.
    #[test]
    fn every_language_draws_with_the_menus_font() {
        for (code, table) in TABLES {
            for (en, own) in *table {
                assert!(!own.trim().is_empty(), "{code}: {en:?} blank");
                assert!(own.chars().all(drawable), "{code}: {own:?} has a character the font lacks");
            }
        }
    }
}

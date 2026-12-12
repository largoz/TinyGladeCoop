//! Text the mod adds to the game's own screens, in the game's languages.
//!
//! The game keeps one file per language in `assets/lang/<code>.yml` and writes the code it
//! uses to `last_used_locale`. The Invite button follows that code.

use std::path::Path;

/// The Invite button's text for every language of the game (build 25804425: 15 languages).
///
/// The words are Steam's own, so players see the word Steam uses for the same action:
/// `Chat_Invite_Capital` from the Steam client's `friendsui_<language>` files. Every
/// character is in one of the game's fonts (Averia Sans Libre for menu buttons, then Noto
/// Sans, Noto Sans KR and Noto Sans SC).
pub const INVITE: &[(&str, &str)] = &[
    ("en-US", "INVITE"),
    ("de-DE", "EINLADEN"),
    ("es-ES", "INVITAR"),
    ("fr-FR", "INVITER"),
    ("it-IT", "INVITA"),
    ("ja-JP", "招待"),
    ("ko-KR", "초대"),
    ("no-NO", "INVITER"),
    ("pl-PL", "ZAPROŚ"),
    ("pt-BR", "CONVIDAR"),
    ("ru-RU", "ПРИГЛАСИТЬ"),
    ("sv-SE", "BJUD IN"),
    ("tr-TR", "DAVET ET"),
    ("uk-UA", "ЗАПРОСИТИ"),
    ("zh-CN", "邀请"),
];

/// The name of the mod's tab in the game's Settings (shown upper-cased, like the game's own
/// tabs). Every character is in the game's fonts (as for [`INVITE`]).
pub const COOP_TAB: &[(&str, &str)] = &[
    ("en-US", "Co-op"),
    ("de-DE", "Koop"),
    ("es-ES", "Cooperativo"),
    ("fr-FR", "Coop"),
    ("it-IT", "Cooperativa"),
    ("ja-JP", "協力"),
    ("ko-KR", "협동"),
    ("no-NO", "Samarbeid"),
    ("pl-PL", "Kooperacja"),
    ("pt-BR", "Cooperativo"),
    ("ru-RU", "Кооп"),
    ("sv-SE", "Samarbete"),
    ("tr-TR", "Ortak oyun"),
    ("uk-UA", "Кооп"),
    ("zh-CN", "合作"),
];

/// Rows of the mod's tab: (setting, its label per language). A language missing here shows
/// English.
pub const COOP_ROWS: &[(&str, &[(&str, &str)])] = &[
    ("follow_host", &[("en-US", "Follow the host"), ("uk-UA", "Іти за хостом"), ("ru-RU", "Следовать за хостом")]),
    ("share_glades", &[("en-US", "Share my glades"), ("uk-UA", "Ділитися моїми галявинами"), ("ru-RU", "Делиться моими полянами")]),
];

/// Words of the player list (Tab): (key, [(locale, text)]); English where missing.
pub const PLAYER_LIST: &[(&str, &[(&str, &str)])] = &[
    ("title", &[("en-US", "Players"), ("uk-UA", "Гравці"), ("ru-RU", "Игроки")]),
    ("host", &[("en-US", "host"), ("uk-UA", "хост"), ("ru-RU", "хост")]),
    ("you", &[("en-US", "you"), ("uk-UA", "ти"), ("ru-RU", "ты")]),
    ("you_host", &[("en-US", "you, host"), ("uk-UA", "ти, хост"), ("ru-RU", "ты, хост")]),
    ("joining", &[("en-US", "joining…"), ("uk-UA", "заходить…"), ("ru-RU", "заходит…")]),
    ("none", &[("en-US", "Not in a co-op session"), ("uk-UA", "Ти не в кооп-сесії"), ("ru-RU", "Ты не в кооп-сессии")]),
];

/// Short notices the mod shows in the game (a plate on the left for a few seconds), by key;
/// `{name}` is a player's name, `\n` breaks a line. English, Ukrainian, Russian (others get
/// English). Present-tense verbs: the Ukrainian and Russian past tense would need the
/// player's gender.
pub const NOTICES: &[(&str, &[(&str, &str)])] = &[
    (
        "host_lost",
        &[
            ("en-US", "Lost the connection to {name}.\nThe glade stays yours."),
            ("uk-UA", "Зв'язок із {name} втрачено.\nГалявина лишається в тебе."),
            ("ru-RU", "Связь с {name} потеряна.\nПоляна остаётся у тебя."),
        ],
    ),
    (
        "session_over",
        &[
            ("en-US", "The co-op session is over.\nThe glade stays yours."),
            ("uk-UA", "Кооп-сесію завершено.\nГалявина лишається в тебе."),
            ("ru-RU", "Кооп-сессия завершена.\nПоляна остаётся у тебя."),
        ],
    ),
    (
        "joined",
        &[("en-US", "{name} joins the session"), ("uk-UA", "{name} приєднується до сесії"), ("ru-RU", "{name} присоединяется к сессии")],
    ),
    (
        "left",
        &[("en-US", "{name} leaves the session"), ("uk-UA", "{name} виходить із сесії"), ("ru-RU", "{name} выходит из сессии")],
    ),
    (
        "player_lost",
        &[("en-US", "Lost the connection to {name}"), ("uk-UA", "Зв'язок із {name} втрачено"), ("ru-RU", "Связь с {name} потеряна")],
    ),
];

/// A notice for a locale with the player's name put in (English when the language has none).
pub fn notice(key: &str, locale: &str, name: &str) -> String {
    let Some((_, table)) = NOTICES.iter().find(|(k, _)| *k == key) else { return String::new() };
    lookup(table, locale).or_else(|| lookup(table, FALLBACK)).unwrap_or("").replace("{name}", name)
}

/// A word of the player list for a locale.
pub fn player_list_word(key: &str, locale: &str) -> &'static str {
    let Some((_, table)) = PLAYER_LIST.iter().find(|(k, _)| *k == key) else { return "" };
    lookup(table, locale).or_else(|| lookup(table, FALLBACK)).unwrap_or("")
}

/// The mod's tab name for a locale (same fallback as the Invite button).
pub fn coop_tab_label(locale: &str) -> &'static str {
    lookup(COOP_TAB, locale).unwrap_or("Co-op")
}

/// A row label of the mod's tab, by its setting name (English when the language has none).
pub fn coop_row_label(row: &str, locale: &str) -> &'static str {
    let Some((_, table)) = COOP_ROWS.iter().find(|(name, _)| *name == row) else { return "" };
    lookup(table, locale).or_else(|| lookup(table, FALLBACK)).unwrap_or("")
}

/// Norwegian Bokmål and Nynorsk codes, which the game files as `no`.
const LANGUAGE_ALIASES: &[(&str, &str)] = &[("nb", "no"), ("nn", "no")];

const FALLBACK: &str = "en-US";

/// The Invite button's text for a locale such as "uk-UA": the exact code, else the same
/// language with another region ("pt-PT" gets "pt-BR"), else English.
pub fn invite_label(locale: &str) -> &'static str {
    lookup(INVITE, locale).unwrap_or_else(|| lookup(INVITE, FALLBACK).unwrap_or("INVITE"))
}

fn lookup(table: &[(&str, &'static str)], locale: &str) -> Option<&'static str> {
    let locale = locale.trim().replace('_', "-");
    if let Some((_, text)) = table.iter().find(|(code, _)| code.eq_ignore_ascii_case(&locale)) {
        return Some(text);
    }
    let language = language_of(&locale);
    table
        .iter()
        .find(|(code, _)| language_of(code) == language)
        .map(|(_, text)| *text)
}

fn language_of(locale: &str) -> String {
    let language = locale.split('-').next().unwrap_or("").to_ascii_lowercase();
    match LANGUAGE_ALIASES.iter().find(|(alias, _)| *alias == language) {
        Some((_, to)) => (*to).to_owned(),
        None => language,
    }
}

/// The game's languages: the codes of `assets/lang/*.yml` in an install folder, sorted.
pub fn game_languages(game_dir: &Path) -> std::io::Result<Vec<String>> {
    let mut codes = Vec::new();
    for entry in std::fs::read_dir(game_dir.join("assets").join("lang"))? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "yml")
            && let Some(stem) = path.file_stem()
        {
            codes.push(stem.to_string_lossy().into_owned());
        }
    }
    codes.sort();
    Ok(codes)
}

/// The game's languages the Invite button has no exact text for (it shows the same
/// language's text from another region, or English).
pub fn untranslated(languages: &[String]) -> Vec<&str> {
    languages
        .iter()
        .filter(|code| !INVITE.iter().any(|(c, _)| c.eq_ignore_ascii_case(code)))
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_notice_has_english_and_takes_the_name() {
        for (key, table) in NOTICES {
            assert!(table.iter().any(|(c, _)| *c == FALLBACK), "{key}");
        }
        assert_eq!(notice("joined", "uk-UA", "Оля"), "Оля приєднується до сесії");
        assert_eq!(notice("left", "de-DE", "A"), "A leaves the session", "English for other languages");
        assert_eq!(notice("nope", "en-US", "A"), "");
    }

    #[test]
    fn the_coop_tab_and_rows_have_a_text_in_every_language() {
        for (code, _) in INVITE {
            assert_ne!(coop_tab_label(code), "", "{code}");
            for (row, _) in COOP_ROWS {
                assert_ne!(coop_row_label(row, code), "", "{row} in {code}");
            }
        }
        assert_eq!(coop_tab_label("uk-UA"), "Кооп");
        assert_eq!(coop_row_label("follow_host", "uk-UA"), "Іти за хостом");
        assert_eq!(coop_row_label("follow_host", "de-DE"), "Follow the host", "English for a language without rows");
        assert_eq!(coop_row_label("nope", "en-US"), "");
        // Every language with an Invite word has a tab name: one table must not lag the other.
        assert_eq!(COOP_TAB.len(), INVITE.len());
    }

    #[test]
    fn every_language_of_the_game_has_its_own_text() {
        // The languages of build 25804425, from its assets/lang folder.
        let game: Vec<String> = [
            "de-DE", "en-US", "es-ES", "fr-FR", "it-IT", "ja-JP", "ko-KR", "no-NO", "pl-PL", "pt-BR", "ru-RU",
            "sv-SE", "tr-TR", "uk-UA", "zh-CN",
        ]
        .map(String::from)
        .to_vec();
        assert!(untranslated(&game).is_empty(), "{:?}", untranslated(&game));
        let mut codes: Vec<_> = INVITE.iter().map(|(c, _)| *c).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), INVITE.len(), "a language is listed twice");
        assert!(INVITE.iter().all(|(_, text)| !text.trim().is_empty()));
    }

    #[test]
    fn a_locale_gets_its_text_or_its_language_or_english() {
        assert_eq!(invite_label("uk-UA"), "ЗАПРОСИТИ");
        assert_eq!(invite_label(" uk-UA\n"), "ЗАПРОСИТИ");
        assert_eq!(invite_label("ja-JP"), "招待");
        assert_eq!(invite_label("pt-PT"), "CONVIDAR");
        assert_eq!(invite_label("de_AT"), "EINLADEN");
        assert_eq!(invite_label("nb-NO"), "INVITER");
        assert_eq!(invite_label("zh-TW"), "邀请");
        assert_eq!(invite_label("fi-FI"), "INVITE");
        assert_eq!(invite_label(""), "INVITE");
    }

    #[test]
    fn untranslated_names_only_the_missing_codes() {
        let game: Vec<String> = ["en-US", "fi-FI", "uk-UA", "pt-PT"].map(String::from).to_vec();
        assert_eq!(untranslated(&game), ["fi-FI", "pt-PT"]);
    }
}

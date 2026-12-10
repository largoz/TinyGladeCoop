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
        if path.extension().is_some_and(|e| e == "yml") {
            if let Some(stem) = path.file_stem() {
                codes.push(stem.to_string_lossy().into_owned());
            }
        }
    }
    codes.sort();
    Ok(codes)
}

/// The game's languages the Invite button has no exact text for (it shows the same
/// language's text from another region, or English).
pub fn untranslated<'a>(languages: &'a [String]) -> Vec<&'a str> {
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

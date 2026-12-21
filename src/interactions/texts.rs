use std::{collections::HashMap, sync::LazyLock};

pub struct Language {
    pub code: &'static str,
    pub name: &'static str,
    translations: &'static str,
}

macro_rules! language {
    ($code:literal, $name:literal) => {
        Language {
            code: $code,
            name: $name,
            translations: include_str!(concat!("translations/", $code, ".json")),
        }
    };
}

pub static LANGUAGES: [Language; 31] = [
    language!("af", "Afrikaans"),
    language!("ar", "عربي"),
    language!("az", "Azərbaycan"),
    language!("bg", "Български"),
    language!("cs", "Čeština"),
    language!("de", "Deutsch"),
    language!("en", "English"),
    language!("es-ES", "Español"),
    language!("fa", "فارسی"),
    language!("fr", "Français"),
    language!("he", "עברית"),
    language!("hi", "हिन्दी"),
    language!("hu", "Magyar"),
    language!("id", "Bahasa Indonesia"),
    language!("it", "Italiano"),
    language!("ja", "日本語"),
    language!("ka", "ქართული"),
    language!("ko", "한국어"),
    language!("mk", "Македонски"),
    language!("nl", "Nederlands"),
    language!("pl", "Polski"),
    language!("pt-BR", "Português (Brasil)"),
    language!("pt-PT", "Português (Portugal)"),
    language!("ro", "Română"),
    language!("ru", "Русский"),
    language!("sr-CS", "Srpski (Latinica)"),
    language!("sr", "Српски (Ћирилица)"),
    language!("tr", "Türkçe"),
    language!("uk", "Українська"),
    language!("vi", "Tiếng Việt"),
    language!("zh-TW", "繁體中文"),
];

static TRANSLATIONS: LazyLock<HashMap<&str, HashMap<String, String>>> = LazyLock::new(|| {
    LANGUAGES
        .iter()
        .map(|language| {
            let translations = serde_json::from_str(language.translations)
                .unwrap_or_else(|error| panic!("{} translations: {error}", language.code));
            (language.code, translations)
        })
        .collect()
});

pub fn language(code: &str) -> &'static Language {
    LANGUAGES
        .iter()
        .find(|language| language.code == code)
        .or_else(|| LANGUAGES.iter().find(|language| language.code == "en"))
        .expect("English is a language")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKey {
    SupportClickHere,
    SetChannelFirst,
    NoFreeGames,
    NoUpcomingGames,
    BotMissingPerms,
    ManageGuildNeeded,
    RoleSetSuccessDesc,
    ChannelThreadSetSuccessDesc,
    UpdatedSettings,
    ChannelThreadNotSet,
    RoleNotSet,
    TooManyWebhooks,
    TenWebhooksOnly,
    WouldYouLikeToTranslate,
    IfWouldYouLikeToTranslate,
    HavingProblems,
    HowToTutorial,
    LookingForCommands,
    HelpDesc,
    OpenIn,
    Free,
    Invite,
    Support,
    Website,
    Channel,
    Thread,
    Role,
    Language,
    Currency,
    Settings,
    Help,
    Missing,
    ThankYou,
    WebhooksNotification,
}

impl TextKey {
    #[cfg(test)]
    const ALL: [Self; 34] = [
        Self::SupportClickHere,
        Self::SetChannelFirst,
        Self::NoFreeGames,
        Self::NoUpcomingGames,
        Self::BotMissingPerms,
        Self::ManageGuildNeeded,
        Self::RoleSetSuccessDesc,
        Self::ChannelThreadSetSuccessDesc,
        Self::UpdatedSettings,
        Self::ChannelThreadNotSet,
        Self::RoleNotSet,
        Self::TooManyWebhooks,
        Self::TenWebhooksOnly,
        Self::WouldYouLikeToTranslate,
        Self::IfWouldYouLikeToTranslate,
        Self::HavingProblems,
        Self::HowToTutorial,
        Self::LookingForCommands,
        Self::HelpDesc,
        Self::OpenIn,
        Self::Free,
        Self::Invite,
        Self::Support,
        Self::Website,
        Self::Channel,
        Self::Thread,
        Self::Role,
        Self::Language,
        Self::Currency,
        Self::Settings,
        Self::Help,
        Self::Missing,
        Self::ThankYou,
        Self::WebhooksNotification,
    ];

    const fn as_str(self) -> &'static str {
        match self {
            Self::SupportClickHere => "support_click_here",
            Self::SetChannelFirst => "set_channel_first",
            Self::NoFreeGames => "no_free_games",
            Self::NoUpcomingGames => "no_upcoming_games",
            Self::BotMissingPerms => "bot_missing_perms",
            Self::ManageGuildNeeded => "manage_guild_needed",
            Self::RoleSetSuccessDesc => "role_set_success_desc",
            Self::ChannelThreadSetSuccessDesc => "channel_thread_set_success_desc",
            Self::UpdatedSettings => "updated_settings",
            Self::ChannelThreadNotSet => "channel_thread_not_set",
            Self::RoleNotSet => "role_not_set",
            Self::TooManyWebhooks => "too_many_webhooks",
            Self::TenWebhooksOnly => "ten_webhooks_only",
            Self::WouldYouLikeToTranslate => "would_you_like_to_translate",
            Self::IfWouldYouLikeToTranslate => "if_would_like_to_translate",
            Self::HavingProblems => "having_problems",
            Self::HowToTutorial => "how_to_tutorial",
            Self::LookingForCommands => "looking_for_commands",
            Self::HelpDesc => "help_desc",
            Self::OpenIn => "open_in",
            Self::Free => "free",
            Self::Invite => "invite",
            Self::Support => "support",
            Self::Website => "website",
            Self::Channel => "channel",
            Self::Thread => "thread",
            Self::Role => "role",
            Self::Language => "language",
            Self::Currency => "currency",
            Self::Settings => "settings",
            Self::Help => "help",
            Self::Missing => "missing",
            Self::ThankYou => "thank_you",
            Self::WebhooksNotification => "webhooks_notification",
        }
    }
}

pub fn t(language_code: &str, key: TextKey) -> &'static str {
    let key = key.as_str();
    TRANSLATIONS
        .get(language_code)
        .and_then(|translations| translations.get(key))
        .filter(|value| !value.is_empty())
        .or_else(|| TRANSLATIONS["en"].get(key))
        .map_or(key, String::as_str)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{LANGUAGES, TRANSLATIONS, TextKey};

    #[test]
    fn english_translations_match_text_keys_exactly() {
        let english = &TRANSLATIONS["en"];
        let expected = TextKey::ALL
            .iter()
            .map(|key| key.as_str())
            .collect::<HashSet<_>>();
        let actual = english.keys().map(String::as_str).collect::<HashSet<_>>();
        assert_eq!(actual, expected);
        for key in TextKey::ALL {
            assert!(!english[key.as_str()].is_empty());
        }
    }

    #[test]
    fn all_translations_preserve_english_placeholders() {
        let english = &TRANSLATIONS["en"];
        let placeholders = [
            "<serverInvite>",
            "<channel>",
            "<role>",
            "<botName>",
            "<tutorialLink>",
            "<commandsLink>",
        ];
        for language in &LANGUAGES {
            let entries = &TRANSLATIONS[language.code];
            for (key, english_value) in english {
                let Some(value) = entries.get(key) else {
                    continue;
                };
                for placeholder in placeholders {
                    if english_value.contains(placeholder) {
                        assert!(
                            value.contains(placeholder),
                            "{}.{key} is missing placeholder {placeholder}: {value:?}",
                            language.code
                        );
                    }
                }
            }
        }
    }
}

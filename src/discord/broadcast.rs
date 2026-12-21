use chrono::{DateTime, Utc};

use crate::{
    delivery::DeliveryGame,
    interactions::{
        footer,
        texts::{TextKey, t},
    },
    money,
};

use super::{AllowedMentions, Embed, EmbedImage, Message, role_mention};

const MAX_EMBEDS_PER_MESSAGE: usize = 10;
const MAX_EMBED_UTF16_UNITS_PER_MESSAGE: usize = 6_000;

pub fn messages(
    games: &[DeliveryGame],
    role_id: Option<&str>,
    language_code: &str,
    currency_code: &str,
    now: DateTime<Utc>,
) -> Vec<Message> {
    let mut groups: Vec<Vec<Embed>> = Vec::new();
    let mut current = Vec::new();
    let mut current_units = 0;
    for game in games {
        let embed = game_embed(game, language_code, currency_code, now);
        let units = embed_utf16_units(&embed);
        if !current.is_empty()
            && (current.len() >= MAX_EMBEDS_PER_MESSAGE
                || current_units + units > MAX_EMBED_UTF16_UNITS_PER_MESSAGE)
        {
            groups.push(current);
            current = Vec::new();
            current_units = 0;
        }
        current_units += units;
        current.push(embed);
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
        .into_iter()
        .enumerate()
        .map(|(index, embeds)| {
            let role_id = role_id.filter(|_| index == 0);
            Message {
                content: role_id.map(role_mention),
                allowed_mentions: AllowedMentions::role(role_id),
                embeds,
                flags: None,
            }
        })
        .collect()
}

fn embed_utf16_units(embed: &Embed) -> usize {
    embed.title.encode_utf16().count() + embed.description.encode_utf16().count()
}

fn game_embed(
    game: &DeliveryGame,
    language_code: &str,
    currency_code: &str,
    now: DateTime<Utc>,
) -> Embed {
    let open_in = t(language_code, TextKey::OpenIn);
    let free = t(language_code, TextKey::Free);
    let price = game
        .prices
        .iter()
        .find(|price| price.currency_code == currency_code)
        .or_else(|| {
            game.prices
                .iter()
                .find(|price| price.currency_code == "USD")
        })
        .map(|price| money::format(&price.currency_code, price.amount_minor))
        .unwrap_or_else(|| "???".to_owned());
    let start = if game.starts_at > now {
        format!("🟢 <t:{}:R>\n\n", game.starts_at.timestamp())
    } else {
        String::new()
    };
    let end = game.ends_at.timestamp();
    let footer = footer(language_code);
    let description = format!(
        "**{open_in}**\n[Epicgames.com](https://epicfreegames.net/r/web/{id})\u{202f}\u{202f}\u{202f}•\u{202f}\u{202f}\u{202f}[Epic Launcher](https://epicfreegames.net/r/app/{id})\n\n{start}🔴 <t:{end}:R>\n\n💰 **~~{price}~~ \u{202f}\u{202f}➜\u{202f}\u{202f} {free}!**\n\n{footer}",
        id = game.id,
    );
    Embed {
        title: game.display_name.chars().take(256).collect(),
        description,
        color: 0x2f3136,
        image: Some(EmbedImage {
            url: game.image_url.clone(),
        }),
    }
}

//! Discord-style shortcodes: `:fire:` becomes 🔥 when a message is sent (the website does the same,
//! with the same list, so everyone sees the emoji).

/// While typing `:fi`: the shortcodes it could be (those starting with it first, then the ones
/// containing it; at most 6), each as (emoji, name, the message with it put in).
pub fn suggest(text: &str) -> Vec<(&'static str, &'static str, String)> {
    let Some(colon) = text.rfind(':') else { return Vec::new() };
    let typed = &text[colon + 1..];
    let word_start = colon == 0 || text[..colon].ends_with(char::is_whitespace);
    if !word_start || typed.len() < 2 || !typed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '+' || c == '-') {
        return Vec::new();
    }
    let typed = typed.to_ascii_lowercase();
    // the closest first: ":heart" is ❤️ before 😍 (heart_eyes)
    let mut starts: Vec<_> = SHORTCODES.iter().filter(|(n, _)| n.starts_with(&typed)).collect();
    starts.sort_by_key(|(n, _)| n.len());
    let contains = SHORTCODES.iter().filter(|(n, _)| !n.starts_with(&typed) && n.contains(&typed));
    let mut seen: Vec<&str> = Vec::new();
    starts
        .into_iter()
        .chain(contains)
        .filter(|(_, e)| {
            // one line per emoji (":thumbsup:" and ":+1:" are the same)
            let new = !seen.contains(e);
            seen.push(e);
            new
        })
        .take(6)
        .map(|(n, e)| (*e, *n, format!("{}{e} ", &text[..colon])))
        .collect()
}

/// Replace the known `:name:` shortcodes in a message; anything else stays as typed.
pub fn shortcodes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(':') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let name_len = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '+' || c == '-')).unwrap_or(after.len());
        let name = &after[..name_len];
        let closed = after[name_len..].starts_with(':');
        match SHORTCODES.iter().find(|(n, _)| closed && !name.is_empty() && n.eq_ignore_ascii_case(name)) {
            Some((_, emoji)) => {
                out.push_str(emoji);
                rest = &after[name_len + 1..];
            }
            None => {
                out.push(':');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub const SHORTCODES: &[(&str, &str)] = &[
    ("smile", "😄"),
    ("smiley", "😃"),
    ("grinning", "😀"),
    ("grin", "😁"),
    ("joy", "😂"),
    ("rofl", "🤣"),
    ("laughing", "😆"),
    ("sweat_smile", "😅"),
    ("blush", "😊"),
    ("slight_smile", "🙂"),
    ("upside_down", "🙃"),
    ("wink", "😉"),
    ("heart_eyes", "😍"),
    ("smiling_face_with_hearts", "🥰"),
    ("kissing_heart", "😘"),
    ("yum", "😋"),
    ("stuck_out_tongue", "😛"),
    ("zany_face", "🤪"),
    ("sunglasses", "😎"),
    ("nerd", "🤓"),
    ("thinking", "🤔"),
    ("hmm", "🤔"),
    ("shush", "🤫"),
    ("neutral_face", "😐"),
    ("expressionless", "😑"),
    ("no_mouth", "😶"),
    ("smirk", "😏"),
    ("unamused", "😒"),
    ("rolling_eyes", "🙄"),
    ("grimacing", "😬"),
    ("relieved", "😌"),
    ("pensive", "😔"),
    ("sleepy", "😪"),
    ("sleeping", "😴"),
    ("mask", "😷"),
    ("nauseated_face", "🤢"),
    ("vomiting", "🤮"),
    ("hot_face", "🥵"),
    ("cold_face", "🥶"),
    ("dizzy_face", "😵"),
    ("exploding_head", "🤯"),
    ("cowboy", "🤠"),
    ("partying_face", "🥳"),
    ("confused", "😕"),
    ("worried", "😟"),
    ("open_mouth", "😮"),
    ("astonished", "😲"),
    ("flushed", "😳"),
    ("pleading_face", "🥺"),
    ("cry", "😢"),
    ("sob", "😭"),
    ("scream", "😱"),
    ("sweat", "😓"),
    ("tired_face", "😫"),
    ("yawning_face", "🥱"),
    ("triumph", "😤"),
    ("rage", "😡"),
    ("angry", "😠"),
    ("cursing", "🤬"),
    ("smiling_imp", "😈"),
    ("skull", "💀"),
    ("poop", "💩"),
    ("clown", "🤡"),
    ("ghost", "👻"),
    ("alien", "👽"),
    ("robot", "🤖"),
    ("melting_face", "🫠"),
    ("salute", "🫡"),
    ("eyes", "👀"),
    ("thumbsup", "👍"),
    ("+1", "👍"),
    ("thumbsdown", "👎"),
    ("-1", "👎"),
    ("ok_hand", "👌"),
    ("pinched_fingers", "🤌"),
    ("v", "✌️"),
    ("crossed_fingers", "🤞"),
    ("call_me", "🤙"),
    ("point_up", "☝️"),
    ("point_down", "👇"),
    ("wave", "👋"),
    ("clap", "👏"),
    ("raised_hands", "🙌"),
    ("pray", "🙏"),
    ("handshake", "🤝"),
    ("muscle", "💪"),
    ("facepalm", "🤦"),
    ("shrug", "🤷"),
    ("heart", "❤️"),
    ("orange_heart", "🧡"),
    ("yellow_heart", "💛"),
    ("green_heart", "💚"),
    ("blue_heart", "💙"),
    ("purple_heart", "💜"),
    ("black_heart", "🖤"),
    ("white_heart", "🤍"),
    ("broken_heart", "💔"),
    ("sparkling_heart", "💖"),
    ("fire", "🔥"),
    ("sparkles", "✨"),
    ("star", "⭐"),
    ("star2", "🌟"),
    ("zap", "⚡"),
    ("boom", "💥"),
    ("100", "💯"),
    ("tada", "🎉"),
    ("confetti_ball", "🎊"),
    ("gift", "🎁"),
    ("trophy", "🏆"),
    ("crown", "👑"),
    ("gem", "💎"),
    ("moneybag", "💰"),
    ("check", "✅"),
    ("white_check_mark", "✅"),
    ("x", "❌"),
    ("warning", "⚠️"),
    ("question", "❓"),
    ("exclamation", "❗"),
    ("zzz", "💤"),
    ("speech_balloon", "💬"),
    ("bulb", "💡"),
    ("pizza", "🍕"),
    ("hamburger", "🍔"),
    ("fries", "🍟"),
    ("taco", "🌮"),
    ("popcorn", "🍿"),
    ("cake", "🍰"),
    ("cookie", "🍪"),
    ("beer", "🍺"),
    ("beers", "🍻"),
    ("wine_glass", "🍷"),
    ("coffee", "☕"),
    ("tea", "🍵"),
    ("video_game", "🎮"),
    ("joystick", "🕹️"),
    ("headphones", "🎧"),
    ("musical_note", "🎵"),
    ("tv", "📺"),
    ("computer", "💻"),
    ("desktop", "🖥️"),
    ("phone", "📱"),
    ("camera", "📷"),
    ("rocket", "🚀"),
    ("car", "🚗"),
    ("airplane", "✈️"),
    ("sun", "☀️"),
    ("moon", "🌙"),
    ("crescent_moon", "🌙"),
    ("rainbow", "🌈"),
    ("cloud", "☁️"),
    ("snowflake", "❄️"),
    ("umbrella", "☔"),
    ("frog", "🐸"),
    ("cat", "🐱"),
    ("dog", "🐶"),
    ("fox", "🦊"),
    ("bear", "🐻"),
    ("panda", "🐼"),
    ("monkey", "🐒"),
    ("see_no_evil", "🙈"),
    ("bug", "🐛"),
    ("butterfly", "🦋"),
    ("firefly", "✨"),
    ("goat", "🐐"),
    ("snake", "🐍"),
    ("turtle", "🐢"),
    ("penguin", "🐧"),
    ("unicorn", "🦄"),
    ("flag_br", "🇧🇷"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcodes_become_emoji() {
        assert_eq!(shortcodes(":smile: oi :fire::fire:"), "😄 oi 🔥🔥");
        assert_eq!(shortcodes("são 10:30 e :nope: fica"), "são 10:30 e :nope: fica");
        assert_eq!(shortcodes("http://localhost:3600/#abc"), "http://localhost:3600/#abc");
        assert_eq!(shortcodes(":+1: :THUMBSUP: ::"), "👍 👍 ::");
        assert_eq!(shortcodes("fim :"), "fim :");
    }

    #[test]
    fn suggestions_while_typing() {
        let s = suggest("olha :fi");
        assert_eq!(s[0], ("🔥", "fire", "olha 🔥 ".to_string()));
        assert!(s.len() <= 6);
        assert!(suggest("10:30").is_empty(), "a time isn't a shortcode");
        assert!(suggest(":f").is_empty(), "two letters at least");
        assert!(suggest("http://x:80").is_empty());
        let thumbs = suggest(":thumbs");
        assert_eq!(thumbs.iter().filter(|t| t.0 == "👍").count(), 1);
        assert_eq!(suggest(":heart")[0].1, "heart");
    }

    /// The website has the same list (index.html), so everyone sees the same emoji.
    #[test]
    fn same_list_as_the_website() {
        let html = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../index.html")).unwrap();
        let start = html.find("const SHORTCODES = new Map(").unwrap() + "const SHORTCODES = new Map(".len();
        let list: Vec<(String, String)> = serde_json::from_str(&html[start..start + html[start..].find(");").unwrap()]).unwrap();
        let ours: Vec<(String, String)> = SHORTCODES.iter().map(|(n, e)| (n.to_string(), e.to_string())).collect();
        assert_eq!(list, ours);
    }
}

//! The window's themes (the settings menu's Appearance): the colors of ui/app.slint's `Theme`,
//! the same as the website's (index.html, `[data-theme=…]`). Each theme has its own accent, which
//! the person can swap for one of `ACCENTS`.

use slint::{Color, ComponentHandle};

use crate::ui::{MainWindow, Theme};

pub struct Palette {
    pub id: &'static str,
    dark: bool,
    bg: &'static str,
    panel: &'static str,
    popup: &'static str,
    panel2: &'static str,
    hover: &'static str,
    line: &'static str,
    text: &'static str,
    dim: &'static str,
    accent: &'static str,
    danger: &'static str,
    danger_hover: &'static str,
    field: &'static str,
    stage: &'static str,
    name: &'static str,
    name_me: &'static str,
    ok: &'static str,
    warn: &'static str,
    bad: &'static str,
    /// Aero: glossy buttons, a sky (top, middle, low, grass), a lit stage, rounder corners
    glossy: bool,
    sky: [&'static str; 4],
    /// the start screen's (top, middle, low, grass)
    start: [&'static str; 4],
    stage_top: &'static str,
    radius: f32,
}

const FLAT: [&str; 4] = ["#000000"; 4];

/// Aero's see-through window: on Linux, where the compositor shows (and blurs) what's behind.
/// Windows fills a window's see-through parts in black unless it's drawn quite differently, so
/// there Aero stays solid.
const GLASS: bool = cfg!(target_os = "linux");

/// In the settings menu's order.
pub const THEMES: [Palette; 5] = [
    Palette {
        id: "dark",
        dark: true,
        bg: "#1b1b1b",
        panel: "#222222",
        popup: "#222222",
        panel2: "#2a2a2a",
        hover: "#343434",
        line: "#363636",
        text: "#dcdcdc",
        dim: "#8e8e8e",
        accent: "#f2b631",
        danger: "#e05252",
        danger_hover: "#e0525226",
        field: "#151515",
        stage: "#111111",
        name: "#e8c160",
        name_me: "#7fcf9f",
        ok: "#4caf6a",
        warn: "#d6a035",
        bad: "#d0533f",
        glossy: false,
        sky: FLAT,
        start: FLAT,
        stage_top: "#111111",
        radius: 2.0,
    },
    Palette {
        id: "light",
        dark: false,
        bg: "#f4f4f4",
        panel: "#e9e9e9",
        popup: "#e9e9e9",
        panel2: "#dddddd",
        hover: "#d2d2d2",
        line: "#c6c6c6",
        text: "#1f1f1f",
        dim: "#6b6b6b",
        accent: "#e0a21a",
        danger: "#c23a3a",
        danger_hover: "#c23a3a1f",
        field: "#ffffff",
        stage: "#d8d8d8",
        name: "#96680a",
        name_me: "#23824c",
        ok: "#2f9a52",
        warn: "#b8821c",
        bad: "#c0412d",
        glossy: false,
        sky: FLAT,
        start: FLAT,
        stage_top: "#d8d8d8",
        radius: 2.0,
    },
    // true black, for OLED screens
    Palette {
        id: "oled",
        dark: true,
        bg: "#000000",
        panel: "#0a0a0a",
        popup: "#0a0a0a",
        panel2: "#151515",
        hover: "#222222",
        line: "#1e1e1e",
        text: "#e6e6e6",
        dim: "#8a8a8a",
        accent: "#f2b631",
        danger: "#e05252",
        danger_hover: "#e0525226",
        field: "#000000",
        stage: "#000000",
        name: "#e8c160",
        name_me: "#7fcf9f",
        ok: "#4caf6a",
        warn: "#d6a035",
        bad: "#d0533f",
        glossy: false,
        sky: FLAT,
        start: FLAT,
        stage_top: "#000000",
        radius: 2.0,
    },
    // a summer night with fireflies: deep blue, warm glow
    Palette {
        id: "night",
        dark: true,
        bg: "#0e1420",
        panel: "#121a28",
        popup: "#121a28",
        panel2: "#1a2436",
        hover: "#24314a",
        line: "#263450",
        text: "#dfe6f2",
        dim: "#8796b0",
        accent: "#f5c542",
        danger: "#ec6a6a",
        danger_hover: "#ec6a6a26",
        field: "#0a0f18",
        stage: "#070b12",
        name: "#f0cf6a",
        name_me: "#7fd6a6",
        ok: "#4fc27a",
        warn: "#e0b040",
        bad: "#e0604a",
        glossy: false,
        sky: FLAT,
        start: FLAT,
        stage_top: "#070b12",
        radius: 2.0,
    },
    // Frutiger Aero: sky, glass and gloss
    Palette {
        id: "aero",
        dark: false,
        bg: "#e4f4fd",
        panel: if GLASS { "#ffffffa6" } else { "#ffffffb3" },
        popup: "#eef8fe",
        panel2: "#f4fbff",
        hover: "#d6effe",
        line: "#8cc3e4",
        text: "#0b2a44",
        dim: "#3f6684",
        accent: "#1e9be0",
        danger: "#c8382e",
        danger_hover: "#c8382e1f",
        field: "#ffffffeb",
        stage: if GLASS { "#061a2cf2" } else { "#061a2c" },
        name: "#0a68a6",
        name_me: "#2d8a2d",
        ok: "#34a853",
        warn: "#c98a12",
        bad: "#c8382e",
        glossy: true,
        // Linux: see-through, the compositor shows the desktop through it (Hyprland blurs it)
        // in a room: a clear sky; the start screen: a soft meadow
        sky: if GLASS { ["#4fb3eacc", "#cdeefcb8", "#f4fbffb8", "#ffffffb8"] } else { ["#4fb3ea", "#cdeefc", "#f4fbff", "#ffffff"] },
        start: if GLASS { ["#a8dcf6cc", "#e6f6ffb8", "#f3fbf2b8", "#c9ecb2cc"] } else { ["#a8dcf6", "#e6f6ff", "#f3fbf2", "#c9ecb2"] },
        stage_top: if GLASS { "#0f4470e6" } else { "#0f4470" },
        radius: 4.0,
    },
];

/// The accents to pick from, after the theme's own (the settings menu's first swatch).
pub const ACCENTS: [&str; 8] = ["#f2b631", "#f28c38", "#e85d5d", "#ec6fb0", "#a07cf2", "#3fa3f0", "#2ec4c4", "#4cc06a"];

/// A color from the color picker (the last swatch): "#rrggbb", not one of `ACCENTS`.
pub fn is_custom(accent: &str) -> bool {
    accent.len() == 7 && accent.starts_with('#') && accent[1..].chars().all(|c| c.is_ascii_hexdigit()) && !ACCENTS.contains(&accent)
}

/// What the settings file may say: "" (the theme's own), one of `ACCENTS`, or a picked color.
pub fn valid_accent(accent: &str) -> bool {
    accent.is_empty() || ACCENTS.contains(&accent) || is_custom(accent)
}

/// The theme's own accent.
pub fn own_accent(theme: &str) -> &'static str {
    THEMES[index(theme)].accent
}

/// The color picker's hue (0-360), saturation and brightness (0-1) as "#rrggbb".
pub fn hsv_hex(h: f32, s: f32, v: f32) -> String {
    let (h, s, v) = (h.rem_euclid(360.0) / 60.0, s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let byte = |f: f32| ((f + v - c) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
}

/// "#rrggbb" back to the picker's hue, saturation and brightness.
pub fn hex_hsv(hex: &str) -> (f32, f32, f32) {
    let (r, g, b) = rgb(hex);
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

pub fn index(id: &str) -> usize {
    THEMES.iter().position(|t| t.id == id).unwrap_or(0)
}

/// The settings menu's accents for a theme: "" (the theme's own) first, then those of `ACCENTS`
/// that look different from it (Dark's own yellow and the yellow swatch are nearly the same).
pub fn accent_choices(theme: &str) -> Vec<&'static str> {
    let own = rgb(THEMES[index(theme)].accent);
    let far = |hex: &&str| {
        let (r, g, b) = rgb(hex);
        let d = |a: u8, b: u8| (a as i32 - b as i32).pow(2);
        d(r, own.0) + d(g, own.1) + d(b, own.2) > 40 * 40
    };
    std::iter::once("").chain(ACCENTS.into_iter().filter(far)).collect()
}

/// Their colors, as the swatches show them.
pub fn swatches(theme: &str) -> Vec<Color> {
    accent_choices(theme).into_iter().map(|a| color(if a.is_empty() { THEMES[index(theme)].accent } else { a })).collect()
}

/// Paint the window: `accent` is "" (the theme's own), one of `ACCENTS`, or a picked color.
pub fn apply(ui: &MainWindow, theme: &str, accent: &str) {
    let p = &THEMES[index(theme)];
    let t = ui.global::<Theme>();
    t.set_dark(p.dark);
    t.set_bg(color(p.bg));
    t.set_panel(color(p.panel));
    t.set_popup(color(p.popup));
    t.set_panel2(color(p.panel2));
    t.set_hover(color(p.hover));
    t.set_line(color(p.line));
    t.set_text(color(p.text));
    t.set_dim(color(p.dim));
    t.set_danger(color(p.danger));
    t.set_danger_hover(color(p.danger_hover));
    t.set_field(color(p.field));
    t.set_stage(color(p.stage));
    t.set_name(color(p.name));
    t.set_name_me(color(p.name_me));
    t.set_ok(color(p.ok));
    t.set_warn(color(p.warn));
    t.set_bad(color(p.bad));
    t.set_glossy(p.glossy);
    t.set_sky_top(color(p.sky[0]));
    t.set_sky_mid(color(p.sky[1]));
    t.set_sky_low(color(p.sky[2]));
    t.set_sky_grass(color(p.sky[3]));
    t.set_start_top(color(p.start[0]));
    t.set_start_mid(color(p.start[1]));
    t.set_start_low(color(p.start[2]));
    t.set_start_grass(color(p.start[3]));
    t.set_stage_top(color(p.stage_top));
    t.set_radius(p.radius);
    let (accent, hover, on) = accent_colors(if accent.is_empty() || !valid_accent(accent) { p.accent } else { accent });
    t.set_accent(accent);
    t.set_accent_hover(hover);
    t.set_on_accent(on);
    ui.invoke_theme_changed();
}

/// An accent, the same a bit lighter (hovered), and the text that reads on it.
fn accent_colors(hex: &str) -> (Color, Color, Color) {
    let (r, g, b) = rgb(hex);
    let lighter = |c: u8| (c as f32 + (255.0 - c as f32) * 0.18) as u8;
    // relative luminance (sRGB): dark text on light accents, white on dark ones
    let lin = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let luminance = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
    let on = if luminance > 0.3 { Color::from_rgb_u8(0x1b, 0x1b, 0x1b) } else { Color::from_rgb_u8(0xff, 0xff, 0xff) };
    (Color::from_rgb_u8(r, g, b), Color::from_rgb_u8(lighter(r), lighter(g), lighter(b)), on)
}

fn rgb(hex: &str) -> (u8, u8, u8) {
    let c = color(hex);
    (c.red(), c.green(), c.blue())
}

/// "#rrggbb" or "#rrggbbaa"
pub fn color(hex: &str) -> Color {
    let h = hex.trim_start_matches('#');
    let byte = |i: usize| h.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok()).unwrap_or(0);
    let alpha = if h.len() == 8 { byte(6) } else { 255 };
    Color::from_argb_u8(alpha, byte(0), byte(2), byte(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_on_accents_reads() {
        // the yellows and greens get dark text, the darker blues and purples white
        assert_eq!(accent_colors("#f2b631").2, Color::from_rgb_u8(0x1b, 0x1b, 0x1b));
        assert_eq!(accent_colors("#1e9be0").2, Color::from_rgb_u8(0xff, 0xff, 0xff));
        assert_eq!(accent_colors("#a07cf2").2, Color::from_rgb_u8(0xff, 0xff, 0xff));
        assert_eq!(color("#ffffffb3").alpha(), 0xb3);
        assert_eq!(index("aero"), 4);
        assert_eq!(index("whatever"), 0);
        // no swatch that looks like the theme's own
        assert!(!accent_choices("dark").contains(&"#f2b631"));
        assert!(!accent_choices("night").contains(&"#f2b631"));
        assert!(!accent_choices("aero").contains(&"#3fa3f0"));
        assert!(accent_choices("aero").contains(&"#f2b631"));
        assert!(accent_choices("dark").contains(&"#f28c38"), "orange stays: it's not yellow");
        assert!(!accent_choices("light").contains(&"#f2b631"));
        assert_eq!(accent_choices("dark")[0], "");
        // the color picker
        assert_eq!(hsv_hex(0.0, 1.0, 1.0), "#ff0000");
        assert_eq!(hsv_hex(120.0, 1.0, 0.5), "#008000");
        assert_eq!(hsv_hex(359.9, 0.0, 1.0), "#ffffff");
        for hex in ["#f2b631", "#1e9be0", "#a07cf2", "#000000", "#808080"] {
            let (h, s, v) = hex_hsv(hex);
            assert_eq!(hsv_hex(h, s, v), hex);
        }
        assert!(is_custom("#123abc") && !is_custom("#f2b631") && !is_custom("") && !is_custom("#12345g"));
        assert!(valid_accent("") && valid_accent("#f2b631") && valid_accent("#123abc") && !valid_accent("red"));
    }

    /// The website has the same themes (index.html): the same colors, the same accents.
    #[test]
    fn same_colors_as_the_website() {
        let html = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../index.html")).unwrap();
        for t in &THEMES {
            let start = html.find(&format!("[data-theme=\"{}\"] {{", t.id)).unwrap_or_else(|| panic!("{} missing", t.id));
            let block = &html[start..start + html[start..].find('}').unwrap()];
            let css = |var: &str| {
                let at = block.find(&format!("--{var}: ")).unwrap_or_else(|| panic!("{}: --{var} missing", t.id)) + var.len() + 4;
                block[at..at + block[at..].find(';').unwrap()].to_string()
            };
            let pairs = [
                ("bg", t.bg), ("panel", t.panel), ("popup", t.popup), ("panel2", t.panel2), ("hover", t.hover),
                ("line", t.line), ("text", t.text), ("dim", t.dim), ("accent", t.accent), ("danger", t.danger),
                ("danger-hover", t.danger_hover), ("field", t.field), ("stage", t.stage), ("name", t.name),
                ("name-me", t.name_me), ("ok", t.ok), ("warn", t.warn), ("bad", t.bad),
            ];
            for (var, ours) in pairs {
                // the same color; how see-through it is may differ (Aero on Linux is see-through)
                let theirs = css(var);
                assert_eq!(&ours[..7], &theirs[..7], "{} --{var}: app {ours}, website {theirs}", t.id);
            }
        }
        let accents = &html[html.find("const ACCENTS = [").unwrap()..];
        let accents: Vec<&str> = accents[17..accents.find(']').unwrap()].split(", ").map(|a| a.trim_matches('\'')).collect();
        assert_eq!(accents, ACCENTS);
    }
}

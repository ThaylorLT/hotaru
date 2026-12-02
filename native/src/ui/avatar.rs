//! Profile pictures (PROTOCOL.md: Avatar): picking ours in the settings (a small square JPEG,
//! sent to everyone once), and how anyone's shows: their picture, or the first letter of their
//! name on a color of its own (the same color for the same name, on the website too).

use super::*;

/// The size a picture is made at, and the most it may take once encoded.
const SIZE: u32 = 96;

impl View {
    /// How someone shows in the list and the chat.
    pub(super) fn avatar(&self, name: &str, me: bool) -> Avatar {
        let picture = if me { self.my_avatar.clone() } else { self.avatars.get(name).cloned() };
        Avatar {
            has_picture: picture.is_some(),
            picture: picture.unwrap_or_default(),
            initial: name.chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default().into(),
            tint: crate::themes::color(name_color(name)),
        }
    }

    /// The settings' "Choose…": a picture file, cut to a square in the middle, made small.
    pub(super) fn choose_avatar(&self) {
        std::thread::spawn(|| {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Profile picture")
                .add_filter("Pictures", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
                .pick_file()
            else {
                return;
            };
            let result = std::fs::read(&path).map_err(anyhow::Error::from).and_then(|bytes| avatar_from(&bytes));
            let _ = slint::invoke_from_event_loop(move || {
                with_view(|v| match result {
                    Ok(data) => v.set_avatar(data),
                    Err(e) => v.system(&format!("Couldn't use that picture: {e:#}")),
                })
            });
        });
    }

    /// Ours changed ("" = removed): saved, shown, and sent to everyone.
    pub(super) fn set_avatar(&mut self, data: String) {
        self.my_avatar = crate::preview::decode_thumb(&data);
        self.settings.avatar = data.clone();
        self.settings.save();
        self.command(Command::Avatar(data));
        if let Some(ui) = self.ui.upgrade() {
            ui.set_my_avatar(self.avatar(&self.settings.name, true));
        }
        self.refresh();
        self.redraw_chat();
    }
}

/// A picture file as a profile picture: the middle square, 96 px, a JPEG data URL.
pub(super) fn avatar_from(bytes: &[u8]) -> anyhow::Result<String> {
    let img = image::load_from_memory(bytes)?;
    let side = img.width().min(img.height());
    let square = img.crop_imm((img.width() - side) / 2, (img.height() - side) / 2, side, side);
    let small = square.resize_exact(SIZE, SIZE, image::imageops::FilterType::Lanczos3).to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82).encode_image(&small)?;
    Ok(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(&jpeg)))
}

/// The same color for the same name (the website picks it the same way).
pub(super) fn name_color(name: &str) -> &'static str {
    const COLORS: [&str; 8] = ["#d9822b", "#c95b5b", "#c25b9f", "#8a6cd1", "#4a8fd9", "#2fa3a3", "#4fa65b", "#a69a2f"];
    let sum = name.chars().fold(0u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32));
    COLORS[(sum % COLORS.len() as u32) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_become_small_square_jpegs() {
        let wide = image::RgbImage::from_fn(400, 200, |x, _| image::Rgb([(x % 256) as u8, 80, 160]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(wide).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let data = avatar_from(&png).unwrap();
        assert!(data.starts_with("data:image/jpeg;base64,") && data.len() < 20_000, "{}", data.len());
        let back = crate::preview::decode_thumb(&data).unwrap();
        assert_eq!((back.size().width, back.size().height), (96, 96));
    }

    #[test]
    fn names_keep_their_color() {
        assert_eq!(name_color("Dani"), name_color("Dani"));
        assert_eq!(name_color(""), "#d9822b");
        // the website computes the same (index.html, nameColor)
        assert_eq!(name_color("Lucas"), "#4a8fd9");
        assert_eq!(name_color("Suélen"), name_color("Suélen"));
    }
}

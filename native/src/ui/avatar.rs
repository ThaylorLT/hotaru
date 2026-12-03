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

    /// The settings' "Choose…": a picture file, then the crop dialog (app.slint: CropDialog).
    pub(super) fn choose_avatar(&self) {
        std::thread::spawn(|| {
            // (HOTARU_TEST_PICTURE: this file instead of the file dialog, for tests)
            let path = std::env::var_os("HOTARU_TEST_PICTURE").map(std::path::PathBuf::from).or_else(|| {
                rfd::FileDialog::new()
                    .set_title("Profile picture")
                    .add_filter("Pictures", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
                    .pick_file()
            });
            let Some(path) = path else { return };
            // big photos made smaller first: the crop doesn't need 24 megapixels
            let result = std::fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(|bytes| Ok(image::load_from_memory(&bytes)?))
                .map(|img| if img.width().max(img.height()) > 1600 { img.thumbnail(1600, 1600) } else { img });
            let _ = slint::invoke_from_event_loop(move || {
                with_view(|v| match result {
                    Ok(img) => v.open_crop(img),
                    Err(e) => v.system(&format!("Couldn't use that picture: {e:#}")),
                })
            });
        });
    }

    /// The crop dialog: the picture fitted in 300×300, the biggest square in the middle.
    fn open_crop(&mut self, img: image::DynamicImage) {
        let Some(ui) = self.ui.upgrade() else { return };
        let scale = (CROP_BOX / img.width() as f32).min(CROP_BOX / img.height() as f32);
        let (w, h) = (img.width() as f32 * scale, img.height() as f32 * scale);
        let rgba = img.to_rgba8();
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height());
        ui.set_crop_source(slint::Image::from_rgba8(buffer));
        ui.set_crop_w(w);
        ui.set_crop_h(h);
        let side = w.min(h);
        ui.set_crop_size(side);
        ui.set_crop_x((w - side) / 2.0);
        ui.set_crop_y((h - side) / 2.0);
        ui.set_crop_open(true);
        self.cropping = Some((img, scale));
    }

    /// "Use picture" (or Cancel): the square, in the picture's own pixels, becomes our picture.
    pub(super) fn crop_done(&mut self, use_it: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_crop_open(false);
        ui.set_crop_source(slint::Image::default());
        let Some((img, scale)) = self.cropping.take() else { return };
        if !use_it {
            return;
        }
        let (x, y, side) = (ui.get_crop_x() / scale, ui.get_crop_y() / scale, ui.get_crop_size() / scale);
        match avatar_from_image(&img, x.round() as u32, y.round() as u32, side.round().max(1.0) as u32) {
            Ok(data) => self.set_avatar(data),
            Err(e) => self.system(&format!("Couldn't use that picture: {e:#}")),
        }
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

/// How big the picture shows in the crop dialog (its longer side).
const CROP_BOX: f32 = 300.0;

/// A picture file as a profile picture: the middle square, 96 px, a JPEG data URL.
#[cfg(test)]
pub(super) fn avatar_from(bytes: &[u8]) -> anyhow::Result<String> {
    let img = image::load_from_memory(bytes)?;
    let side = img.width().min(img.height());
    avatar_from_image(&img, (img.width() - side) / 2, (img.height() - side) / 2, side)
}

/// This square of a picture as a profile picture: 96 px, a JPEG data URL.
pub(super) fn avatar_from_image(img: &image::DynamicImage, x: u32, y: u32, side: u32) -> anyhow::Result<String> {
    let x = x.min(img.width().saturating_sub(1));
    let y = y.min(img.height().saturating_sub(1));
    let side = side.min(img.width() - x).min(img.height() - y).max(1);
    let square = img.crop_imm(x, y, side, side);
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
        // a square picked in the crop dialog, even one hanging over the edge
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(400, 200, |x, _| image::Rgb([if x < 200 { 255 } else { 0 }, 0, 0])));
        let left = avatar_from_image(&img, 0, 0, 200).unwrap();
        let px = image::load_from_memory(&base64::engine::general_purpose::STANDARD.decode(&left[23..]).unwrap()).unwrap().to_rgb8();
        assert!(px.get_pixel(48, 48)[0] > 200, "the left (red) half");
        assert!(avatar_from_image(&img, 350, 150, 200).is_ok());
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

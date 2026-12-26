//! Fonts and images that declared panels name as `"<mod_id>:<path>"`.
//!
//! `finality-ui` knows nothing about mod packages: the host installs one byte
//! loader ([`set_asset_loader`]) and this module resolves names through it.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use egui::{ColorImage, FontData, FontDefinitions, FontFamily, TextureHandle, TextureOptions};

/// Reads a package file such as `assets/my_mod/font/terminal.ttf`.
pub type AssetLoader = fn(&str) -> Option<Vec<u8>>;

static ASSET_LOADER: OnceLock<AssetLoader> = OnceLock::new();

/// Largest width or height of a mod image.
const MAX_IMAGE_SIDE: u32 = 4096;

pub fn set_asset_loader(loader: AssetLoader) {
    let _ = ASSET_LOADER.set(loader);
}

/// Splits `"my_mod:ui/logo"`, refusing anything that could leave the mod's own assets.
fn split_name(name: &str) -> Option<(&str, &str)> {
    let (mod_id, path) = name.split_once(':')?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-./".contains(&b))
    };
    (ok(mod_id)
        && ok(path)
        && !mod_id.contains(['/', '.'])
        && path.split('/').all(|part| !matches!(part, "" | "." | "..")))
    .then_some((mod_id, path))
}

fn load(path: &str) -> Option<Vec<u8>> {
    ASSET_LOADER.get().and_then(|loader| loader(path))
}

/// egui's fonts, and GNU Unifont for the scripts they lack: a player's chat, a mob's name or a sign may be in any.
pub fn default_fonts() -> FontDefinitions {
    const NAME: &str = "Unifont";
    let mut defs = FontDefinitions::default();
    let unifont = FontData::from_static(include_bytes!("../fonts/unifont.otf"));
    defs.font_data.insert(NAME.to_owned(), Arc::new(unifont));
    for faces in defs.families.values_mut() {
        faces.push(NAME.to_owned());
    }
    defs
}

#[derive(Default)]
pub struct UiAssets {
    /// Fonts read so far; `None` for one that is missing or broken.
    fonts: BTreeMap<String, Option<Arc<FontData>>>,
    images: HashMap<String, Option<TextureHandle>>,
}

impl UiAssets {
    /// Forgets everything, so edited or newly added files are read again on next use.
    /// Families already installed in egui stay usable until they are replaced.
    pub fn clear(&mut self) {
        self.fonts.clear();
        self.images.clear();
    }

    /// The family for a script's font name. A mod font takes effect one pass after it is
    /// first named; until then, or if it can't be used, the monospace font stands in.
    pub fn font_family(&mut self, ctx: &egui::Context, name: &str) -> FontFamily {
        match name {
            "proportional" => return FontFamily::Proportional,
            "monospace" => return FontFamily::Monospace,
            _ => {}
        }
        if !self.fonts.contains_key(name) {
            let font = read_font(name);
            if font.is_none() {
                log::warn!("[finality_ui] font {name:?} could not be loaded; using monospace");
            }
            let install = font.is_some();
            self.fonts.insert(name.to_owned(), font);
            if install {
                self.install_fonts(ctx);
            }
        }
        let family = FontFamily::Name(name.into());
        // egui panics on a family it does not have yet.
        let ready = self.fonts.get(name).is_some_and(Option::is_some)
            && ctx.fonts(|f| f.definitions().families.contains_key(&family));
        if ready { family } else { FontFamily::Monospace }
    }

    fn install_fonts(&self, ctx: &egui::Context) {
        let mut defs = default_fonts();
        let fallback = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
        for (name, data) in &self.fonts {
            let Some(data) = data else { continue };
            defs.font_data.insert(name.clone(), data.clone());
            let mut faces = vec![name.clone()];
            faces.extend(fallback.iter().cloned());
            defs.families.insert(FontFamily::Name(name.as_str().into()), faces);
        }
        ctx.set_fonts(defs);
    }

    pub fn image(&mut self, ctx: &egui::Context, name: &str) -> Option<TextureHandle> {
        if let Some(cached) = self.images.get(name) {
            return cached.clone();
        }
        let handle = match read_image(name) {
            Ok(image) => {
                let max_side = ctx.input(|i| i.max_texture_side);
                (image.width() <= max_side && image.height() <= max_side)
                    .then(|| ctx.load_texture(name, image, TextureOptions::NEAREST))
            }
            Err(err) => {
                log::warn!("[finality_ui] image {name:?} could not be loaded: {err}");
                None
            }
        };
        self.images.insert(name.to_owned(), handle.clone());
        handle
    }
}

fn read_font(name: &str) -> Option<Arc<FontData>> {
    let (mod_id, path) = split_name(name)?;
    let bytes = ["ttf", "otf"]
        .iter()
        .find_map(|ext| load(&format!("assets/{mod_id}/font/{path}.{ext}")))?;
    usable_font(&bytes).then(|| Arc::new(FontData::from_owned(bytes)))
}

/// Lays out a character in a throwaway context's fonts, so a broken file is never installed.
fn usable_font(bytes: &[u8]) -> bool {
    let sfnt = bytes.len() > 12
        && matches!(&bytes[..4], [0, 1, 0, 0] | b"OTTO" | b"true");
    if !sfnt {
        return false;
    }
    let data = bytes.to_vec();
    std::panic::catch_unwind(move || {
        let mut defs = FontDefinitions::empty();
        defs.font_data.insert("probe".to_owned(), Arc::new(FontData::from_owned(data)));
        defs.families.insert(FontFamily::Monospace, vec!["probe".to_owned()]);
        defs.families.insert(FontFamily::Proportional, vec!["probe".to_owned()]);
        let ctx = egui::Context::default();
        ctx.set_fonts(defs);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("A");
        });
        output.textures_delta.clear();
        ctx.fonts_mut(|f| f.has_glyph(&egui::FontId::monospace(14.0), 'A'))
    })
    .unwrap_or(false)
}

fn read_image(name: &str) -> Result<ColorImage, String> {
    let (mod_id, path) =
        split_name(name).ok_or("expected \"<mod_id>:<path>\" with lowercase letters, digits, _ - . /")?;
    let file = format!("assets/{mod_id}/textures/{path}.png");
    let bytes = load(&file).ok_or_else(|| format!("{file} not found"))?;
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    reader.limits(limits);
    let rgba = reader.decode().map_err(|e| e.to_string())?.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_the_mods_assets() {
        assert_eq!(split_name("my_mod:ui/logo"), Some(("my_mod", "ui/logo")));
        for bad in ["logo", ":logo", "m:", "m:../x", "m:/etc", "m:a//b", "../m:x", "m:a\\b", "M:x"] {
            assert_eq!(split_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_working_fonts_are_accepted() {
        let hack = &FontDefinitions::default().font_data["Hack"];
        assert!(usable_font(hack.bytes()));
        assert!(!usable_font(b"not a font at all"));
        let mut truncated = vec![0, 1, 0, 0];
        truncated.extend([0xff; 64]);
        assert!(!usable_font(&truncated));
    }

    /// Text of every script can be read, in egui's fonts and in a mod's own.
    #[test]
    fn every_script_has_glyphs() {
        let ctx = egui::Context::default();
        ctx.set_fonts(default_fonts());
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("A");
        });
        output.textures_delta.clear();
        for c in "aéЖαłñ中文字体あア한글עבעربไทยहिन्दीԱბ→■".chars() {
            for font in [egui::FontId::proportional(13.0), egui::FontId::monospace(13.0)] {
                assert!(ctx.fonts_mut(|f| f.has_glyph(&font, c)), "{c:?} in {font:?}");
            }
        }
    }
}

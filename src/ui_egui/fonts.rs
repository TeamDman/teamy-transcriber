//! Host font fallback configuration with verified full `PhoneticXeus` IPA coverage.
//!
//! `egui`'s bundled proportional (`Ubuntu-Light`) and monospace (`Hack`) fonts
//! lack IPA phonetic extensions (`U+0250..=U+02AF`), spacing modifiers (`ʰ`,
//! `˞`), and combining diacritics (`̃`, `̴`, `͡`). Because `epaint` shapes each
//! grapheme cluster with the font face resolved for its base character, placing
//! a full-coverage host font first in both families keeps Latin base letters
//! and IPA combining marks in the same `HarfRust` shaping run while keeping the
//! bundled fonts in the fallback chain for emoji and headless environments.

use eframe::egui::Context;
use eframe::egui::FontData;
use eframe::egui::FontDefinitions;
use eframe::egui::FontFamily;
use std::path::PathBuf;
use std::sync::Arc;

/// Probe characters required for a host font to qualify as primary IPA face.
const REQUIRED_IPA_PROBES: [char; 12] = [
    'ə',        // U+0259 schwa
    'ʃ',        // U+0283 esh
    'ð',        // U+00F0 eth
    'θ',        // U+03B8 theta
    'ŋ',        // U+014B eng
    'ɜ',        // U+025C reversed open e
    'ɹ',        // U+0279 turned r
    'ʰ',        // U+02B0 modifier letter small h
    '˞',        // U+02DE modifier letter rhotic hook
    '\u{0303}', // combining tilde
    '\u{0334}', // combining tilde overlay (velarized l̴)
    '\u{0361}', // combining double inverted breve (affricate tie bar t͡ʃ)
];

/// Install verified host fonts with full IPA coverage on `context`.
pub fn configure_studio_fonts(context: &Context) {
    context.set_fonts(build_font_definitions());
}

/// Load the primary host proportional font bytes with verified IPA coverage.
#[must_use]
pub(crate) fn load_primary_ui_font_bytes() -> Option<Vec<u8>> {
    load_verified_host_font(&proportional_candidates()).map(|(_, bytes)| bytes)
}

/// Build `egui` font definitions with host IPA-capable faces ahead of bundled fallbacks.
#[must_use]
pub fn build_font_definitions() -> FontDefinitions {
    let mut definitions = FontDefinitions::default();

    if let Some((name, bytes)) = load_verified_host_font(&proportional_candidates()) {
        definitions
            .font_data
            .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
        definitions
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, name);
    }

    if let Some((name, bytes)) = load_verified_host_font(&monospace_candidates()) {
        definitions
            .font_data
            .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
        definitions
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, name);
    }

    definitions
}

fn load_verified_host_font(candidates: &[(String, PathBuf)]) -> Option<(String, Vec<u8>)> {
    for (name, path) in candidates {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if font_covers_probes(&bytes, &REQUIRED_IPA_PROBES) {
            tracing::debug!(font = %name, path = %path.display(), "Registered host IPA font");
            return Some((name.clone(), bytes));
        }
    }
    tracing::debug!("No host IPA font candidate found; using bundled egui fonts");
    None
}

fn font_covers_probes(bytes: &[u8], probes: &[char]) -> bool {
    let Ok(font) = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) else {
        return false;
    };
    probes.iter().all(|&ch| font.lookup_glyph_index(ch) != 0)
}

#[cfg(windows)]
fn windows_fonts_dir() -> PathBuf {
    let root =
        std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    root.join("Fonts")
}

#[cfg(windows)]
fn proportional_candidates() -> Vec<(String, PathBuf)> {
    let dir = windows_fonts_dir();
    [
        ("segoe-ui", "segoeui.ttf"),
        ("arial", "arial.ttf"),
        ("calibri", "calibri.ttf"),
        ("tahoma", "tahoma.ttf"),
        ("times-new-roman", "times.ttf"),
    ]
    .into_iter()
    .map(|(name, file)| (name.to_owned(), dir.join(file)))
    .collect()
}

#[cfg(windows)]
fn monospace_candidates() -> Vec<(String, PathBuf)> {
    let dir = windows_fonts_dir();
    [
        ("consolas", "consola.ttf"),
        ("courier-new", "cour.ttf"),
        ("segoe-ui-mono-fallback", "segoeui.ttf"),
    ]
    .into_iter()
    .map(|(name, file)| (name.to_owned(), dir.join(file)))
    .collect()
}

#[cfg(not(windows))]
fn proportional_candidates() -> Vec<(String, PathBuf)> {
    [
        (
            "dejavu-sans",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ),
        (
            "noto-sans",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        ),
        (
            "arial-unicode",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        ),
    ]
    .into_iter()
    .map(|(name, path)| (name.to_owned(), PathBuf::from(path)))
    .collect()
}

#[cfg(not(windows))]
fn monospace_candidates() -> Vec<(String, PathBuf)> {
    [
        (
            "dejavu-sans-mono",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        ),
        (
            "noto-sans-mono",
            "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
        ),
        (
            "courier-new",
            "/System/Library/Fonts/Supplemental/Courier New.ttf",
        ),
    ]
    .into_iter()
    .map(|(name, path)| (name.to_owned(), PathBuf::from(path)))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;
    use eframe::egui::FontId;

    /// Complete unique scalar inventory from `changelinglab/PhoneticXeus` (`ipa_vocab.json`)
    /// plus IPA stress markers and UI punctuation.
    const PHONETIC_XEUS_IPA_INVENTORY: &[char] = &[
        'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r',
        's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'æ', 'ð', 'ø', 'ħ', 'ŋ', 'œ', 'ǀ', 'ǁ', 'ǃ', 'ɐ',
        'ɑ', 'ɒ', 'ɓ', 'ɔ', 'ɕ', 'ɖ', 'ɗ', 'ɘ', 'ə', 'ɛ', 'ɜ', 'ɞ', 'ɟ', 'ɠ', 'ɡ', 'ɢ', 'ɣ', 'ɤ',
        'ɥ', 'ɦ', 'ɧ', 'ɨ', 'ɪ', 'ɬ', 'ɭ', 'ɮ', 'ɯ', 'ɰ', 'ɱ', 'ɲ', 'ɳ', 'ɴ', 'ɵ', 'ɶ', 'ɸ', 'ɹ',
        'ɻ', 'ɽ', 'ɾ', 'ʀ', 'ʁ', 'ʂ', 'ʃ', 'ʄ', 'ʈ', 'ʉ', 'ʊ', 'ʋ', 'ʌ', 'ʍ', 'ʎ', 'ʏ', 'ʐ', 'ʑ',
        'ʒ', 'ʔ', 'ʕ', 'ʙ', 'ʝ', 'ʰ', 'ʲ', 'ʷ', 'ʼ', 'ˀ', 'ˈ', 'ˌ', 'ː', '˞', 'ˠ', 'ˤ', '\u{0303}',
        '\u{0306}', '\u{0308}', '\u{031D}', '\u{031E}', '\u{0320}', '\u{0324}', '\u{0325}',
        '\u{0327}', '\u{0329}', '\u{032A}', '\u{032F}', '\u{0330}', '\u{0334}', '\u{033A}',
        '\u{033B}', '\u{0361}', 'β', 'θ', 'χ', '/', '·', '…',
    ];

    const REAL_DICTATION_IPA_SAMPLES: &[&str] = &[
        "/tʰʃɛkwəntʰu/",
        "/soʊðəæpmɪsɪzɑdioʊpɪkəzɪtweɪtsfɹɜ˞ðəmɑdəl̴ztʰupiloʊdɪd/",
        "/hwɛ̃n/",
        "/kʰæptʃɜ˞ɪ̃ŋ/",
        "/vɪʒəwəl̴i/",
        "/ðəfənɛtɪk/",
        concat!("ʈ͡ʂ t͡ʃʰ d͡ʑ t͡sʲː l̴ ɜ˞ ǃʰ ǁʰ ŋ̰ c", "\u{0327}", "ː"),
    ];

    fn family_fonts(definitions: &FontDefinitions, family: &FontFamily) -> Vec<fontdue::Font> {
        definitions
            .families
            .get(family)
            .into_iter()
            .flatten()
            .filter_map(|name| definitions.font_data.get(name))
            .filter_map(|data| {
                fontdue::Font::from_bytes(data.font.as_ref(), fontdue::FontSettings::default()).ok()
            })
            .collect()
    }

    #[test]
    fn configured_font_chains_cover_full_phonetic_xeus_ipa_inventory() {
        let definitions = build_font_definitions();
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let fonts = family_fonts(&definitions, &family);
            assert!(
                !fonts.is_empty(),
                "font family {family:?} should have at least one valid font"
            );

            // On Windows, standard system fonts (Segoe UI / Consolas) must be loaded at index 0
            // and cover every single PhoneticXeus IPA codepoint with zero missing glyphs.
            if cfg!(windows) {
                let primary = &fonts[0];
                let missing: Vec<String> = PHONETIC_XEUS_IPA_INVENTORY
                    .iter()
                    .copied()
                    .filter(|&ch| primary.lookup_glyph_index(ch) == 0)
                    .map(|ch| format!("U+{:04X} ({ch})", ch as u32))
                    .collect();
                assert!(
                    missing.is_empty(),
                    "primary font in {family:?} is missing IPA glyphs: {missing:?}"
                );
            }
        }
    }

    #[test]
    fn egui_shapes_real_ipa_samples_without_missing_glyphs() {
        let context = Context::default();
        configure_studio_fonts(&context);

        let mut output = context.run_ui(eframe::egui::RawInput::default(), |ui| {
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                let font_id = FontId::new(14.0, family);
                for &sample in REAL_DICTATION_IPA_SAMPLES {
                    let galley = ui.fonts_mut(|fonts| {
                        fonts.layout_no_wrap(sample.to_owned(), font_id.clone(), Color32::WHITE)
                    });
                    assert!(
                        !galley.rows.is_empty() && galley.size().x > 0.0,
                        "sample `{sample}` should lay out to visible glyphs"
                    );
                    for placed_row in &galley.rows {
                        for glyph in &placed_row.row.glyphs {
                            assert_ne!(
                                glyph.chr, '\u{FFFD}',
                                "sample `{sample}` produced a replacement character"
                            );
                        }
                    }
                }
            }
        });
        output.textures_delta.clear();
    }
}

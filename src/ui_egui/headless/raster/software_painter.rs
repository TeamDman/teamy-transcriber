// Adapted from TeamDman's teamy-git-raster (a14fa68), MPL-2.0.
use super::texture::Texture;
use super::triangle;
use eframe::egui::epaint::ClippedPrimitive;
use eframe::egui::epaint::Color32;
use eframe::egui::epaint::ColorImage;
use eframe::egui::epaint::ImageData;
use eframe::egui::epaint::ImageDelta;
use eframe::egui::epaint::Primitive;
use eframe::egui::epaint::TextureId;
use eframe::egui::epaint::textures::TextureOptions;
use eyre::ensure;
use eyre::eyre;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Default)]
pub struct SoftwarePainter {
    textures: HashMap<TextureId, Texture>,
    clear: Color32,
}

impl SoftwarePainter {
    /// Start each frame with eframe's normalized, premultiplied clear color.
    /// Translucent modal backdrops leave part of this color visible.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Quantize normalized color channels to the native eight-bit surface"
    )]
    pub fn with_clear_color(color: [f32; 4]) -> Self {
        let [r, g, b, a] = color.map(|channel| (channel * 255.).round() as u8);
        Self {
            clear: Color32::from_rgba_premultiplied(r, g, b, a),
            ..Self::default()
        }
    }

    /// Keep the glyph atlas current even on frames we don't capture.
    /// # Errors
    /// Rejects invalid patches and texture modes not used by the reader.
    pub fn update(
        &mut self,
        changes: impl IntoIterator<Item = (TextureId, ImageDelta)>,
    ) -> eyre::Result<()> {
        for (id, delta) in changes {
            let ImageData::Color(image) = delta.image;
            ensure!(
                matches!(
                    delta.options,
                    TextureOptions::LINEAR | TextureOptions::NEAREST
                ),
                "unsupported offscreen texture options"
            );
            let [w, h] = image.size;
            ensure!(
                w > 0 && h > 0 && w.checked_mul(h) == Some(image.pixels.len()),
                "invalid texture dimensions"
            );
            let linear = delta.options == TextureOptions::LINEAR;
            if let Some([x, y]) = delta.pos {
                let texture = self
                    .textures
                    .get_mut(&id)
                    .ok_or_else(|| eyre!("texture patch before allocation"))?;
                texture.linear = linear;
                let [width, height] = texture.image.size;
                ensure!(
                    x <= width && w <= width - x && y <= height && h <= height - y,
                    "texture patch out of bounds"
                );
                let target = Arc::make_mut(&mut texture.image);
                for (row, pixels) in image.pixels.chunks_exact(w).enumerate() {
                    let offset = (y + row) * width + x;
                    target.pixels[offset..offset + w].copy_from_slice(pixels);
                }
            } else {
                self.textures.insert(id, Texture { image, linear });
            }
        }
        Ok(())
    }

    /// Release textures after painting.
    pub fn free<'a>(&mut self, ids: impl IntoIterator<Item = &'a TextureId>) {
        for id in ids {
            self.textures.remove(id);
        }
    }

    /// Rasterize a single root viewport in physical pixels.
    /// # Errors
    /// Rejects missing textures, invalid meshes and GPU callbacks.
    pub fn paint(&self, size: [u16; 2], jobs: &[ClippedPrimitive]) -> eyre::Result<ColorImage> {
        let [w, h] = size;
        ensure!(
            w > 0 && h > 0 && u32::from(w) * u32::from(h) <= 32_000_000,
            "invalid capture dimensions"
        );
        let mut canvas = ColorImage::filled(size.map(usize::from), self.clear);
        for job in jobs {
            let Primitive::Mesh(mesh) = &job.primitive else {
                eyre::bail!("native paint callbacks are unavailable in headless mode");
            };
            let texture = self
                .textures
                .get(&mesh.texture_id)
                .ok_or_else(|| eyre!("missing offscreen texture"))?;
            ensure!(
                mesh.is_valid() && mesh.indices.len().is_multiple_of(3),
                "invalid offscreen mesh"
            );
            for indices in mesh.indices.as_chunks::<3>().0 {
                let vertices = indices.map(|i| mesh.vertices[i as usize]);
                triangle::draw(&mut canvas, job.clip_rect, texture, vertices);
            }
        }
        Ok(canvas)
    }
}

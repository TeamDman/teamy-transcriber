// Adapted from TeamDman's teamy-git-raster (a14fa68), MPL-2.0.
use eframe::egui::epaint::Color32;
use eframe::egui::epaint::ColorImage;
use eframe::egui::epaint::Pos2;
use std::sync::Arc;

#[derive(Debug)]
pub(super) struct Texture {
    pub(super) image: Arc<ColorImage>,
    pub(super) linear: bool,
}

impl Texture {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Clamped nonnegative texel offsets in egui's small font atlas"
    )]
    pub(super) fn sample(&self, uv: Pos2) -> Color32 {
        let [width, height] = self.image.size;
        let u = uv.x * width as f32;
        let v = uv.y * height as f32;
        if !self.linear {
            return self.image.pixels
                [(v as usize).min(height - 1) * width + (u as usize).min(width - 1)];
        }
        // Texture coordinates address texel centers, with clamp-to-edge.
        let u = (u - 0.5).clamp(0., (width - 1) as f32);
        let v = (v - 0.5).clamp(0., (height - 1) as f32);
        let x = u as usize;
        let y = v as usize;
        let left = self.image.pixels[y * width + x];
        if u.fract() == 0. && v.fract() == 0. {
            return left;
        }
        let right = (x + 1).min(width - 1);
        let bottom = (y + 1).min(height - 1);
        let row = |row_index: usize| {
            self.image.pixels[row_index * width + x]
                .lerp_to_gamma(self.image.pixels[row_index * width + right], u.fract())
        };
        row(y).lerp_to_gamma(row(bottom), v.fract())
    }
}

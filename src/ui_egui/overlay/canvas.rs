//! Pure-Rust premultiplied-BGRA32 renderer for the translucent floating dictation overlay.
//!
//! Draws a frosted translucent rounded card with soft outer drop shadow, live rolling
//! voice-activity waveform ribbon, and word-wrapped streaming transcript lines (with
//! full IPA glyph coverage via `fontdue`) for direct presentation through Win32
//! `UpdateLayeredWindow`.

use crate::ui_egui::fonts;
use crate::ui_egui::hotkeys::OverlayPhase;
use crate::ui_egui::hotkeys::OverlayState;
use crate::ui_egui::session::WaveformBin;
use crate::ui_egui::theme::StudioTheme;
use eframe::egui::Color32;
use fontdue::Font;
use fontdue::FontSettings;
use fontdue::Metrics;
use std::collections::HashMap;
use std::time::Duration;
use std::time::Instant;

/// Logical dimensions of the floating card itself (excluding outer drop-shadow margin).
pub(crate) const CARD_LOGICAL_WIDTH: f32 = 436.0;
pub(crate) const CARD_LOGICAL_HEIGHT: f32 = 214.0;
/// Outer shadow padding on every edge of the layered surface.
pub(crate) const SHADOW_MARGIN_LOGICAL: f32 = 10.0;
/// Total logical dimensions of the layered overlay surface.
pub(crate) const SURFACE_LOGICAL_WIDTH: f32 = CARD_LOGICAL_WIDTH + SHADOW_MARGIN_LOGICAL * 2.0;
pub(crate) const SURFACE_LOGICAL_HEIGHT: f32 = CARD_LOGICAL_HEIGHT + SHADOW_MARGIN_LOGICAL * 2.0;

const WAVEFORM_WINDOW_SECS: f32 = 4.5;
const CARD_CORNER_RADIUS_DP: f32 = 11.0;
const CARD_ALPHA: u8 = 232;
const WELL_ALPHA: u8 = 224;

/// Integer pixel rectangle in surface coordinates (top-left origin).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PixelRect {
    #[must_use]
    pub(crate) const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }
}

/// Snapshot of live dictation state drawn into one overlay frame.
#[derive(Debug)]
pub(crate) struct OverlayFrameInput {
    pub phase: OverlayPhase,
    pub hotkey_label: String,
    pub accent_color: Color32,
    pub speech_active: bool,
    pub vad_probability: Option<f32>,
    pub waveform_bins: Vec<WaveformBin>,
    pub transcript: String,
    pub now: Instant,
    pub close_hovered: bool,
    pub controls: OverlayState,
}

/// Rendered premultiplied-BGRA32 frame and interactive hit targets.
#[derive(Debug)]
pub(crate) struct OverlayFrameOutput {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA pixels (`width * height * 4`), top-down row order.
    pub bgra: Vec<u8>,
    /// Hit rectangle for the `×` dismiss button.
    pub close_rect: PixelRect,
    pub buttons: [PixelRect; 5],
}

struct CachedGlyph {
    metrics: Metrics,
    bitmap: Vec<u8>,
}

/// Stateful font/glyph cache for 60fps overlay rendering.
pub(crate) struct OverlayRenderer {
    font: Option<Font>,
    glyph_cache: HashMap<(char, u16), CachedGlyph>,
}

impl std::fmt::Debug for OverlayRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OverlayRenderer")
            .field("has_font", &self.font.is_some())
            .field("cached_glyphs", &self.glyph_cache.len())
            .finish_non_exhaustive()
    }
}

impl OverlayRenderer {
    /// Load the primary host IPA font once for the lifetime of the overlay.
    #[must_use]
    pub(crate) fn new() -> Self {
        let font = fonts::load_primary_ui_font_bytes()
            .and_then(|bytes| Font::from_bytes(bytes, FontSettings::default()).ok());
        Self {
            font,
            glyph_cache: HashMap::new(),
        }
    }

    /// Compute the physical pixel dimensions for a given DPI scale (`dpi / 96.0`).
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped positive logical surface size times DPI scale fits in u32"
    )]
    pub(crate) fn surface_pixel_size(scale: f32) -> (u32, u32) {
        let s = sanitize_scale(scale);
        let width = (SURFACE_LOGICAL_WIDTH * s).round().clamp(64.0, 4096.0) as u32;
        let height = (SURFACE_LOGICAL_HEIGHT * s).round().clamp(64.0, 4096.0) as u32;
        (width, height)
    }

    /// Render one premultiplied-BGRA32 frame at `scale` (`dpi / 96.0`).
    pub(crate) fn render(&mut self, input: &OverlayFrameInput, scale: f32) -> OverlayFrameOutput {
        let scale = sanitize_scale(scale);
        let (width, height) = Self::surface_pixel_size(scale);
        let byte_len = (width as usize) * (height as usize) * 4;
        let mut bgra = vec![0_u8; byte_len];

        let margin = SHADOW_MARGIN_LOGICAL * scale;
        let card_x = margin;
        let card_y = margin;
        #[expect(
            clippy::cast_precision_loss,
            reason = "bounded overlay pixel dimensions fit cleanly in f32"
        )]
        let card_w = (width as f32) - margin * 2.0;
        #[expect(
            clippy::cast_precision_loss,
            reason = "bounded overlay pixel dimensions fit cleanly in f32"
        )]
        let card_h = (height as f32) - margin * 2.0;

        let accent_highlight = StudioTheme::lift_for_dark_surface(input.accent_color, 0.22);
        let border_color = match input.phase {
            OverlayPhase::Finishing => StudioTheme::WARNING,
            OverlayPhase::Listening | OverlayPhase::Hidden => {
                if input.speech_active {
                    accent_highlight
                } else {
                    input.accent_color
                }
            }
        };

        let mut surface = PremulSurface {
            width,
            height,
            bgra: &mut bgra,
        };

        draw_shadowed_card(
            &mut surface,
            card_x,
            card_y,
            card_w,
            card_h,
            CARD_CORNER_RADIUS_DP * scale,
            StudioTheme::PANEL,
            CARD_ALPHA,
            border_color,
            1.4 * scale,
            margin,
        );

        let pad_x = 12.0 * scale;
        let pad_y = 9.0 * scale;
        let inner_x = card_x + pad_x;
        let inner_w = (card_w - pad_x * 2.0).max(16.0);
        let header_y = card_y + pad_y;
        let header_h = 20.0 * scale;

        let close_rect = self.draw_header(
            &mut surface,
            input,
            inner_x,
            header_y,
            inner_w,
            header_h,
            scale,
        );

        let wave_y = header_y + header_h + 6.0 * scale;
        let wave_h = 44.0 * scale;
        draw_waveform_well(&mut surface, input, inner_x, wave_y, inner_w, wave_h, scale);

        let text_y = wave_y + wave_h + 7.0 * scale;
        let text_bottom = card_y + card_h - pad_y - 36.0 * scale;
        let text_h = (text_bottom - text_y).max(16.0);
        self.draw_transcript(&mut surface, input, inner_x, text_y, inner_w, text_h, scale);

        let buttons = self.draw_controls(
            &mut surface,
            input,
            inner_x,
            text_bottom + 8.0 * scale,
            scale,
            accent_highlight,
        );
        OverlayFrameOutput {
            width,
            height,
            bgra,
            close_rect,
            buttons,
        }
    }

    fn draw_controls(
        &mut self,
        surface: &mut PremulSurface<'_>,
        input: &OverlayFrameInput,
        start_x: f32,
        y: f32,
        scale: f32,
        accent_highlight: Color32,
    ) -> [PixelRect; 5] {
        let state = &input.controls;
        let mut buttons = [PixelRect::default(); 5];
        let mut x = start_x;
        let h = 25.0 * scale;
        let armed = if state.dot_arming {
            "Arming…"
        } else if state.dot_armed {
            "Dot on"
        } else {
            "Send to Dot"
        };
        let dot_available = state.dot_ready || state.dot_armed;
        for (i, (label, selected, width)) in [
            ("Paste on close", state.delivery.paste_on_close, 104.0),
            ("IPA", state.show_phonemes, 44.0),
            (armed, state.dot_armed, 88.0),
            ("On close", !state.delivery.continuous, 68.0),
            ("Continuous", state.delivery.continuous, 88.0),
        ]
        .into_iter()
        .enumerate()
        {
            let enabled = input.phase == OverlayPhase::Listening && (i <= 1 || dot_available);
            let w = width * scale;
            let fill = if selected {
                if i == 2 {
                    StudioTheme::WARNING
                } else {
                    accent_highlight
                }
            } else {
                StudioTheme::PANEL_ALT
            };
            surface.fill_rounded_rect(
                x,
                y,
                w,
                h,
                5.0 * scale,
                fill,
                if selected { 232 } else { 214 },
            );
            let size = 11.5 * scale;
            let offset = (w - self.measure_text(label, size)) * 0.5;
            self.draw_text(
                surface,
                label,
                x + offset,
                y + h * 0.5 + size * 0.34,
                size,
                if !enabled {
                    StudioTheme::MUTED
                } else if selected {
                    StudioTheme::BG
                } else {
                    StudioTheme::TEXT
                },
                255,
            );
            if enabled {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "bounded overlay button pixel coordinates fit in i32"
                )]
                {
                    buttons[i] = PixelRect {
                        x: x.round() as i32,
                        y: y.round() as i32,
                        width: w.round() as i32,
                        height: h.round() as i32,
                    };
                }
            }
            x += w + 5.0 * scale;
        }
        buttons
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "header coordinates and styling are passed directly from the layout pass"
    )]
    fn draw_header(
        &mut self,
        surface: &mut PremulSurface<'_>,
        input: &OverlayFrameInput,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        scale: f32,
    ) -> PixelRect {
        let cy = y + height * 0.5;
        let accent_label = StudioTheme::lift_for_dark_surface(input.accent_color, 0.26);
        let (dot_color, status_label) = match input.phase {
            OverlayPhase::Finishing => (StudioTheme::WARNING, "Finishing transcription..."),
            OverlayPhase::Listening | OverlayPhase::Hidden => {
                if input.speech_active {
                    (accent_label, "Listening")
                } else {
                    (
                        StudioTheme::lift_for_dark_surface(input.accent_color, 0.14),
                        "Listening",
                    )
                }
            }
        };

        let dot_r = 4.0 * scale;
        let dot_cx = x + dot_r + 1.0 * scale;
        // Soft halo + solid status dot.
        surface.fill_circle(dot_cx, cy, dot_r * 1.9, dot_color, 52);
        surface.fill_circle(dot_cx, cy, dot_r, dot_color, 255);

        let font_size = 12.5 * scale;
        let text_x = dot_cx + dot_r + 7.0 * scale;
        let baseline_y = cy + font_size * 0.34;
        self.draw_text(
            surface,
            status_label,
            text_x,
            baseline_y,
            font_size,
            dot_color,
            255,
        );

        let close_size = 18.0 * scale;
        let close_x = x + width - close_size;
        let close_y = cy - close_size * 0.5;
        if input.close_hovered {
            surface.fill_rounded_rect(
                close_x,
                close_y,
                close_size,
                close_size,
                4.0 * scale,
                StudioTheme::PANEL_ALT,
                220,
            );
        }
        let cross_pad = 5.2 * scale;
        let cross_color = if input.close_hovered {
            StudioTheme::TEXT
        } else {
            StudioTheme::MUTED
        };
        surface.draw_line(
            close_x + cross_pad,
            close_y + cross_pad,
            close_x + close_size - cross_pad,
            close_y + close_size - cross_pad,
            1.4 * scale,
            cross_color,
            240,
        );
        surface.draw_line(
            close_x + close_size - cross_pad,
            close_y + cross_pad,
            close_x + cross_pad,
            close_y + close_size - cross_pad,
            1.4 * scale,
            cross_color,
            240,
        );

        if input.phase == OverlayPhase::Listening && !input.hotkey_label.is_empty() {
            let hint = format!("{} to finish", input.hotkey_label);
            let hint_size = 11.0 * scale;
            let hint_w = self.measure_text(&hint, hint_size);
            let hint_x = (close_x - 8.0 * scale - hint_w).max(text_x + 74.0 * scale);
            self.draw_text(
                surface,
                &hint,
                hint_x,
                cy + hint_size * 0.34,
                hint_size,
                StudioTheme::MUTED,
                210,
            );
        }

        #[expect(
            clippy::cast_possible_truncation,
            reason = "overlay coordinates are bounded well within i32"
        )]
        PixelRect {
            x: close_x.floor() as i32,
            y: close_y.floor() as i32,
            width: close_size.ceil() as i32,
            height: close_size.ceil() as i32,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "transcript layout bounds are passed directly from the render pass"
    )]
    fn draw_transcript(
        &mut self,
        surface: &mut PremulSurface<'_>,
        input: &OverlayFrameInput,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        scale: f32,
    ) {
        if input.transcript.trim().is_empty() {
            let placeholder = match input.phase {
                OverlayPhase::Finishing => "Waiting for speech to finish...",
                OverlayPhase::Listening | OverlayPhase::Hidden => "Speak now...",
            };
            let size = 13.0 * scale;
            self.draw_text(
                surface,
                placeholder,
                x,
                y + size + 2.0 * scale,
                size,
                StudioTheme::MUTED,
                200,
            );
            return;
        }

        let words_size = 13.5 * scale;
        let ipa_size = 11.5 * scale;
        let mut visual_lines: Vec<(String, f32, Color32, f32)> = Vec::new();
        for raw_line in input.transcript.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let is_ipa = raw_line.starts_with("  /") && trimmed.ends_with('/');
            let (font_size, color, line_step) = if is_ipa {
                (ipa_size, StudioTheme::MUTED, ipa_size * 1.28)
            } else {
                (words_size, StudioTheme::TEXT, words_size * 1.32)
            };
            for wrapped in self.wrap_line(trimmed, font_size, width) {
                visual_lines.push((wrapped, font_size, color, line_step));
            }
        }

        // Auto-scroll to the bottom: keep as many trailing lines as fit inside `height`.
        let mut used_h = 0.0_f32;
        let mut start_index = visual_lines.len();
        for (idx, (_, _, _, step)) in visual_lines.iter().enumerate().rev() {
            if used_h + *step > height + 1.0 && start_index < visual_lines.len() {
                break;
            }
            used_h += *step;
            start_index = idx;
        }

        let mut cursor_y = y;
        for (line, font_size, color, step) in &visual_lines[start_index..] {
            let baseline = cursor_y + *font_size * 0.92;
            if baseline <= y + height + 2.0 * scale {
                self.draw_text(surface, line, x, baseline, *font_size, *color, 250);
            }
            cursor_y += *step;
        }
    }

    fn wrap_line(&mut self, text: &str, font_size: f32, max_width: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current = String::new();
        for word in text.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_owned()
            } else {
                format!("{current} {word}")
            };
            if self.measure_text(&candidate, font_size) <= max_width || current.is_empty() {
                current = candidate;
            } else {
                lines.push(current);
                current = String::new();
                word.clone_into(&mut current);
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines
    }

    fn measure_text(&mut self, text: &str, font_size: f32) -> f32 {
        let mut width = 0.0_f32;
        for ch in text.chars() {
            width += self.glyph_advance(ch, font_size);
        }
        width
    }

    fn glyph_advance(&mut self, ch: char, font_size: f32) -> f32 {
        self.cached_glyph(ch, font_size)
            .map_or(font_size * 0.5, |glyph| glyph.metrics.advance_width)
    }

    fn cached_glyph(&mut self, ch: char, font_size: f32) -> Option<&CachedGlyph> {
        let font = self.font.as_ref()?;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "quantized font size in quarter-pixels fits in u16"
        )]
        let size_key = (font_size * 4.0).round().clamp(16.0, 2000.0) as u16;
        let key = (ch, size_key);
        let entry = self.glyph_cache.entry(key).or_insert_with(|| {
            let (metrics, bitmap) = font.rasterize(ch, f32::from(size_key) * 0.25);
            CachedGlyph { metrics, bitmap }
        });
        Some(entry)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "text rendering primitive takes target surface, position, size, and color"
    )]
    fn draw_text(
        &mut self,
        surface: &mut PremulSurface<'_>,
        text: &str,
        start_x: f32,
        baseline_y: f32,
        font_size: f32,
        color: Color32,
        alpha: u8,
    ) {
        let mut pen_x = start_x;
        for ch in text.chars() {
            let Some(glyph) = self.cached_glyph(ch, font_size) else {
                pen_x += font_size * 0.5;
                continue;
            };
            let metrics = glyph.metrics;
            #[expect(
                clippy::cast_precision_loss,
                reason = "glyph metrics are small pixel offsets that fit cleanly in f32"
            )]
            let gx = (pen_x + metrics.xmin as f32).round();
            #[expect(
                clippy::cast_precision_loss,
                reason = "glyph metrics are small pixel dimensions that fit cleanly in f32"
            )]
            let gy = (baseline_y - metrics.height as f32 - metrics.ymin as f32).round();
            let gw = metrics.width;
            let gh = metrics.height;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "glyph raster coordinates fit cleanly in i32"
            )]
            let base_x = gx as i32;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "glyph raster coordinates fit cleanly in i32"
            )]
            let base_y = gy as i32;

            for row in 0..gh {
                let row_offset = row * gw;
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "glyph height fits in i32"
                )]
                let py = base_y + row as i32;
                for col in 0..gw {
                    let coverage = glyph.bitmap[row_offset + col];
                    if coverage == 0 {
                        continue;
                    }
                    let effective_a =
                        u8::try_from((u16::from(coverage) * u16::from(alpha) + 127) / 255)
                            .unwrap_or(0);
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_possible_wrap,
                        reason = "glyph width fits in i32"
                    )]
                    let px = base_x + col as i32;
                    surface.blend_pixel(px, py, color, effective_a);
                }
            }
            pen_x += metrics.advance_width;
        }
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.25 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "rounded card SDF combines geometry, fill, border, and shadow parameters"
)]
fn draw_shadowed_card(
    surface: &mut PremulSurface<'_>,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    radius: f32,
    fill: Color32,
    fill_alpha: u8,
    border: Color32,
    border_width: f32,
    shadow_spread: f32,
) {
    let cx = left + width * 0.5;
    let cy = top + height * 0.5;
    let half_w = width * 0.5;
    let half_h = height * 0.5;
    let corner_r = radius.min(half_w).min(half_h);
    let shadow_offset_y = shadow_spread * 0.22;

    for py in 0..surface.height {
        #[expect(clippy::cast_precision_loss, reason = "surface coordinates fit in f32")]
        let fy = py as f32 + 0.5;
        for px in 0..surface.width {
            #[expect(clippy::cast_precision_loss, reason = "surface coordinates fit in f32")]
            let fx = px as f32 + 0.5;

            let dist = rounded_box_sdf(fx - cx, fy - cy, half_w, half_h, corner_r);

            // Outer drop shadow outside the card edge.
            if dist > -0.5 {
                let shadow_dist = rounded_box_sdf(
                    fx - cx,
                    fy - (cy + shadow_offset_y),
                    half_w,
                    half_h,
                    corner_r,
                );
                if shadow_dist > 0.0 && shadow_dist < shadow_spread {
                    let falloff = 1.0 - (shadow_dist / shadow_spread);
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "clamped shadow alpha fits in u8"
                    )]
                    let shadow_a = (falloff * falloff * 88.0).clamp(0.0, 255.0) as u8;
                    #[expect(
                        clippy::cast_possible_wrap,
                        reason = "surface pixel coords fit in i32"
                    )]
                    surface.blend_pixel(px as i32, py as i32, Color32::BLACK, shadow_a);
                }
            }

            // Anti-aliased card fill + border ring.
            let card_cov = (0.5 - dist).clamp(0.0, 1.0);
            if card_cov > 0.0 {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "clamped alpha fits in u8"
                )]
                let fill_a = (card_cov * f32::from(fill_alpha)).round().clamp(0.0, 255.0) as u8;
                #[expect(clippy::cast_possible_wrap, reason = "surface pixel coords fit in i32")]
                surface.blend_pixel(px as i32, py as i32, fill, fill_a);

                let inner_cov = (0.5 - (dist + border_width)).clamp(0.0, 1.0);
                let ring_cov = (card_cov - inner_cov).clamp(0.0, 1.0);
                if ring_cov > 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "clamped alpha fits in u8"
                    )]
                    let border_a = (ring_cov * 215.0).round().clamp(0.0, 255.0) as u8;
                    #[expect(
                        clippy::cast_possible_wrap,
                        reason = "surface pixel coords fit in i32"
                    )]
                    surface.blend_pixel(px as i32, py as i32, border, border_a);
                }
            }
        }
    }
}

fn draw_waveform_well(
    surface: &mut PremulSurface<'_>,
    input: &OverlayFrameInput,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    scale: f32,
) {
    let radius = 6.0 * scale;
    surface.fill_rounded_rect(x, y, w, h, radius, StudioTheme::BG, WELL_ALPHA);
    surface.stroke_rounded_rect(x, y, w, h, radius, 1.0 * scale, StudioTheme::BORDER, 180);

    let mid_y = y + h * 0.5;
    surface.draw_line(
        x + 4.0 * scale,
        mid_y,
        x + w - 4.0 * scale,
        mid_y,
        1.0 * scale,
        StudioTheme::BORDER,
        130,
    );

    if input.waveform_bins.is_empty() {
        return;
    }

    let left_px = (x + 3.0 * scale).ceil();
    let right_px = (x + w - 3.0 * scale).floor();
    let span_px = (right_px - left_px).max(1.0);
    let max_half_h = (h * 0.44).max(2.0);
    let window = Duration::from_secs_f32(WAVEFORM_WINDOW_SECS);
    let start_instant = input.now.checked_sub(window).unwrap_or(input.now);

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "bounded waveform pixel width fits in usize"
    )]
    let col_count = (span_px as usize).max(1);
    let mut col_peaks = vec![0.0_f32; col_count];
    let window_secs = WAVEFORM_WINDOW_SECS.max(0.01);

    for bin in &input.waveform_bins {
        if bin.at < start_instant || bin.at > input.now {
            continue;
        }
        let elapsed = bin
            .at
            .saturating_duration_since(start_instant)
            .as_secs_f32();
        let frac = (elapsed / window_secs).clamp(0.0, 1.0);
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "normalized column index fits in col_count"
        )]
        let col =
            ((frac * (col_count.saturating_sub(1)) as f32).round() as usize).min(col_count - 1);
        let shaped = bin.peak.clamp(0.0, 1.0).powf(0.62);
        if shaped > col_peaks[col] {
            col_peaks[col] = shaped;
        }
    }

    let wave_color = if input.speech_active {
        StudioTheme::lift_for_dark_surface(input.accent_color, 0.24)
    } else {
        StudioTheme::lift_for_dark_surface(input.accent_color, 0.08)
    };

    for (index, &peak) in col_peaks.iter().enumerate() {
        let half = (peak * max_half_h).max(if peak > 0.01 { 1.2 * scale } else { 0.0 });
        if half <= 0.1 {
            continue;
        }
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            reason = "column pixel coordinate fits in i32"
        )]
        let px = (left_px + index as f32) as i32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "waveform y bounds fit in i32"
        )]
        let top = (mid_y - half).floor() as i32;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "waveform y bounds fit in i32"
        )]
        let bottom = (mid_y + half).ceil() as i32;
        for py in top..=bottom {
            surface.blend_pixel(px, py, wave_color, 215);
        }
    }

    // Subtle speech-activity indicator bar along the bottom inside the waveform well.
    if let Some(prob) = input.vad_probability
        && prob > 0.15
    {
        let bar_w = (w - 8.0 * scale) * prob.clamp(0.0, 1.0);
        let bar_h = 2.0 * scale;
        surface.fill_rounded_rect(
            x + 4.0 * scale,
            y + h - bar_h - 2.0 * scale,
            bar_w,
            bar_h,
            1.0 * scale,
            StudioTheme::SPEECH,
            200,
        );
    }
}

fn rounded_box_sdf(px: f32, py: f32, half_w: f32, half_h: f32, radius: f32) -> f32 {
    let qx = px.abs() - (half_w - radius);
    let qy = py.abs() - (half_h - radius);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - radius
}

struct PremulSurface<'a> {
    width: u32,
    height: u32,
    bgra: &'a mut [u8],
}

impl PremulSurface<'_> {
    #[expect(
        clippy::cast_sign_loss,
        reason = "checked non-negative pixel coordinates are safe to cast to usize"
    )]
    fn blend_pixel(&mut self, x: i32, y: i32, color: Color32, alpha: u8) {
        if alpha == 0 || x < 0 || y < 0 {
            return;
        }
        let ux = x as u32;
        let uy = y as u32;
        if ux >= self.width || uy >= self.height {
            return;
        }
        let idx = ((uy as usize) * (self.width as usize) + (ux as usize)) * 4;
        let sa = u32::from(alpha);
        let sr = (u32::from(color.r()) * sa + 127) / 255;
        let sg = (u32::from(color.g()) * sa + 127) / 255;
        let sb = (u32::from(color.b()) * sa + 127) / 255;

        let inv_sa = 255 - sa;
        let db = u32::from(self.bgra[idx]);
        let dg = u32::from(self.bgra[idx + 1]);
        let dr = u32::from(self.bgra[idx + 2]);
        let da = u32::from(self.bgra[idx + 3]);

        let out_b = (sb + (db * inv_sa + 127) / 255).min(255);
        let out_g = (sg + (dg * inv_sa + 127) / 255).min(255);
        let out_r = (sr + (dr * inv_sa + 127) / 255).min(255);
        let out_a = (sa + (da * inv_sa + 127) / 255).min(255);

        self.bgra[idx] = u8::try_from(out_b.min(out_a)).unwrap_or(0);
        self.bgra[idx + 1] = u8::try_from(out_g.min(out_a)).unwrap_or(0);
        self.bgra[idx + 2] = u8::try_from(out_r.min(out_a)).unwrap_or(0);
        self.bgra[idx + 3] = u8::try_from(out_a).unwrap_or(255);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "rounded rect primitive takes geometry, radius, color, and alpha"
    )]
    fn fill_rounded_rect(
        &mut self,
        left: f32,
        top: f32,
        width: f32,
        height: f32,
        radius: f32,
        color: Color32,
        alpha: u8,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let cx = left + width * 0.5;
        let cy = top + height * 0.5;
        let hw = width * 0.5;
        let hh = height * 0.5;
        let corner_r = radius.min(hw).min(hh);
        #[expect(clippy::cast_possible_truncation, reason = "rect bounds fit in i32")]
        let x0 = (left.floor() as i32 - 1).max(0);
        #[expect(clippy::cast_possible_truncation, reason = "rect bounds fit in i32")]
        let y0 = (top.floor() as i32 - 1).max(0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "rect bounds fit in i32"
        )]
        let x1 = ((left + width).ceil() as i32 + 1).min(self.width as i32);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "rect bounds fit in i32"
        )]
        let y1 = ((top + height).ceil() as i32 + 1).min(self.height as i32);

        for py in y0..y1 {
            #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
            let fy = py as f32 + 0.5;
            for px in x0..x1 {
                #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
                let fx = px as f32 + 0.5;
                let dist = rounded_box_sdf(fx - cx, fy - cy, hw, hh, corner_r);
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "clamped alpha fits in u8"
                    )]
                    let out_a = (cov * f32::from(alpha)).round().clamp(0.0, 255.0) as u8;
                    self.blend_pixel(px, py, color, out_a);
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "rounded rect stroke takes geometry, radius, thickness, color, and alpha"
    )]
    fn stroke_rounded_rect(
        &mut self,
        left: f32,
        top: f32,
        width: f32,
        height: f32,
        radius: f32,
        thickness: f32,
        color: Color32,
        alpha: u8,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let cx = left + width * 0.5;
        let cy = top + height * 0.5;
        let hw = width * 0.5;
        let hh = height * 0.5;
        let corner_r = radius.min(hw).min(hh);
        #[expect(clippy::cast_possible_truncation, reason = "rect bounds fit in i32")]
        let x0 = (left.floor() as i32 - 1).max(0);
        #[expect(clippy::cast_possible_truncation, reason = "rect bounds fit in i32")]
        let y0 = (top.floor() as i32 - 1).max(0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "rect bounds fit in i32"
        )]
        let x1 = ((left + width).ceil() as i32 + 1).min(self.width as i32);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "rect bounds fit in i32"
        )]
        let y1 = ((top + height).ceil() as i32 + 1).min(self.height as i32);

        for py in y0..y1 {
            #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
            let fy = py as f32 + 0.5;
            for px in x0..x1 {
                #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
                let fx = px as f32 + 0.5;
                let dist = rounded_box_sdf(fx - cx, fy - cy, hw, hh, corner_r);
                let outer = (0.5 - dist).clamp(0.0, 1.0);
                let inner = (0.5 - (dist + thickness)).clamp(0.0, 1.0);
                let ring = (outer - inner).clamp(0.0, 1.0);
                if ring > 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "clamped alpha fits in u8"
                    )]
                    let out_a = (ring * f32::from(alpha)).round().clamp(0.0, 255.0) as u8;
                    self.blend_pixel(px, py, color, out_a);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color32, alpha: u8) {
        #[expect(clippy::cast_possible_truncation, reason = "circle bounds fit in i32")]
        let x0 = ((cx - radius).floor() as i32 - 1).max(0);
        #[expect(clippy::cast_possible_truncation, reason = "circle bounds fit in i32")]
        let y0 = ((cy - radius).floor() as i32 - 1).max(0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "circle bounds fit in i32"
        )]
        let x1 = ((cx + radius).ceil() as i32 + 1).min(self.width as i32);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "circle bounds fit in i32"
        )]
        let y1 = ((cy + radius).ceil() as i32 + 1).min(self.height as i32);

        for py in y0..y1 {
            #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
            let dy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
                let dx = px as f32 + 0.5 - cx;
                let dist = dx.hypot(dy) - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "clamped alpha fits in u8"
                    )]
                    let a = (cov * f32::from(alpha)).round().clamp(0.0, 255.0) as u8;
                    self.blend_pixel(px, py, color, a);
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "line segment primitive takes endpoints, stroke width, color, and alpha"
    )]
    fn draw_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: Color32,
        alpha: u8,
    ) {
        let half_t = (thickness * 0.5).max(0.5);
        #[expect(clippy::cast_possible_truncation, reason = "line bounds fit in i32")]
        let min_x = (x0.min(x1) - half_t - 1.0).floor() as i32;
        #[expect(clippy::cast_possible_truncation, reason = "line bounds fit in i32")]
        let min_y = (y0.min(y1) - half_t - 1.0).floor() as i32;
        #[expect(clippy::cast_possible_truncation, reason = "line bounds fit in i32")]
        let max_x = (x0.max(x1) + half_t + 1.0).ceil() as i32;
        #[expect(clippy::cast_possible_truncation, reason = "line bounds fit in i32")]
        let max_y = (y0.max(y1) + half_t + 1.0).ceil() as i32;

        let dx = x1 - x0;
        let dy = y1 - y0;
        let len_sq = dx * dx + dy * dy;

        for py in min_y..=max_y {
            #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
                let fx = px as f32 + 0.5;
                let t = if len_sq > 0.0001 {
                    (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = x0 + dx * t;
                let cy = y0 + dy * t;
                let dist = (fx - cx).hypot(fy - cy) - half_t;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "clamped alpha fits in u8"
                    )]
                    let a = (cov * f32::from(alpha)).round().clamp(0.0, 255.0) as u8;
                    self.blend_pixel(px, py, color, a);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_popup_controls_have_separate_targets_at_common_scales() {
        let mut renderer = OverlayRenderer::new();
        let mut input = OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "F23".into(),
            accent_color: StudioTheme::ACCENT,
            speech_active: false,
            vad_probability: None,
            waveform_bins: Vec::new(),
            transcript: "Synthetic dictation".into(),
            now: Instant::now(),
            close_hovered: false,
            controls: OverlayState::default(),
        };
        input.controls.dot_ready = true;
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let frame = renderer.render(&input, scale);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded overlay card pixel bounds fit in i32"
            )]
            let card_left = (SHADOW_MARGIN_LOGICAL * scale).round() as i32;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded overlay card pixel bounds fit in i32"
            )]
            let card_right = ((SHADOW_MARGIN_LOGICAL + CARD_LOGICAL_WIDTH) * scale).round() as i32;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded overlay card pixel bounds fit in i32"
            )]
            let card_bottom =
                ((SHADOW_MARGIN_LOGICAL + CARD_LOGICAL_HEIGHT) * scale).round() as i32;

            let mut previous = card_left;
            for hit in frame.buttons {
                assert!(
                    hit.x > previous && hit.width > 0 && hit.height > 0,
                    "button rect {hit:?} overlapped or preceded {previous} at scale {scale}"
                );
                previous = hit.x + hit.width;
                assert!(
                    previous <= card_right,
                    "button right edge {previous} exceeded card right {card_right} at scale {scale}"
                );
                assert!(hit.y > frame.close_rect.y + frame.close_rect.height);
                assert!(
                    hit.y + hit.height <= card_bottom,
                    "button bottom {} exceeded card bottom {card_bottom} at scale {scale}",
                    hit.y + hit.height
                );
                assert!(hit.contains(hit.x + hit.width / 2, hit.y + hit.height / 2));
            }
            // Verify every button label fits inside its button width without clipping.
            let label_size = 11.5 * scale;
            for (label, logical_width) in [
                ("Paste on close", 104.0),
                ("IPA", 44.0),
                ("Send to Dot", 88.0),
                ("Dot on", 88.0),
                ("Arming…", 88.0),
                ("On close", 68.0),
                ("Continuous", 88.0),
            ] {
                let text_w = renderer.measure_text(label, label_size);
                let button_w = logical_width * scale;
                assert!(
                    text_w <= button_w - 4.0 * scale,
                    "label {label:?} width {text_w} clips button width {button_w} at scale {scale}"
                );
            }
        }
        input.phase = OverlayPhase::Finishing;
        assert_eq!(
            renderer.render(&input, 1.0).buttons,
            [PixelRect::default(); 5]
        );
    }

    #[test]
    fn ipa_button_stays_enabled_when_dot_is_unavailable_during_listening() {
        let mut renderer = OverlayRenderer::new();
        let input = OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "F23".into(),
            accent_color: StudioTheme::ACCENT,
            speech_active: false,
            vad_probability: None,
            waveform_bins: Vec::new(),
            transcript: "Check one, two.\n  /tʰʃɛkwəntʰu/".into(),
            now: Instant::now(),
            close_hovered: false,
            controls: OverlayState::default(),
        };
        assert!(!input.controls.dot_ready && !input.controls.dot_armed);
        for scale in [1.0, 2.0] {
            let frame = renderer.render(&input, scale);
            assert!(frame.buttons[0].width > 0 && frame.buttons[0].height > 0);
            assert!(frame.buttons[1].width > 0 && frame.buttons[1].height > 0);
            assert!(frame.buttons[1].x > frame.buttons[0].x + frame.buttons[0].width);
            assert_eq!(frame.buttons[2], PixelRect::default());
            assert_eq!(frame.buttons[3], PixelRect::default());
            assert_eq!(frame.buttons[4], PixelRect::default());
        }
    }

    #[test]
    fn renders_translucent_rounded_card_with_valid_premultiplied_alpha() {
        let mut renderer = OverlayRenderer::new();
        let now = Instant::now();
        let bins: Vec<WaveformBin> = (0..120)
            .map(|i| WaveformBin {
                id: i,
                at: now
                    .checked_sub(Duration::from_millis((120 - i) * 30))
                    .unwrap_or(now),
                peak: 0.55,
            })
            .collect();
        let frame = renderer.render(
            &OverlayFrameInput {
                phase: OverlayPhase::Listening,
                hotkey_label: "F23".to_owned(),
                accent_color: StudioTheme::ACCENT,
                speech_active: true,
                vad_probability: Some(0.92),
                waveform_bins: bins,
                transcript: "Check one, two.\n  /tʰʃɛkwəntʰu/".to_owned(),
                now,
                controls: OverlayState::default(),
                close_hovered: false,
            },
            1.25,
        );

        assert_eq!(
            frame.bgra.len(),
            (frame.width as usize) * (frame.height as usize) * 4
        );
        // Outer corner must remain transparent.
        assert_eq!(frame.bgra[3], 0);
        // Center of card must be translucent dark (not empty, not fully opaque).
        let center_idx = (((frame.height / 2) as usize) * (frame.width as usize)
            + (frame.width / 2) as usize)
            * 4;
        assert!(frame.bgra[center_idx + 3] >= 200);
        // Every pixel must satisfy premultiplied BGRA invariant for UpdateLayeredWindow.
        for px in frame.bgra.as_chunks::<4>().0 {
            assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
        }
        assert!(frame.close_rect.width > 10 && frame.close_rect.height > 10);
        assert!(frame.buttons[0].width > 0 && frame.buttons[1].width > 0);
        assert_eq!(frame.buttons[2].width, 0);
        assert!(frame.buttons[1].x + frame.buttons[1].width < frame.width.cast_signed());
    }
}

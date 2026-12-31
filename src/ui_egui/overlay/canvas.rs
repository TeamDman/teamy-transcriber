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
use crate::ui_egui::waveform::WaveformViewport;
use eframe::egui::Color32;
use fontdue::Font;
use fontdue::FontSettings;
use fontdue::Metrics;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// Logical dimensions of the floating card itself (excluding outer drop-shadow margin).
pub(crate) const CARD_LOGICAL_WIDTH: f32 = 468.0;
pub(crate) const CARD_LOGICAL_HEIGHT: f32 = 214.0;
/// Outer shadow padding on every edge of the layered surface.
pub(crate) const SHADOW_MARGIN_LOGICAL: f32 = 10.0;
/// Total logical dimensions of the layered overlay surface.
pub(crate) const SURFACE_LOGICAL_WIDTH: f32 = CARD_LOGICAL_WIDTH + SHADOW_MARGIN_LOGICAL * 2.0;
pub(crate) const SURFACE_LOGICAL_HEIGHT: f32 = CARD_LOGICAL_HEIGHT + SHADOW_MARGIN_LOGICAL * 2.0;

const WAVEFORM_WINDOW_SECS: f32 = 4.5;
const WAVEFORM_FILL_ALPHA: u8 = 105;
const WAVEFORM_OUTLINE_ALPHA: u8 = 230;
const CARD_CORNER_RADIUS_DP: f32 = 11.0;
const CARD_ALPHA: u8 = 232;
const WELL_ALPHA: u8 = 224;
const MIC_STARTING: &str = "Starting microphone…";
const MIC_STOPPED: &str = "Microphone stopped";
const BUFFER_FULL: &str = "Audio buffer full";
const LISTENING: &str = "Listening";
const APPENDIX_WIDTH_DP: f32 = 94.0;
/// Upper bound on rasterized `(char, size)` glyph bitmaps kept resident in the overlay cache.
const MAX_CACHED_GLYPHS: usize = 4_096;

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
    pub colors: &'static StudioTheme,
    pub accent_color: Color32,
    pub is_live: bool,
    pub speech_active: bool,
    pub vad_probability: Option<f32>,
    pub waveform_bins: Vec<WaveformBin>,
    pub transcript: String,
    pub now: Instant,
    pub close_hovered: bool,
    pub controls: OverlayState,
}

#[cfg(any(windows, test))]
impl OverlayFrameInput {
    /// Called only after a successful layered-window update. The meter's
    /// display clock trails live input. A pre-existing bin from a continuous
    /// session must not count as the first new waveform in this overlay.
    pub(super) fn presented(&self) {
        let Some(clock) = &self.controls.activation else {
            return;
        };
        clock.mark(&clock.visible);
        if !self.is_live
            || clock.waveform.get().is_none()
            || clock.presented_waveform.get().is_some()
        {
            return;
        }
        if let Some(end) =
            WaveformViewport::display_now_for(&self.waveform_bins, None, self.is_live, self.now)
            && let Some(bin) = self.waveform_bins.iter().rev().find(|bin| bin.at <= end)
            && bin.at >= clock.start
            && end.duration_since(bin.at).as_secs_f32() <= WAVEFORM_WINDOW_SECS
        {
            clock.mark(&clock.presented_waveform);
        }
    }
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
    pub appendix_rect: PixelRect,
    pub buttons: [PixelRect; 5],
}

struct CachedGlyph {
    metrics: Metrics,
    bitmap: Vec<u8>,
}

/// Stateful font/glyph and static card-backdrop cache for smooth overlay rendering.
pub(crate) struct OverlayRenderer {
    font: Option<Font>,
    glyph_cache: HashMap<(char, u16), CachedGlyph>,
    card_cache_key: Option<(u32, u32, u32, Color32, Color32)>,
    card_cache_bgra: Vec<u8>,
}

impl std::fmt::Debug for OverlayRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OverlayRenderer")
            .field("has_font", &self.font.is_some())
            .field("cached_glyphs", &self.glyph_cache.len())
            .field("has_cached_card", &self.card_cache_key.is_some())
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
            card_cache_key: None,
            card_cache_bgra: Vec::new(),
        }
    }

    /// Avoid host font discovery on the virtual screenshot path.
    pub(crate) fn synthetic() -> eyre::Result<Self> {
        let fonts = eframe::egui::FontDefinitions::default();
        let bytes = &fonts
            .font_data
            .get("Ubuntu-Light")
            .ok_or_else(|| eyre::eyre!("Missing bundled font"))?
            .font;
        let font = Font::from_bytes(bytes.as_ref(), FontSettings::default())
            .map_err(|e| eyre::eyre!("{e}"))?;
        Ok(Self {
            font: Some(font),
            glyph_cache: HashMap::new(),
            card_cache_key: None,
            card_cache_bgra: Vec::new(),
        })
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

        let accent_highlight = input.accent_color.lerp_to_gamma(input.colors.text, 0.22);
        let border_color = match input.phase {
            OverlayPhase::Finishing => input.colors.warning,
            _ if input.speech_active => accent_highlight,
            _ => input.accent_color,
        };

        let cache_key = (
            width,
            height,
            scale.to_bits(),
            border_color,
            input.colors.panel,
        );
        if self.card_cache_key != Some(cache_key) || self.card_cache_bgra.len() != byte_len {
            self.card_cache_bgra.clear();
            self.card_cache_bgra.resize(byte_len, 0);
            let mut backdrop = PremulSurface {
                width,
                height,
                bgra: &mut self.card_cache_bgra,
            };
            draw_shadowed_card(
                &mut backdrop,
                card_x,
                card_y,
                card_w,
                card_h,
                CARD_CORNER_RADIUS_DP * scale,
                input.colors.panel,
                CARD_ALPHA,
                border_color,
                1.4 * scale,
                margin,
            );
            self.card_cache_key = Some(cache_key);
        }
        let mut bgra = self.card_cache_bgra.clone();

        let mut surface = PremulSurface {
            width,
            height,
            bgra: &mut bgra,
        };

        let pad_x = 12.0 * scale;
        let pad_y = 9.0 * scale;
        let inner_x = card_x + pad_x;
        let inner_w = (card_w - pad_x * 2.0).max(16.0);
        let header_y = card_y + pad_y;
        let header_h = 20.0 * scale;

        let (close_rect, appendix_rect) = self.draw_header(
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
            appendix_rect,
            buttons,
        }
    }

    // Keep the target still when input starts. Allow for the widest possible
    // status in the actual font, plus the dot and the gap before the button.
    fn appendix_left(&mut self, x: f32, scale: f32) -> f32 {
        let widest = [MIC_STARTING, MIC_STOPPED, BUFFER_FULL, LISTENING]
            .into_iter()
            .map(|label| self.measure_text(label, 12.5 * scale))
            .fold(0.0_f32, f32::max);
        x + 28.0 * scale + widest
    }

    fn draw_appendix(
        &mut self,
        surface: &mut PremulSurface<'_>,
        input: &OverlayFrameInput,
        x: f32,
        header_y: f32,
        header_h: f32,
        scale: f32,
    ) -> PixelRect {
        if input.phase == OverlayPhase::Listening && input.controls.appendix_available {
            let width = APPENDIX_WIDTH_DP * scale;
            let label = if input.controls.has_appendix {
                "Edit appendix"
            } else {
                "Add appendix"
            };
            surface.fill_rounded_rect(
                x,
                header_y,
                width,
                header_h,
                5.0 * scale,
                input.colors.panel_alt,
                245,
            );
            let size = 11.5 * scale;
            let offset = (width - self.measure_text(label, size)) * 0.5;
            self.draw_text(
                surface,
                label,
                x + offset,
                header_y + header_h * 0.5 + size * 0.34,
                size,
                input.accent_color.lerp_to_gamma(input.colors.text, 0.22),
                255,
            );
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded overlay hit region in physical pixels"
            )]
            {
                PixelRect {
                    x: x.round() as i32,
                    y: header_y.round() as i32,
                    width: width.round() as i32,
                    height: header_h.round() as i32,
                }
            }
        } else {
            PixelRect::default()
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
        #[cfg(feature = "dot")]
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
            (
                state.text_mode.overlay_label(),
                state.text_mode.includes_ipa(),
                76.0,
            ),
            #[cfg(feature = "dot")]
            (armed, state.dot_armed, 88.0),
            #[cfg(feature = "dot")]
            ("On close", !state.delivery.continuous, 68.0),
            #[cfg(feature = "dot")]
            ("Continuous", state.delivery.continuous, 88.0),
        ]
        .into_iter()
        .enumerate()
        {
            let enabled = input.phase == OverlayPhase::Listening && (i <= 1 || dot_available);
            let w = width * scale;
            let fill = if !enabled {
                input.colors.panel_alt
            } else if selected {
                if i == 2 {
                    input.colors.warning
                } else {
                    accent_highlight
                }
            } else {
                input.colors.panel_alt
            };
            surface.fill_rounded_rect(
                x,
                y,
                w,
                h,
                5.0 * scale,
                fill,
                if selected { 255 } else { 230 },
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
                    input.colors.muted
                } else if selected {
                    input.colors.contrast_ink(fill)
                } else {
                    input.colors.text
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
    ) -> (PixelRect, PixelRect) {
        let cy = y + height * 0.5;
        let appendix_x = self.appendix_left(x, scale);
        let appendix_rect = self.draw_appendix(surface, input, appendix_x, y, height, scale);
        let (dot_color, status_label) = overlay_status(input);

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
                input.colors.panel_alt,
                220,
            );
        }
        let cross_pad = 5.2 * scale;
        let cross_color = if input.close_hovered {
            input.colors.text
        } else {
            input.colors.muted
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
            let mut hint = format!("{} to finish", input.hotkey_label);
            let hint_size = 11.0 * scale;
            let occupied = if input.controls.appendix_available {
                appendix_x + APPENDIX_WIDTH_DP * scale
            } else {
                text_x + self.measure_text(status_label, font_size)
            };
            let available = close_x - occupied - 16.0 * scale;
            if self.measure_text(&hint, hint_size) > available {
                hint = "Hotkey to finish".into();
            }
            let hint_w = self.measure_text(&hint, hint_size);
            if hint_w <= available {
                self.draw_text(
                    surface,
                    &hint,
                    close_x - 8.0 * scale - hint_w,
                    cy + hint_size * 0.34,
                    hint_size,
                    input.colors.muted,
                    255,
                );
            }
        }

        #[expect(
            clippy::cast_possible_truncation,
            reason = "overlay coordinates are bounded well within i32"
        )]
        let close_rect = PixelRect {
            x: close_x.floor() as i32,
            y: close_y.floor() as i32,
            width: close_size.ceil() as i32,
            height: close_size.ceil() as i32,
        };
        (close_rect, appendix_rect)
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
                OverlayPhase::Listening
                    if !input.is_live
                        && input
                            .controls
                            .activation
                            .as_ref()
                            .is_some_and(|clock| clock.stopped()) =>
                {
                    "Check capture in Studio."
                }
                OverlayPhase::Listening if !input.is_live => "Waiting for audio…",
                OverlayPhase::Listening | OverlayPhase::Hidden => "Speak now...",
            };
            let size = 13.0 * scale;
            self.draw_text(
                surface,
                placeholder,
                x,
                y + size + 2.0 * scale,
                size,
                input.colors.muted,
                255,
            );
            return;
        }

        let words_size = 13.5 * scale;
        let ipa_size = 11.5 * scale;
        let mut visual_lines: Vec<(String, f32, Color32, f32)> = Vec::new();
        let mut lines = input.transcript.lines().peekable();
        while let Some(raw_line) = lines.next() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let is_ipa = raw_line.starts_with("  /") && trimmed.ends_with('/');
            let (font_size, color, line_step) =
                if input.controls.has_appendix && lines.peek().is_none() {
                    (12.0 * scale, input.colors.accent, 16.0 * scale)
                } else if is_ipa {
                    (ipa_size, input.colors.muted, ipa_size * 1.28)
                } else {
                    (words_size, input.colors.text, words_size * 1.32)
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
        if !self.glyph_cache.contains_key(&key) && self.glyph_cache.len() >= MAX_CACHED_GLYPHS {
            self.glyph_cache.clear();
        }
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
    let fill = fill.to_opaque().gamma_multiply_u8(fill_alpha);
    let stroke = fill.blend(border.to_opaque().gamma_multiply_u8(215));
    let shadow = Color32::from_black_alpha(88);

    // The card is the first layer on a clear DIB. Use one signed distance
    // for the stroke and its shadow. An offset shadow with its interior cut
    // out leaves a transparent strip below the card and clips the far edge.
    for (py, row) in surface
        .bgra
        .chunks_exact_mut(surface.width as usize * 4)
        .enumerate()
    {
        #[expect(clippy::cast_precision_loss, reason = "surface coordinates fit in f32")]
        let fy = py as f32 + 0.5;
        for (px, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "surface coordinates fit in f32")]
            let fx = px as f32 + 0.5;
            let dist = rounded_box_sdf(fx - cx, fy - cy, half_w, half_h, corner_r);
            let color = if dist <= -border_width - 0.5 {
                fill
            } else {
                // Interpolate premultiplied colors once at each boundary. In
                // particular, half-covered pixels must not expose a light fill
                // outside the accent stroke at fractional DPI.
                let inner = (0.5 - dist - border_width).clamp(0.0, 1.0);
                let card = stroke.lerp_to_gamma(fill, inner);
                if dist <= -0.5 {
                    card
                } else {
                    let falloff = 1.0 - (dist / shadow_spread).clamp(0.0, 1.0);
                    shadow
                        .gamma_multiply(falloff * falloff)
                        .lerp_to_gamma(card, (0.5 - dist).max(0.0))
                }
            };
            *pixel = [color.b(), color.g(), color.r(), color.a()];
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
    surface.fill_rounded_rect(x, y, w, h, radius, input.colors.bg, WELL_ALPHA);

    let mid_y = y + h * 0.5;
    surface.draw_line(
        x + 4.0 * scale,
        mid_y,
        x + w - 4.0 * scale,
        mid_y,
        1.0 * scale,
        input.colors.border,
        130,
    );

    let clip_left = x + 3.0 * scale;
    let clip_right = x + w - 3.0 * scale;
    let clip_top = y + 2.0 * scale;
    let clip_bottom = y + h - 2.0 * scale;
    let span_px = (clip_right - clip_left).max(1.0);
    let max_half_h = (h * 0.42).max(2.0);

    if let Some(viewport) = WaveformViewport::from_clock(
        clip_left,
        span_px,
        WAVEFORM_WINDOW_SECS,
        &input.waveform_bins,
        None,
        input.is_live,
        input.now,
    ) {
        let runs = viewport.envelope_runs(&input.waveform_bins, 40.0 * scale);
        let wave_color = if input.speech_active {
            input.accent_color.lerp_to_gamma(input.colors.text, 0.24)
        } else {
            input.accent_color.lerp_to_gamma(input.colors.text, 0.08)
        };
        let stroke_width = 1.25 * scale;
        let mut shaped_run: Vec<(f32, f32)> = Vec::new();
        for run in runs {
            shaped_run.clear();
            shaped_run.extend(run.into_iter().map(|point| {
                let shaped = point.peak.clamp(0.0, 1.0).powf(0.62);
                let amp = (shaped * max_half_h).clamp(0.0, max_half_h);
                (point.x, amp)
            }));
            surface.draw_waveform_envelope(
                &shaped_run,
                mid_y,
                clip_left,
                clip_top,
                clip_right,
                clip_bottom,
                stroke_width,
                wave_color,
                WAVEFORM_FILL_ALPHA,
                WAVEFORM_OUTLINE_ALPHA,
            );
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
            input.colors.speech,
            200,
        );
    }

    surface.stroke_rounded_rect(x, y, w, h, radius, 1.0 * scale, input.colors.border, 180);
}

fn point_to_segment_dist_sq(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq > 0.0001 {
        (((px - x0) * dx + (py - y0) * dy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = x0 + dx * t;
    let cy = y0 + dy * t;
    let ex = px - cx;
    let ey = py - cy;
    ex * ex + ey * ey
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

    /// Rasterize a continuous, strictly symmetric waveform envelope `(x, amp)`
    /// with 4x horizontal subpixel × exact vertical fill coverage and single-pass
    /// anti-aliased top/bottom contour outlines (zero vertex double-blending).
    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "waveform envelope rasterizer combines clip bounds, geometry, stroke, and dual alphas"
    )]
    fn draw_waveform_envelope(
        &mut self,
        run: &[(f32, f32)],
        mid_y: f32,
        clip_left: f32,
        clip_top: f32,
        clip_right: f32,
        clip_bottom: f32,
        stroke_width: f32,
        color: Color32,
        fill_alpha: u8,
        outline_alpha: u8,
    ) {
        const SUBPIXEL_OFFSETS: [f32; 4] = [0.125, 0.375, 0.625, 0.875];

        if run.is_empty() || clip_right <= clip_left || clip_bottom <= clip_top {
            return;
        }
        let surf_w = self.width.cast_signed();
        let surf_h = self.height.cast_signed();

        if run.len() == 1 {
            let (x0, amp0) = run[0];
            let half_t = (stroke_width * 0.6).max(0.6);
            let reach = half_t + 0.5;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded surface pixel coordinates fit in i32"
            )]
            let col_start = ((x0 - reach).max(clip_left).floor() as i32).max(0);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded surface pixel coordinates fit in i32"
            )]
            let col_end = ((x0 + reach).min(clip_right).ceil() as i32).min(surf_w);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded surface pixel coordinates fit in i32"
            )]
            let row_start = ((mid_y - amp0 - reach).max(clip_top).floor() as i32).max(0);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded surface pixel coordinates fit in i32"
            )]
            let row_end = ((mid_y + amp0 + reach).min(clip_bottom).ceil() as i32).min(surf_h);
            for py in row_start..row_end {
                #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
                let row_f = py as f32;
                let clip_cov_y =
                    ((row_f + 1.0).min(clip_bottom) - row_f.max(clip_top)).clamp(0.0, 1.0);
                if clip_cov_y <= 0.0 {
                    continue;
                }
                let fy = row_f + 0.5;
                for px in col_start..col_end {
                    #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
                    let col_f = px as f32;
                    let clip_cov_x =
                        ((col_f + 1.0).min(clip_right) - col_f.max(clip_left)).clamp(0.0, 1.0);
                    if clip_cov_x <= 0.0 {
                        continue;
                    }
                    let fx = col_f + 0.5;
                    let dist = point_to_segment_dist_sq(fx, fy, x0, mid_y - amp0, x0, mid_y + amp0)
                        .sqrt()
                        - half_t;
                    let cov = (0.5 - dist).clamp(0.0, 1.0) * clip_cov_x * clip_cov_y;
                    if cov > 0.0 {
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "clamped alpha fits in u8"
                        )]
                        let out_a =
                            (cov * f32::from(outline_alpha)).round().clamp(0.0, 255.0) as u8;
                        self.blend_pixel(px, py, color, out_a);
                    }
                }
            }
            return;
        }

        let half_stroke = (stroke_width * 0.5).max(0.5);
        let stroke_reach = half_stroke + 0.5;
        let run_first_x = run[0].0;
        let run_last_x = run[run.len() - 1].0;
        let px_min_f = (run_first_x - stroke_reach).max(clip_left);
        let px_max_f = (run_last_x + stroke_reach).min(clip_right);
        if px_max_f <= px_min_f {
            return;
        }

        #[expect(
            clippy::cast_possible_truncation,
            reason = "bounded surface pixel coordinates fit in i32"
        )]
        let col_start = (px_min_f.floor() as i32).max(0);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "bounded surface pixel coordinates fit in i32"
        )]
        let col_end = (px_max_f.ceil() as i32).min(surf_w);

        let seg_count = run.len() - 1;
        let mut active_start = 0_usize;
        let mut active_end = 0_usize;
        let mut fill_cursor = 0_usize;
        let fill_alpha_f = f32::from(fill_alpha) / 255.0;
        let outline_alpha_f = f32::from(outline_alpha) / 255.0;

        for px in col_start..col_end {
            #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
            let col_f = px as f32;
            let clip_cov_x = ((col_f + 1.0).min(clip_right) - col_f.max(clip_left)).clamp(0.0, 1.0);
            if clip_cov_x <= 0.0 {
                continue;
            }
            let fx = col_f + 0.5;

            while active_start < seg_count && run[active_start + 1].0 + stroke_reach < fx {
                active_start += 1;
            }
            if active_end < active_start {
                active_end = active_start;
            }
            while active_end < seg_count && run[active_end].0 - stroke_reach <= fx {
                active_end += 1;
            }

            let mut sub_amps = [None; 4];
            let mut max_amp = 0.0_f32;
            let mut any_fill = false;
            for (slot, offset) in sub_amps.iter_mut().zip(SUBPIXEL_OFFSETS) {
                let sx = col_f + offset;
                if sx < clip_left || sx > clip_right || sx < run_first_x || sx > run_last_x {
                    continue;
                }
                while fill_cursor + 1 < seg_count && run[fill_cursor + 1].0 < sx {
                    fill_cursor += 1;
                }
                let (x0, a0) = run[fill_cursor];
                let (x1, a1) = run[fill_cursor + 1];
                let t = if x1 > x0 {
                    ((sx - x0) / (x1 - x0)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let amp = a0 + (a1 - a0) * t;
                max_amp = max_amp.max(amp);
                any_fill = true;
                *slot = Some(amp);
            }
            for seg in active_start..active_end {
                max_amp = max_amp.max(run[seg].1).max(run[seg + 1].1);
            }
            if !any_fill && active_start >= active_end {
                continue;
            }

            let vertical_reach = max_amp + stroke_reach + 0.5;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded surface pixel coordinates fit in i32"
            )]
            let row_start = ((mid_y - vertical_reach).max(clip_top).floor() as i32).max(0);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded surface pixel coordinates fit in i32"
            )]
            let row_end = ((mid_y + vertical_reach).min(clip_bottom).ceil() as i32).min(surf_h);

            for py in row_start..row_end {
                #[expect(clippy::cast_precision_loss, reason = "surface coord fits in f32")]
                let row_f = py as f32;
                let clip_cov_y =
                    ((row_f + 1.0).min(clip_bottom) - row_f.max(clip_top)).clamp(0.0, 1.0);
                if clip_cov_y <= 0.0 {
                    continue;
                }
                let fy = row_f + 0.5;
                let fy_abs = (fy - mid_y).abs();

                let mut fill_cov = 0.0_f32;
                if any_fill {
                    for amp in sub_amps.into_iter().flatten() {
                        if amp > 0.0 {
                            let top = (mid_y - amp).max(clip_top);
                            let bottom = (mid_y + amp).min(clip_bottom);
                            fill_cov +=
                                ((row_f + 1.0).min(bottom) - row_f.max(top)).clamp(0.0, 1.0);
                        }
                    }
                    fill_cov *= 0.25;
                }

                let mut outline_cov = 0.0_f32;
                if active_start < active_end {
                    let mut min_dist_sq = f32::INFINITY;
                    for seg in active_start..active_end {
                        let (x0, a0) = run[seg];
                        let (x1, a1) = run[seg + 1];
                        // Because the envelope is symmetric about `mid_y` with `amp >= 0`,
                        // mirroring `fy` to `|fy - mid_y|` yields the exact minimum distance
                        // to both top and bottom contours in one pass.
                        let dist_sq = point_to_segment_dist_sq(fx, fy_abs, x0, a0, x1, a1);
                        min_dist_sq = min_dist_sq.min(dist_sq);
                    }
                    let dist = min_dist_sq.sqrt() - half_stroke;
                    outline_cov = (0.5 - dist).clamp(0.0, 1.0) * clip_cov_x * clip_cov_y;
                }

                let a_fill = fill_cov * fill_alpha_f;
                let a_out = outline_cov * outline_alpha_f;
                let a_combined = a_out + a_fill * (1.0 - a_out);
                if a_combined > 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "clamped alpha fits in u8"
                    )]
                    let out_a = (a_combined * 255.0).round().clamp(0.0, 255.0) as u8;
                    self.blend_pixel(px, py, color, out_a);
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

fn overlay_status(input: &OverlayFrameInput) -> (Color32, &'static str) {
    let accent_label = input.accent_color.lerp_to_gamma(input.colors.text, 0.26);
    match input.phase {
        OverlayPhase::Finishing => (input.colors.warning, "Finishing transcription..."),
        OverlayPhase::Listening if !input.is_live => (
            input.colors.warning,
            match input.controls.activation.as_deref() {
                Some(clock) if clock.pressure.load(Ordering::Acquire) => BUFFER_FULL,
                Some(clock) if clock.stopped() => MIC_STOPPED,
                _ => MIC_STARTING,
            },
        ),
        OverlayPhase::Listening | OverlayPhase::Hidden => {
            if input.speech_active {
                (accent_label, LISTENING)
            } else {
                (
                    input.accent_color.lerp_to_gamma(input.colors.text, 0.14),
                    LISTENING,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_microphone::telemetry::WAVEFORM_BIN_DURATION;
    use crate::transcript::TranscriptTextMode;
    use std::time::Duration;

    #[test]
    fn overlay_activation_shows_distinct_waiting_live_and_stopped_frames() {
        let mut renderer = OverlayRenderer::synthetic().unwrap();
        for (colors, scale) in [(&StudioTheme::LIGHT, 1.0), (&StudioTheme::DARK, 1.5)] {
            let clock = std::sync::Arc::new(crate::live_microphone::Activation::new());
            let mut input = OverlayFrameInput {
                colors,
                accent_color: colors.accent,
                hotkey_label: "F23".into(),
                phase: OverlayPhase::Listening,
                is_live: clock.listening(),
                speech_active: false,
                vad_probability: None,
                waveform_bins: Vec::new(),
                transcript: String::new(),
                now: Instant::now(),
                close_hovered: false,
                controls: OverlayState {
                    activation: Some(std::sync::Arc::clone(&clock)),
                    ..Default::default()
                },
            };
            assert!(!input.is_live);
            assert_eq!(overlay_status(&input).1, "Starting microphone…");
            let waiting = renderer.render(&input, scale);
            assert!(clock.visible.get().is_none());
            input.presented();
            assert!(clock.visible.get().is_some());
            assert!(clock.presented_waveform.get().is_none());
            clock.mark(&clock.first_packet);
            input.is_live = clock.listening();
            assert!(input.is_live);
            assert_eq!(overlay_status(&input).1, "Listening");
            let live = renderer.render(&input, scale);
            clock.mark(&clock.waveform);
            let at = clock.start + WAVEFORM_BIN_DURATION;
            input.waveform_bins = vec![
                WaveformBin {
                    id: 0,
                    at: clock.start.checked_sub(WAVEFORM_BIN_DURATION).unwrap(),
                    peak: 0.25,
                },
                WaveformBin {
                    id: 1,
                    at,
                    peak: 0.75,
                },
            ];
            input.now = (at + WaveformViewport::DISPLAY_LAG)
                .checked_sub(Duration::from_millis(1))
                .unwrap();
            input.presented();
            assert!(clock.presented_waveform.get().is_none());
            input.now += Duration::from_millis(1);
            input.presented();
            assert!(clock.presented_waveform.get().is_some());
            input.waveform_bins.clear();
            clock.ended.store(true, Ordering::Release);
            input.is_live = clock.listening();
            assert!(!input.is_live);
            assert_eq!(overlay_status(&input).1, "Microphone stopped");
            let stopped = renderer.render(&input, scale);
            clock.pressure.store(true, Ordering::Release);
            assert_eq!(overlay_status(&input).1, "Audio buffer full");
            assert_ne!(waiting.bgra, live.bgra);
            assert_ne!(live.bgra, stopped.bgra);
            assert_ne!(waiting.bgra, stopped.bgra);
            assert_eq!(
                (waiting.width, waiting.height),
                (stopped.width, stopped.height)
            );
        }
    }

    #[test]
    fn connected_popup_controls_have_separate_targets_at_common_scales() {
        let mut renderer = OverlayRenderer::new();
        let mut input = OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "F23".into(),
            colors: &StudioTheme::DARK,
            accent_color: StudioTheme::DARK.accent,
            is_live: true,
            speech_active: false,
            vad_probability: None,
            waveform_bins: Vec::new(),
            transcript: "Synthetic dictation".into(),
            now: Instant::now(),
            close_hovered: false,
            controls: OverlayState::default(),
        };
        input.controls.dot_ready = true;
        for text_mode in TranscriptTextMode::ALL {
            input.controls.text_mode = text_mode;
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
                let card_right =
                    ((SHADOW_MARGIN_LOGICAL + CARD_LOGICAL_WIDTH) * scale).round() as i32;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "bounded overlay card pixel bounds fit in i32"
                )]
                let card_bottom =
                    ((SHADOW_MARGIN_LOGICAL + CARD_LOGICAL_HEIGHT) * scale).round() as i32;

                let mut previous = card_left;
                let count = if cfg!(feature = "dot") { 5 } else { 2 };
                assert!(
                    frame.buttons[count..]
                        .iter()
                        .all(|rect| *rect == PixelRect::default())
                );
                for &hit in &frame.buttons[..count] {
                    assert!(
                        hit.x > previous && hit.width > 0 && hit.height > 0,
                        "button rect {hit:?} overlapped or preceded {previous} at scale {scale} mode {text_mode:?}"
                    );
                    previous = hit.x + hit.width;
                    assert!(
                        previous <= card_right,
                        "button right edge {previous} exceeded card right {card_right} at scale {scale} mode {text_mode:?}"
                    );
                    assert!(hit.y > frame.close_rect.y + frame.close_rect.height);
                    assert!(
                        hit.y + hit.height <= card_bottom,
                        "button bottom {} exceeded card bottom {card_bottom} at scale {scale} mode {text_mode:?}",
                        hit.y + hit.height
                    );
                    assert!(hit.contains(hit.x + hit.width / 2, hit.y + hit.height / 2));
                }
                // Verify every button label fits inside its button width without clipping.
                let label_size = 11.5 * scale;
                for (label, logical_width) in [
                    ("Paste on close", 104.0),
                    ("Words", 76.0),
                    ("Words+IPA", 76.0),
                    ("IPA only", 76.0),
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
        }
        input.phase = OverlayPhase::Finishing;
        assert_eq!(
            renderer.render(&input, 1.0).buttons,
            [PixelRect::default(); 5]
        );
    }

    #[test]
    fn appendix_target_is_distinct_from_cancel_and_delivery_and_only_active_while_listening() {
        let mut renderer = OverlayRenderer::synthetic().unwrap();
        let mut input = OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "Ctrl+Shift+Alt+F23".into(),
            colors: &StudioTheme::DARK,
            accent_color: StudioTheme::DARK.accent,
            is_live: true,
            speech_active: false,
            vad_probability: None,
            waveform_bins: Vec::new(),
            transcript: "Test".into(),
            now: Instant::now(),
            close_hovered: false,
            controls: OverlayState {
                appendix_available: true,
                ..Default::default()
            },
        };
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let frame = renderer.render(&input, scale);
            let hit = frame.appendix_rect;
            assert!(hit.width > 0 && hit.height > 0);
            assert!(hit.x + hit.width < frame.close_rect.x);
            assert!(hit.y + hit.height < frame.buttons[0].y);
            assert_eq!(frame.buttons[2], PixelRect::default());
            let edge = f32::from(i16::try_from(hit.x).unwrap());
            for label in [MIC_STARTING, MIC_STOPPED, BUFFER_FULL, LISTENING] {
                let end = (SHADOW_MARGIN_LOGICAL + 12.0 + 16.0) * scale
                    + renderer.measure_text(label, 12.5 * scale);
                assert!(end + 8.0 * scale <= edge, "overlap for {label} at {scale}");
            }
            input.is_live = false;
            assert_eq!(renderer.render(&input, scale).appendix_rect, hit);
            input.is_live = true;
        }
        input.phase = OverlayPhase::Finishing;
        assert_eq!(
            renderer.render(&input, 1.0).appendix_rect,
            PixelRect::default()
        );
        input.phase = OverlayPhase::Listening;
        input.controls.appendix_available = false;
        assert_eq!(
            renderer.render(&input, 1.0).appendix_rect,
            PixelRect::default()
        );
    }

    #[test]
    fn ipa_button_stays_enabled_when_dot_is_unavailable_during_listening() {
        let mut renderer = OverlayRenderer::new();
        let input = OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "F23".into(),
            colors: &StudioTheme::DARK,
            accent_color: StudioTheme::DARK.accent,
            is_live: true,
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
                colors: &StudioTheme::DARK,
                accent_color: StudioTheme::DARK.accent,
                is_live: true,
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

    /// Measure the waveform ink energy and horizontal centroid of the difference
    /// between a populated waveform frame and a baseline empty-waveform frame.
    fn waveform_ink_centroid_and_mass(
        frame: &OverlayFrameOutput,
        baseline: &OverlayFrameOutput,
        scale: f32,
    ) -> (f64, f64) {
        let margin = SHADOW_MARGIN_LOGICAL * scale;
        let pad_x = 12.0 * scale;
        let pad_y = 9.0 * scale;
        let header_h = 20.0 * scale;
        let wave_x = margin + pad_x;
        let wave_y = margin + pad_y + header_h + 6.0 * scale;
        let wave_w = (CARD_LOGICAL_WIDTH * scale - pad_x * 2.0).max(16.0);
        let wave_h = 44.0 * scale;

        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bounded waveform well pixel region fits in u32"
        )]
        let x0 = (wave_x + 3.0 * scale).ceil() as u32;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bounded waveform well pixel region fits in u32"
        )]
        let x1 = (wave_x + wave_w - 3.0 * scale).floor() as u32;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bounded waveform well pixel region fits in u32"
        )]
        let y0 = (wave_y + 2.0 * scale).ceil() as u32;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "bounded waveform well pixel region fits in u32"
        )]
        let y1 = (wave_y + wave_h - 2.0 * scale).floor() as u32;

        let width = frame.width as usize;
        let mut weighted_x = 0.0_f64;
        let mut total_mass = 0.0_f64;
        for py in y0..y1 {
            for px in x0..x1 {
                let idx = (py as usize * width + px as usize) * 4;
                let diff = (0..4)
                    .map(|c| {
                        (f64::from(frame.bgra[idx + c]) - f64::from(baseline.bgra[idx + c])).abs()
                    })
                    .sum::<f64>();
                if diff > 0.0 {
                    weighted_x += (f64::from(px) + 0.5) * diff;
                    total_mass += diff;
                }
            }
        }
        (weighted_x / total_mass.max(1.0), total_mass)
    }

    #[test]
    fn waveform_pixels_translate_smoothly_across_16ms_frames_without_column_jitter() {
        let mut renderer = OverlayRenderer::synthetic().unwrap();
        let base = Instant::now();
        // Isolated speech burst surrounded by silence in the middle of the 4.5 s well,
        // so its entire pixel mass stays cleanly inside the clip region across all frames.
        let bins: Vec<WaveformBin> = (0..180_u64)
            .map(|id| {
                let peak = if (78..=86).contains(&id) { 0.88 } else { 0.0 };
                WaveformBin {
                    id,
                    at: base + WAVEFORM_BIN_DURATION.saturating_mul(u32::try_from(id).unwrap()),
                    peak,
                }
            })
            .collect();

        for scale in [1.0, 1.5] {
            let empty_input = OverlayFrameInput {
                phase: OverlayPhase::Listening,
                hotkey_label: "F23".into(),
                colors: &StudioTheme::DARK,
                accent_color: StudioTheme::DARK.accent,
                is_live: true,
                speech_active: true,
                vad_probability: None,
                waveform_bins: Vec::new(),
                transcript: String::new(),
                now: base + Duration::from_millis(2_400),
                close_hovered: false,
                controls: OverlayState::default(),
            };
            let baseline = renderer.render(&empty_input, scale);

            let span_px = (CARD_LOGICAL_WIDTH * scale - 24.0 * scale - 6.0 * scale).max(1.0);
            let expected_dx = 0.016 * f64::from(span_px / WAVEFORM_WINDOW_SECS);

            let mut prev_centroid: Option<f64> = None;
            let mut min_mass = f64::INFINITY;
            let mut max_mass = 0.0_f64;

            for frame_idx in 0..10_u64 {
                let input = OverlayFrameInput {
                    phase: OverlayPhase::Listening,
                    hotkey_label: "F23".into(),
                    colors: &StudioTheme::DARK,
                    accent_color: StudioTheme::DARK.accent,
                    is_live: true,
                    speech_active: true,
                    vad_probability: None,
                    waveform_bins: bins.clone(),
                    transcript: String::new(),
                    now: base + Duration::from_millis(2_400 + frame_idx * 16),
                    close_hovered: false,
                    controls: OverlayState::default(),
                };
                let frame = renderer.render(&input, scale);
                let (centroid, mass) = waveform_ink_centroid_and_mass(&frame, &baseline, scale);
                assert!(mass > 500.0, "expected visible rendered waveform ink");
                min_mass = min_mass.min(mass);
                max_mass = max_mass.max(mass);
                if let Some(prev) = prev_centroid {
                    let dx = prev - centroid;
                    assert!(
                        (dx - expected_dx).abs() < 0.20,
                        "scale {scale} frame {frame_idx}: expected smooth shift {expected_dx:.3} px, got {dx:.3} px"
                    );
                }
                prev_centroid = Some(centroid);
            }

            // Total rendered waveform ink must stay steady (no bin re-bucketing flicker).
            let mass_spread = (max_mass - min_mass) / max_mass.max(1.0);
            assert!(
                mass_spread < 0.03,
                "scale {scale}: waveform ink shimmered by {:.1}% across frames",
                mass_spread * 100.0
            );
        }
    }

    #[test]
    fn waveform_applies_display_lag_and_freezes_when_not_live() {
        let mut renderer = OverlayRenderer::synthetic().unwrap();
        let base = Instant::now();
        let bins: Vec<WaveformBin> = (0..100_u64)
            .map(|id| WaveformBin {
                id,
                at: base + WAVEFORM_BIN_DURATION.saturating_mul(u32::try_from(id).unwrap()),
                peak: 0.75,
            })
            .collect();

        let last_bin_at = bins.last().unwrap().at;
        let mut input = OverlayFrameInput {
            phase: OverlayPhase::Listening,
            hotkey_label: "F23".into(),
            colors: &StudioTheme::DARK,
            accent_color: StudioTheme::DARK.accent,
            is_live: false,
            speech_active: false,
            vad_probability: None,
            waveform_bins: bins,
            transcript: String::new(),
            now: base + Duration::from_secs(2),
            close_hovered: false,
            controls: OverlayState::default(),
        };
        // Advancing the clock while idle must leave the whole frame frozen.
        let idle = renderer.render(&input, 1.0);
        input.now = base + Duration::from_secs(5);
        assert_eq!(idle.bgra, renderer.render(&input, 1.0).bgra);

        // The live waveform at last_bin_at + DISPLAY_LAG matches the frozen
        // waveform. Only the status, indicator and placeholder may differ.
        input.is_live = true;
        input.now = last_bin_at + WaveformViewport::DISPLAY_LAG;
        let live = renderer.render(&input, 1.0);
        input.waveform_bins.clear();
        let live_empty = renderer.render(&input, 1.0);
        input.is_live = false;
        let idle_empty = renderer.render(&input, 1.0);
        assert_ne!(
            idle_empty.bgra, live_empty.bgra,
            "missing status transition"
        );
        assert_ne!(idle.bgra, idle_empty.bgra, "waveform absent");
        assert_eq!(idle.bgra.len(), live.bgra.len());
        for (i, (&a, &b)) in idle.bgra.iter().zip(&live.bgra).enumerate() {
            if idle_empty.bgra[i] == live_empty.bgra[i] {
                assert_eq!(a, b, "waveform difference at byte {i}");
            } else {
                assert_eq!(a, idle_empty.bgra[i], "idle status changed at byte {i}");
                assert_eq!(b, live_empty.bgra[i], "live status changed at byte {i}");
            }
        }
    }

    #[test]
    fn cached_card_backdrop_matches_fresh_renderer_across_state_and_scale_changes() {
        let mut cached = OverlayRenderer::synthetic().unwrap();
        let now = Instant::now();
        for (phase, speech_active, scale) in [
            (OverlayPhase::Listening, false, 1.0),
            (OverlayPhase::Listening, true, 1.0),
            (OverlayPhase::Listening, true, 1.5),
            (OverlayPhase::Finishing, false, 1.5),
            (OverlayPhase::Listening, false, 2.0),
        ] {
            let mut input = OverlayFrameInput {
                phase,
                hotkey_label: "F23".into(),
                colors: &StudioTheme::DARK,
                accent_color: StudioTheme::DARK.accent,
                is_live: true,
                speech_active,
                vad_probability: None,
                waveform_bins: Vec::new(),
                transcript: "Cache equivalence check".into(),
                now,
                close_hovered: false,
                controls: OverlayState::default(),
            };
            let mut fresh = OverlayRenderer::synthetic().unwrap();
            let dark = cached.render(&input, scale);
            // Keep the same border color to exercise backdrop invalidation.
            input.colors = &StudioTheme::LIGHT;
            let light = cached.render(&input, scale);
            assert_ne!(dark.bgra, light.bgra);
            assert_eq!(
                light.bgra,
                fresh.render(&input, scale).bgra,
                "cached backdrop reused a different palette"
            );
            input.colors = &StudioTheme::DARK;
            assert_eq!(
                cached.render(&input, scale).bgra,
                fresh.render(&input, scale).bgra,
                "cached backdrop diverged at phase={phase:?} speech={speech_active} scale={scale}"
            );
        }
    }

    #[test]
    fn glyph_cache_stays_bounded_under_high_cardinality_text() {
        let mut renderer = OverlayRenderer::synthetic().unwrap();
        for size_step in 0..90_u16 {
            let font_size = 8.0 + f32::from(size_step) * 0.25;
            for code in 0x0021_u32..0x007E_u32 {
                if let Some(ch) = char::from_u32(code) {
                    let _ = renderer.cached_glyph(ch, font_size);
                }
            }
        }
        assert!(
            renderer.glyph_cache.len() <= MAX_CACHED_GLYPHS,
            "glyph cache grew to {} beyond cap {MAX_CACHED_GLYPHS}",
            renderer.glyph_cache.len()
        );
    }
}

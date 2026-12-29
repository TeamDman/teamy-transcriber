//! Non-blocking PNG frame capture via `eframe`'s `ViewportCommand::Screenshot`.
//!
//! Uses `egui`'s rendered framebuffer readback rather than Win32 `PrintWindow` so captures stay
//! crisp even when Windows is locked or OpenGL surfaces are occluded.

use crate::daemon::StudioCaptureRegion;
use crate::daemon::StudioWindowReply;
use eframe::egui::ColorImage;
use eframe::egui::Context;
use eframe::egui::Event;
use eframe::egui::RawInput;
use eframe::egui::UserData;
use eframe::egui::ViewportCommand;
use eyre::Result;
use image::ExtendedColorType;
use image::ImageEncoder;
use image::codecs::png::PngEncoder;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::runtime::Handle;
use tokio::sync::oneshot;

/// Correlates each requested `ViewportCommand::Screenshot` with the caller awaiting its PNG reply.
pub(crate) struct WindowCapture {
    hwnd: Option<isize>,
    region: Option<StudioCaptureRegion>,
    reply: Mutex<Option<oneshot::Sender<StudioWindowReply>>>,
}

impl WindowCapture {
    /// Queue a screenshot request on `ctx` and wake the UI loop immediately.
    pub(crate) fn request(
        ctx: &Context,
        hwnd: Option<isize>,
        region: Option<StudioCaptureRegion>,
        reply: oneshot::Sender<StudioWindowReply>,
    ) {
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(UserData::new(Self {
            hwnd,
            region,
            reply: Mutex::new(Some(reply)),
        })));
        ctx.request_repaint();
    }

    /// Inspect `RawInput` for completed `Event::Screenshot` frames and encode PNGs off the UI thread.
    pub(crate) fn on_input(input: &RawInput) {
        for event in &input.events {
            if let Event::Screenshot {
                user_data, image, ..
            } = event
                && let Some(capture) = user_data
                    .data
                    .as_ref()
                    .and_then(|data| data.downcast_ref::<Self>())
                && let Ok(mut slot) = capture.reply.lock()
                && let Some(reply) = slot.take()
                && !reply.is_closed()
            {
                let image = Arc::clone(image);
                let hwnd = capture.hwnd;
                let region = capture.region;
                let encode_and_reply = move || {
                    let response = match encode_png(&image, region) {
                        Ok((png_bytes, width, height)) => StudioWindowReply::Captured {
                            png_bytes,
                            width,
                            height,
                            hwnd,
                        },
                        Err(error) => StudioWindowReply::Error {
                            message: format!("{error:#}"),
                        },
                    };
                    let _ = reply.send(response);
                };
                if let Ok(handle) = Handle::try_current() {
                    handle.spawn_blocking(encode_and_reply);
                } else if let Err(error) = std::thread::Builder::new()
                    .name("studio-window-capture".to_owned())
                    .spawn(encode_and_reply)
                {
                    tracing::warn!(%error, "Could not spawn Studio screenshot encoder thread");
                }
            }
        }
    }
}

pub(crate) fn encode_png(
    image: &ColorImage,
    region: Option<StudioCaptureRegion>,
) -> Result<(Vec<u8>, u32, u32)> {
    let [image_w, image_h] = image.size;
    let crop = match region {
        Some(region) => {
            region.validate_bounds(image_w, image_h)?;
            region
        }
        None => StudioCaptureRegion::new(0, 0, image_w.try_into()?, image_h.try_into()?)?,
    };
    let pixel_count = usize::try_from(crop.width)?
        .checked_mul(usize::try_from(crop.height)?)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| eyre::eyre!("capture pixel buffer size overflow"))?;
    let mut pixels = Vec::with_capacity(pixel_count);
    for row in crop.y..crop.y + crop.height {
        let start = row as usize * image_w + crop.x as usize;
        for pixel in &image.pixels[start..start + crop.width as usize] {
            pixels.extend_from_slice(&pixel.to_srgba_unmultiplied());
        }
    }
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes).write_image(
        &pixels,
        crop.width,
        crop.height,
        ExtendedColorType::Rgba8,
    )?;
    Ok((bytes, crop.width, crop.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_png_crops_valid_regions_and_rejects_out_of_bounds() -> Result<()> {
        let image = ColorImage::from_rgb([2, 1], &[255, 0, 0, 0, 255, 0]);
        let (png_bytes, width, height) =
            encode_png(&image, Some(StudioCaptureRegion::new(1, 0, 1, 1)?))?;
        assert_eq!((width, height), (1, 1));
        let decoded = image::load_from_memory(&png_bytes)?.to_rgba8();
        assert_eq!(decoded.as_raw(), &[0, 255, 0, 255]);

        let (full_bytes, fw, fh) = encode_png(&image, None)?;
        assert_eq!((fw, fh), (2, 1));
        let full = image::load_from_memory(&full_bytes)?.to_rgba8();
        assert_eq!(full.as_raw(), &[255, 0, 0, 255, 0, 255, 0, 255]);

        let _ = encode_png(&image, Some(StudioCaptureRegion::new(1, 0, 2, 1)?)).unwrap_err();
        Ok(())
    }

    #[test]
    fn on_input_encodes_screenshot_event_off_thread_and_replies() -> Result<()> {
        let (tx, rx) = oneshot::channel();
        let capture = WindowCapture {
            hwnd: Some(42),
            region: None,
            reply: Mutex::new(Some(tx)),
        };
        let input = RawInput {
            events: vec![Event::Screenshot {
                viewport_id: eframe::egui::ViewportId::ROOT,
                user_data: UserData::new(capture),
                image: std::sync::Arc::new(ColorImage::from_rgb([1, 1], &[12, 34, 56])),
            }],
            ..RawInput::default()
        };
        WindowCapture::on_input(&input);
        let reply = rx.blocking_recv()?;
        match reply {
            StudioWindowReply::Captured {
                png_bytes,
                width,
                height,
                hwnd,
            } => {
                assert_eq!((width, height, hwnd), (1, 1, Some(42)));
                assert!(png_bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));
            }
            other => panic!("expected Captured reply, got {other:?}"),
        }
        Ok(())
    }
}

//! Persisted physical-pixel Studio window placement.
//!
//! Replaces `eframe 0.36.2`'s `LogicalPosition` window persistence, which rescales
//! secondary-monitor positions by the primary monitor's DPI under `winit 0.30.13`
//! (moving a 100%-DPI secondary window offscreen when the primary display is 200% DPI)
//! and can overwrite saved bounds with Win32's `(-32000, -32000)` minimized coordinates.

use super::screen_rect::ScreenRect;
use crate::paths::AppHome;
use eyre::Context;
use eyre::Result;
use eyre::eyre;
use facet::Facet;
use facet_json::RawJson;
use std::fs;
use std::io::ErrorKind;
use uuid::Uuid;

const PLACEMENT_FILE: &str = "window-placement.json";
const CURRENT_SCHEMA_VERSION: u32 = 1;

#[derive(Facet)]
struct VersionHeader {
    #[facet(default = RawJson::new("0"))]
    schema_version: RawJson<'static>,
}

#[derive(Facet)]
#[facet(deny_unknown_fields)]
struct WindowPlacementV1 {
    schema_version: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    maximized: bool,
}

/// Validated physical-pixel outer placement for the Studio root window.
///
/// Fields stay private so empty rectangles and Win32 iconic sentinel coordinates
/// `(-32000, -32000)` are unrepresentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WindowPlacement {
    normal_rect: ScreenRect,
    maximized: bool,
}

impl WindowPlacement {
    /// Construct a validated placement, rejecting Win32 minimized sentinel positions.
    #[must_use]
    pub(crate) const fn new(normal_rect: ScreenRect, maximized: bool) -> Option<Self> {
        if normal_rect.is_iconic_sentinel() {
            None
        } else {
            Some(Self {
                normal_rect,
                maximized,
            })
        }
    }

    #[must_use]
    pub(crate) const fn normal_rect(self) -> ScreenRect {
        self.normal_rect
    }

    #[must_use]
    pub(crate) const fn maximized(self) -> bool {
        self.maximized
    }

    /// Read `AppHome/window-placement.json`, returning `Ok(None)` when absent.
    ///
    /// # Errors
    ///
    /// Returns an error if the file exists but cannot be read or decoded.
    pub(crate) fn load(app_home: &AppHome) -> Result<Option<Self>> {
        let path = app_home.file_path(PLACEMENT_FILE);
        match fs::read(&path) {
            Ok(bytes) => Self::decode(&bytes)
                .map(Some)
                .wrap_err_with(|| format!("invalid window placement at {}", path.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).wrap_err_with(|| format!("reading {}", path.display())),
        }
    }

    /// Atomically save this placement to `AppHome/window-placement.json`.
    ///
    /// # Errors
    ///
    /// Returns an error when the directory or file cannot be written.
    pub(crate) fn save(self, app_home: &AppHome) -> Result<()> {
        let encoded = self.encode()?;
        app_home.ensure_dir()?;
        let temporary = app_home.file_path(&format!(".window-placement-{}.tmp", Uuid::new_v4()));
        let result: Result<()> = (|| {
            fs::write(&temporary, encoded)?;
            fs::rename(&temporary, app_home.file_path(PLACEMENT_FILE))?;
            Ok(())
        })();
        if result.is_err() {
            let _cleanup = fs::remove_file(&temporary);
        }
        result.wrap_err("saving window placement")
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let header: VersionHeader = facet_json::from_slice(bytes)?;
        let version = header
            .schema_version
            .as_str()
            .trim()
            .parse::<u32>()
            .wrap_err("window placement schema_version must be an unsigned JSON integer")?;
        match version {
            CURRENT_SCHEMA_VERSION => {
                let parsed: WindowPlacementV1 = facet_json::from_slice(bytes)?;
                let rect = ScreenRect::new(parsed.left, parsed.top, parsed.right, parsed.bottom)
                    .ok_or_else(|| eyre!("window placement rectangle must have positive size"))?;
                Self::new(rect, parsed.maximized).ok_or_else(|| {
                    eyre!("window placement cannot store minimized sentinel coordinates")
                })
            }
            _ => Err(eyre!(
                "unsupported window placement schema_version {version}"
            )),
        }
    }

    fn encode(self) -> Result<String> {
        Ok(facet_json::to_string_pretty(&WindowPlacementV1 {
            schema_version: CURRENT_SCHEMA_VERSION,
            left: self.normal_rect.left(),
            top: self.normal_rect.top(),
            right: self.normal_rect.right(),
            bottom: self.normal_rect.bottom(),
            maximized: self.maximized,
        })?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn round_trips_physical_window_placement() -> Result<()> {
        let root = env::temp_dir().join(format!("window-placement-{}", Uuid::new_v4()));
        let app_home = AppHome(root.clone());
        assert_eq!(WindowPlacement::load(&app_home)?, None);

        let rect = ScreenRect::new(3993, 838, 4884, 1922).unwrap();
        let expected = WindowPlacement::new(rect, true).unwrap();
        expected.save(&app_home)?;
        assert_eq!(WindowPlacement::load(&app_home)?, Some(expected));

        let _cleanup = fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn rejects_iconic_sentinel_and_inverted_rectangles() {
        let iconic = ScreenRect::new(-32_000, -32_000, -31_686, -31_950).unwrap();
        assert_eq!(WindowPlacement::new(iconic, false), None);

        let sentinel_err = WindowPlacement::decode(
            br#"{"schema_version":1,"left":-32000,"top":-32000,"right":-31686,"bottom":-31950,"maximized":false}"#,
        )
        .unwrap_err();
        assert!(sentinel_err.to_string().contains("sentinel"));

        let inverted_err = WindowPlacement::decode(
            br#"{"schema_version":1,"left":500,"top":100,"right":400,"bottom":300,"maximized":false}"#,
        )
        .unwrap_err();
        assert!(inverted_err.to_string().contains("positive size"));

        let version_err = WindowPlacement::decode(
            br#"{"schema_version":99,"left":100,"top":100,"right":500,"bottom":500,"maximized":false}"#,
        )
        .unwrap_err();
        assert!(version_err.to_string().contains("schema_version 99"));
    }
}

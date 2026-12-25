use arbitrary::Arbitrary;
use arbitrary::Unstructured;
use eyre::Result;
use eyre::ensure;
use facet::Facet;
use std::fmt;
use std::str::FromStr;

/// Non-empty rectangular pixel region (`x,y,width,height`) within a captured Studio frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Facet)]
#[facet(opaque, proxy = String)]
pub struct StudioCaptureRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

cloud_terrastodon_registry::register_thing!(StudioCaptureRegion);

impl StudioCaptureRegion {
    /// Construct a validated non-empty capture region without coordinate overflow.
    ///
    /// # Errors
    ///
    /// Returns an error if `width` or `height` is zero or if `x + width` / `y + height` overflows `u32`.
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Result<Self> {
        ensure!(width > 0, "capture region width must be greater than zero");
        ensure!(
            height > 0,
            "capture region height must be greater than zero"
        );
        ensure!(
            x.checked_add(width).is_some(),
            "capture region x + width overflows u32"
        );
        ensure!(
            y.checked_add(height).is_some(),
            "capture region y + height overflows u32"
        );
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// Validate that this region lies completely inside an image of size `image_width x image_height`.
    ///
    /// # Errors
    ///
    /// Returns an error if the region extends outside the captured frame.
    pub fn validate_bounds(self, image_width: usize, image_height: usize) -> Result<()> {
        let right = self
            .x
            .checked_add(self.width)
            .ok_or_else(|| eyre::eyre!("capture region x + width overflows u32"))?;
        let bottom = self
            .y
            .checked_add(self.height)
            .ok_or_else(|| eyre::eyre!("capture region y + height overflows u32"))?;
        ensure!(
            self.width > 0
                && self.height > 0
                && right as usize <= image_width
                && bottom as usize <= image_height,
            "capture region {self} outside {image_width} x {image_height} image"
        );
        Ok(())
    }
}

impl fmt::Display for StudioCaptureRegion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{},{},{}", self.x, self.y, self.width, self.height)
    }
}

impl FromStr for StudioCaptureRegion {
    type Err = eyre::Report;

    fn from_str(value: &str) -> Result<Self> {
        let parts: Vec<&str> = value.trim().split(',').collect();
        ensure!(
            parts.len() == 4,
            "capture region must have format x,y,width,height (got {value:?})"
        );
        let parse_u32 = |label: &str, raw: &str| -> Result<u32> {
            raw.trim()
                .parse::<u32>()
                .map_err(|error| eyre::eyre!("invalid capture region {label} {raw:?}: {error}"))
        };
        Self::new(
            parse_u32("x", parts[0])?,
            parse_u32("y", parts[1])?,
            parse_u32("width", parts[2])?,
            parse_u32("height", parts[3])?,
        )
    }
}

impl TryFrom<String> for StudioCaptureRegion {
    type Error = String;

    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        value
            .parse()
            .map_err(|error: eyre::Report| error.to_string())
    }
}

impl From<&StudioCaptureRegion> for String {
    fn from(value: &StudioCaptureRegion) -> Self {
        value.to_string()
    }
}

impl<'a> Arbitrary<'a> for StudioCaptureRegion {
    fn arbitrary(u: &mut Unstructured<'a>) -> arbitrary::Result<Self> {
        let x = u.int_in_range(0..=4096)?;
        let y = u.int_in_range(0..=4096)?;
        let width = u.int_in_range(1..=4096)?;
        let height = u.int_in_range(1..=4096)?;
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_regions_and_rejects_empty_or_overflowing_bounds() -> Result<()> {
        let region: StudioCaptureRegion = "10,20,300,200".parse()?;
        assert_eq!(region.to_string(), "10,20,300,200");
        region.validate_bounds(310, 220)?;
        let _ = region.validate_bounds(309, 220).unwrap_err();

        let _ = "0,0,0,10".parse::<StudioCaptureRegion>().unwrap_err();
        let _ = "0,0,10,0".parse::<StudioCaptureRegion>().unwrap_err();
        let _ = format!("{},0,1,1", u32::MAX)
            .parse::<StudioCaptureRegion>()
            .unwrap_err();
        let _ = "1,2,3".parse::<StudioCaptureRegion>().unwrap_err();
        Ok(())
    }
}

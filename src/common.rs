//! Shared types, errors, and diagnostics for CanvasForge.

use std::fmt;

/// Hard limits to prevent runaway allocation from untrusted files.
pub const MAX_DIMENSION: u32 = 16384;
/// ~256 megapixels RGBA = ~1 GiB worst case; we reject above this.
pub const MAX_PIXELS: u64 = 256_000_000;
/// Tile size used for history diffs and future tiled rendering.
pub const TILE_SIZE: u32 = 256;

#[derive(Debug, Clone)]
pub enum ForgeError {
    Io(String),
    Image(String),
    Corrupt(String),
    TooLarge { w: u32, h: u32 },
    InvalidDimensions { w: i64, h: i64 },
    Unsupported(String),
    Cancelled,
    History(String),
}

impl fmt::Display for ForgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(s) => write!(f, "I/O error: {s}"),
            Self::Image(s) => write!(f, "Image error: {s}"),
            Self::Corrupt(s) => write!(f, "File appears to be corrupt or unsupported: {s}"),
            Self::TooLarge { w, h } => write!(
                f,
                "Image is too large ({w}x{h}). Maximum is {MAX_DIMENSION}px per side and {} megapixels total.",
                MAX_PIXELS / 1_000_000
            ),
            Self::InvalidDimensions { w, h } => {
                write!(f, "Invalid canvas dimensions ({w}x{h})")
            }
            Self::Unsupported(s) => write!(f, "Unsupported: {s}"),
            Self::Cancelled => write!(f, "Operation cancelled"),
            Self::History(s) => write!(f, "History error: {s}"),
        }
    }
}

impl std::error::Error for ForgeError {}

impl From<std::io::Error> for ForgeError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<image::ImageError> for ForgeError {
    fn from(e: image::ImageError) -> Self {
        Self::Image(e.to_string())
    }
}

impl From<serde_json::Error> for ForgeError {
    fn from(e: serde_json::Error) -> Self {
        Self::Corrupt(format!("invalid manifest: {e}"))
    }
}

impl From<zip::result::ZipError> for ForgeError {
    fn from(e: zip::result::ZipError) -> Self {
        Self::Corrupt(format!("archive error: {e}"))
    }
}

pub type ForgeResult<T> = Result<T, ForgeError>;

/// Validate canvas dimensions from any source (UI, file, IPC).
pub fn validate_dimensions(w: i64, h: i64) -> ForgeResult<(u32, u32)> {
    if w < 1 || h < 1 || w > MAX_DIMENSION as i64 || h > MAX_DIMENSION as i64 {
        return Err(ForgeError::InvalidDimensions { w, h });
    }
    let (w, h) = (w as u32, h as u32);
    let pixels = w as u64 * h as u64;
    if pixels > MAX_PIXELS {
        return Err(ForgeError::TooLarge { w, h });
    }
    // Guard against overflow on w*h*4.
    let bytes = pixels.checked_mul(4).ok_or(ForgeError::TooLarge { w, h })?;
    if bytes > isize::MAX as u64 {
        return Err(ForgeError::TooLarge { w, h });
    }
    Ok((w, h))
}

/// Axis-aligned integer rect, half-open [x, x+w) x [y, y+h).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl IRect {
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w as i32 && py < self.y + self.h as i32
    }

    pub fn intersect(&self, other: &IRect) -> Option<IRect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.w as i32).min(other.x + other.w as i32);
        let y1 = (self.y + self.h as i32).min(other.y + other.h as i32);
        if x1 > x0 && y1 > y0 {
            Some(IRect {
                x: x0,
                y: y0,
                w: (x1 - x0) as u32,
                h: (y1 - y0) as u32,
            })
        } else {
            None
        }
    }

    pub fn union(&self, other: &IRect) -> IRect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.w as i32).max(other.x + other.w as i32);
        let y1 = (self.y + self.h as i32).max(other.y + other.h as i32);
        IRect {
            x: x0,
            y: y0,
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        }
    }

    /// Clamp to canvas bounds.
    pub fn clamp(&self, w: u32, h: u32) -> Option<IRect> {
        self.intersect(&IRect::new(0, 0, w, h))
    }

    /// Expand by radius in every direction, clamped later by caller.
    pub fn inflated(&self, r: i32) -> IRect {
        IRect {
            x: self.x - r,
            y: self.y - r,
            w: (self.w as i32 + 2 * r).max(0) as u32,
            h: (self.h as i32 + 2 * r).max(0) as u32,
        }
    }
}

/// sRGB hex helpers (UI <-> pixels).
pub fn rgba_to_hex(c: [u8; 4]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

pub fn hex_to_rgb(hex: &str) -> Option<[u8; 3]> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() == 6 {
        let r = u8::from_str_radix(&h[0..2], 16).ok()?;
        let g = u8::from_str_radix(&h[2..4], 16).ok()?;
        let b = u8::from_str_radix(&h[4..6], 16).ok()?;
        Some([r, g, b])
    } else if h.len() == 3 {
        let r = u8::from_str_radix(&h[0..1], 16).ok()?;
        let g = u8::from_str_radix(&h[1..2], 16).ok()?;
        let b = u8::from_str_radix(&h[2..3], 16).ok()?;
        Some([r * 17, g * 17, b * 17])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_ops() {
        let a = IRect::new(0, 0, 10, 10);
        let b = IRect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Some(IRect::new(5, 5, 5, 5)));
        assert_eq!(a.union(&b), IRect::new(0, 0, 15, 15));
        assert!(a.contains(0, 0));
        assert!(!a.contains(10, 10));
    }

    #[test]
    fn rejects_huge() {
        assert!(validate_dimensions(0, 100).is_err());
        assert!(validate_dimensions(20000, 100).is_err());
        assert!(validate_dimensions(1920, 1080).is_ok());
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(rgba_to_hex([255, 0, 128, 255]), "#FF0080");
        assert_eq!(hex_to_rgb("#ff0080"), Some([255, 0, 128]));
        assert_eq!(hex_to_rgb("#f08"), Some([255, 0, 136]));
        assert_eq!(hex_to_rgb("bogus"), None);
    }
}

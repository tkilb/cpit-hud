//! Minimal binary PPM (`P6`) parser, green-channel binary mask extractor,
//! IoU template matcher, and `grim` Wayland region capture.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use crate::config::{ColorMaskConfig, ColorMaskMode, Region};

/// Uncompressed 8-bit RGB image parsed from binary PPM (`P6`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PpmImage {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl PpmImage {
    /// Parses a binary PPM (`P6`, maxval 255) byte slice.
    pub fn from_bytes(data: &[u8]) -> Result<Self, String> {
        let mut cursor = 0usize;
        let magic = next_ppm_token(data, &mut cursor)?;
        if magic != b"P6" {
            return Err(format!(
                "unsupported PPM magic '{}' (expected P6)",
                String::from_utf8_lossy(magic)
            ));
        }

        let width: u32 = parse_token_u32(next_ppm_token(data, &mut cursor)?, "width")?;
        let height: u32 = parse_token_u32(next_ppm_token(data, &mut cursor)?, "height")?;
        let maxval: u32 = parse_token_u32(next_ppm_token(data, &mut cursor)?, "maxval")?;
        if maxval != 255 {
            return Err(format!("unsupported PPM maxval {maxval} (expected 255)"));
        }

        // Standard PPM has a single whitespace byte immediately following maxval.
        if cursor >= data.len() || !data[cursor].is_ascii_whitespace() {
            return Err("unexpected end of PPM header".into());
        }
        cursor += 1;

        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(3))
            .ok_or_else(|| "PPM image dimensions overflow".to_string())?;
        if data.len() - cursor < expected {
            return Err(format!(
                "truncated PPM payload: expected {expected} bytes, got {}",
                data.len() - cursor
            ));
        }

        Ok(Self {
            width,
            height,
            rgb: data[cursor..cursor + expected].to_vec(),
        })
    }

    /// Encodes this image as a binary PPM (`P6`) byte vector.
    pub fn to_bytes(&self) -> Vec<u8> {
        let header = format!("P6\n{} {}\n255\n", self.width, self.height);
        let mut out = Vec::with_capacity(header.len() + self.rgb.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&self.rgb);
        out
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let data = fs::read(path)
            .map_err(|e| format!("failed to read template '{}': {e}", path.display()))?;
        Self::from_bytes(&data)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, self.to_bytes())
    }

    /// Crops an in-bounds sub-rectangle `(x, y, w, h)` from this image in memory.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || x.checked_add(w)? > self.width || y.checked_add(h)? > self.height {
            return None;
        }
        let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
        let src_stride = (self.width as usize) * 3;
        let row_bytes = (w as usize) * 3;
        let x_off = (x as usize) * 3;
        for row in y..(y + h) {
            let start = (row as usize) * src_stride + x_off;
            rgb.extend_from_slice(&self.rgb[start..start + row_bytes]);
        }
        Some(Self {
            width: w,
            height: h,
            rgb,
        })
    }
}

fn next_ppm_token<'a>(data: &'a [u8], cursor: &mut usize) -> Result<&'a [u8], String> {
    loop {
        while *cursor < data.len() && data[*cursor].is_ascii_whitespace() {
            *cursor += 1;
        }
        if *cursor < data.len() && data[*cursor] == b'#' {
            while *cursor < data.len() && data[*cursor] != b'\n' {
                *cursor += 1;
            }
            continue;
        }
        break;
    }
    let start = *cursor;
    while *cursor < data.len() && !data[*cursor].is_ascii_whitespace() && data[*cursor] != b'#' {
        *cursor += 1;
    }
    if start == *cursor {
        return Err("unexpected EOF while parsing PPM header".into());
    }
    Ok(&data[start..*cursor])
}

fn parse_token_u32(tok: &[u8], field: &str) -> Result<u32, String> {
    core::str::from_utf8(tok)
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| format!("invalid PPM {field}"))
}

/// Binary foreground mask extracted from a HUD crop via green-channel thresholding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinaryMask {
    pub width: u32,
    pub height: u32,
    pub bits: Vec<bool>,
    pub active_pixels: usize,
}

impl BinaryMask {
    pub fn from_ppm(img: &PpmImage, cfg: &ColorMaskConfig) -> Self {
        let pixel_count = (img.width as usize) * (img.height as usize);
        let mut bits = Vec::with_capacity(pixel_count);
        let mut active_pixels = 0usize;

        for &[r, g, b] in img.rgb.as_chunks::<3>().0 {
            let active = match cfg.mode {
                ColorMaskMode::Green => {
                    g >= cfg.min_green
                        && g >= r.saturating_add(cfg.green_dominance)
                        && g >= b.saturating_add(cfg.green_dominance)
                }
                ColorMaskMode::WarmOrGreen => {
                    let rg = r.max(g);
                    rg >= cfg.min_green && rg >= b.saturating_add(cfg.green_dominance)
                }
            };
            if active {
                active_pixels += 1;
            }
            bits.push(active);
        }

        Self {
            width: img.width,
            height: img.height,
            bits,
            active_pixels,
        }
    }

    /// Computes IoU between `template` and the sub-window of `self` starting at row `y_offset`.
    pub fn iou_at_y(&self, template: &Self, y_offset: u32) -> f32 {
        if self.width != template.width
            || y_offset
                .checked_add(template.height)
                .is_none_or(|end| end > self.height)
        {
            return 0.0;
        }
        let w = self.width as usize;
        let start = (y_offset as usize) * w;
        let len = (template.height as usize) * w;
        let window = &self.bits[start..start + len];
        let mut intersection = 0usize;
        let mut union = 0usize;
        for (&a, &b) in window.iter().zip(template.bits.iter()) {
            if a && b {
                intersection += 1;
                union += 1;
            } else if a || b {
                union += 1;
            }
        }
        if union == 0 {
            0.0
        } else {
            (intersection as f32) / (union as f32)
        }
    }

    /// Returns the best IoU of `template` across all valid vertical offsets in `self`.
    pub fn best_iou_vertical(&self, template: &Self) -> f32 {
        if self.width != template.width || self.height < template.height {
            return 0.0;
        }
        let max_y = self.height - template.height;
        let mut best = 0.0f32;
        for y in 0..=max_y {
            let score = self.iou_at_y(template, y);
            if score > best {
                best = score;
            }
        }
        best
    }

    /// Fraction of pixels in this mask that matched the foreground color (`0.0..=1.0`).
    pub fn fill_ratio(&self) -> f32 {
        if self.bits.is_empty() {
            return 0.0;
        }
        self.active_pixels as f32 / self.bits.len() as f32
    }
}

/// Loaded set of reference HUD state templates ready for sub-millisecond classification.
pub struct TemplateMatcher {
    mask_cfg: ColorMaskConfig,
    min_score: f32,
    templates: BTreeMap<String, BinaryMask>,
}

pub struct Classification {
    pub best: Option<(String, f32)>,
    pub scores: Vec<(String, f32)>,
}

impl TemplateMatcher {
    #[cfg(test)]
    pub fn from_templates(
        mask_cfg: ColorMaskConfig,
        min_score: f32,
        templates: BTreeMap<String, BinaryMask>,
    ) -> Self {
        Self {
            mask_cfg,
            min_score,
            templates,
        }
    }

    pub fn load(
        mask_cfg: ColorMaskConfig,
        min_score: f32,
        state_paths: &BTreeMap<String, std::path::PathBuf>,
    ) -> Result<Self, String> {
        let mut templates = BTreeMap::new();
        for (name, path) in state_paths {
            let img = PpmImage::load(path)?;
            let mask = BinaryMask::from_ppm(&img, &mask_cfg);
            if mask.active_pixels == 0 {
                return Err(format!(
                    "template '{name}' ({}) has 0 green foreground pixels with current mask thresholds",
                    path.display()
                ));
            }
            templates.insert(name.clone(), mask);
        }
        Ok(Self {
            mask_cfg,
            min_score,
            templates,
        })
    }

    /// Scores `img` against every template and returns the best match above `min_score` plus all scores.
    ///
    /// When `img` is taller than a template (e.g. captured with `search_y_margin`), slides the
    /// template vertically and takes the best IoU across all valid Y offsets.
    pub fn classify(&self, img: &PpmImage) -> Classification {
        let live = BinaryMask::from_ppm(img, &self.mask_cfg);
        let mut scores: Vec<(String, f32)> = self
            .templates
            .iter()
            .map(|(name, tpl)| (name.clone(), live.best_iou_vertical(tpl)))
            .collect();
        scores.sort_by(|a, b| b.1.total_cmp(&a.1));

        let best = scores
            .first()
            .filter(|(_, score)| *score >= self.min_score)
            .cloned();
        Classification { best, scores }
    }
}

/// Captures a cropped screen region via `grim -g "<x>,<y> <w>x<h>" -t ppm -`.
pub fn capture_region(region: Region) -> Result<PpmImage, String> {
    let geom = region.grim_geometry();
    let out = Command::new("grim")
        .args(["-g", &geom, "-t", "ppm", "-"])
        .output()
        .map_err(|e| format!("failed to run grim: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "grim exited with {}: {}",
            out.status,
            stderr.trim()
        ));
    }
    PpmImage::from_bytes(&out.stdout)
}

/// Queries the focused Hyprland window's `(x, y)` origin via `hyprctl activewindow -j`.
/// Returns `(0, 0)` if `hyprctl` is unavailable or no active window is reported.
pub fn active_window_origin() -> (i32, i32) {
    let Ok(out) = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
    else {
        return (0, 0);
    };
    if !out.status.success() {
        return (0, 0);
    }
    parse_hyprctl_origin(&out.stdout).unwrap_or((0, 0))
}

fn parse_hyprctl_origin(bytes: &[u8]) -> Option<(i32, i32)> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let at = val.get("at")?.as_array()?;
    if at.len() != 2 {
        return None;
    }
    let x = at[0].as_i64()?.try_into().ok()?;
    let y = at[1].as_i64()?.try_into().ok()?;
    Some((x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_ppm(w: u32, h: u32, r: u8, g: u8, b: u8) -> PpmImage {
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for _ in 0..(w * h) {
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
        PpmImage {
            width: w,
            height: h,
            rgb,
        }
    }

    #[test]
    fn ppm_round_trip_and_comments() {
        let raw = b"P6\n# comment line\n2 1\n255\n\x00\xff\x00\x10\x20\x30";
        let img = PpmImage::from_bytes(raw).unwrap();
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 1);
        assert_eq!(img.rgb, vec![0, 255, 0, 16, 32, 48]);

        let encoded = img.to_bytes();
        let decoded = PpmImage::from_bytes(&encoded).unwrap();
        assert_eq!(decoded, img);
    }

    #[test]
    fn green_mask_separates_neon_hud_from_white_sky_and_matches_templates() {
        let cfg = ColorMaskConfig::default();

        // Template A ("IR Flares"): left half bright green, right half dark.
        let mut img_a = make_solid_ppm(4, 2, 10, 15, 10);
        for y in 0..2 {
            for x in 0..2 {
                let idx = ((y * 4 + x) * 3) as usize;
                img_a.rgb[idx] = 20;
                img_a.rgb[idx + 1] = 240;
                img_a.rgb[idx + 2] = 20;
            }
        }

        // Template B ("Radar ECM"): right half bright green, left half dark.
        let mut img_b = make_solid_ppm(4, 2, 10, 15, 10);
        for y in 0..2 {
            for x in 2..4 {
                let idx = ((y * 4 + x) * 3) as usize;
                img_b.rgb[idx] = 20;
                img_b.rgb[idx + 1] = 240;
                img_b.rgb[idx + 2] = 20;
            }
        }

        // White/bright sky frame (high R, G, B equally) -> 0 green foreground pixels!
        let sky = make_solid_ppm(4, 2, 230, 240, 235);
        assert_eq!(BinaryMask::from_ppm(&sky, &cfg).active_pixels, 0);

        let mut map = BTreeMap::new();
        map.insert("ir_flares".into(), BinaryMask::from_ppm(&img_a, &cfg));
        map.insert("radar_ecm".into(), BinaryMask::from_ppm(&img_b, &cfg));
        let matcher = TemplateMatcher::from_templates(cfg, 0.45, map);

        assert_eq!(
            matcher.classify(&img_a).best,
            Some(("ir_flares".into(), 1.0))
        );
        assert_eq!(
            matcher.classify(&img_b).best,
            Some(("radar_ecm".into(), 1.0))
        );
        assert_eq!(matcher.classify(&sky).best, None);
    }

    #[test]
    fn crop_and_region_union_preserve_exact_pixels() {
        // 4x4 image where each pixel (x, y) encodes (x, y, x + y).
        let mut rgb = Vec::with_capacity(4 * 4 * 3);
        for y in 0..4u8 {
            for x in 0..4u8 {
                rgb.extend_from_slice(&[x, y, x + y]);
            }
        }
        let img = PpmImage {
            width: 4,
            height: 4,
            rgb,
        };

        let sub = img.crop(1, 2, 2, 2).expect("valid crop");
        assert_eq!(sub.width, 2);
        assert_eq!(sub.height, 2);
        assert_eq!(sub.rgb, vec![1, 2, 3, 2, 2, 4, 1, 3, 4, 2, 3, 5]);
        assert_eq!(img.crop(3, 0, 2, 1), None);
        assert_eq!(img.crop(0, 0, 0, 1), None);

        let a = Region {
            x: 100,
            y: 50,
            w: 40,
            h: 20,
        };
        let b = Region {
            x: 90,
            y: 20,
            w: 60,
            h: 20,
        };
        assert_eq!(
            a.union(b),
            Region {
                x: 90,
                y: 20,
                w: 60,
                h: 50,
            }
        );
    }

    #[test]
    fn parses_hyprctl_activewindow_origin() {
        assert_eq!(
            parse_hyprctl_origin(br#"{"at":[4,30],"size":[3832,1566],"fullscreen":0}"#),
            Some((4, 30))
        );
        assert_eq!(
            parse_hyprctl_origin(br#"{"at":[0,0],"size":[3840,1600],"fullscreen":2}"#),
            Some((0, 0))
        );
        assert_eq!(parse_hyprctl_origin(b"{}"), None);
        assert_eq!(parse_hyprctl_origin(b"invalid"), None);
    }

    #[test]
    fn fill_ratio_measures_foreground_fraction() {
        let mask_cfg = ColorMaskConfig::default();
        let grey = PpmImage {
            width: 4,
            height: 2,
            rgb: [99u8, 99, 99].repeat(8),
        };
        assert_eq!(BinaryMask::from_ppm(&grey, &mask_cfg).fill_ratio(), 0.0);

        let full_green = PpmImage {
            width: 4,
            height: 2,
            rgb: [99u8, 184, 99].repeat(8),
        };
        assert_eq!(
            BinaryMask::from_ppm(&full_green, &mask_cfg).fill_ratio(),
            1.0
        );

        let mut half_rgb = [99u8, 184, 99].repeat(4);
        half_rgb.extend([99u8, 99, 99].repeat(4));
        let half = PpmImage {
            width: 4,
            height: 2,
            rgb: half_rgb,
        };
        assert!((BinaryMask::from_ppm(&half, &mask_cfg).fill_ratio() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn warm_or_green_mask_matches_green_yellow_orange_red_and_rejects_sky_and_gray() {
        let cfg = ColorMaskConfig {
            mode: ColorMaskMode::WarmOrGreen,
            min_green: 150,
            green_dominance: 40,
        };
        let pixels: [[u8; 3]; 7] = [
            [80, 230, 100],  // green -> match
            [240, 230, 50],  // yellow -> match
            [255, 160, 30],  // orange -> match
            [240, 50, 50],   // red -> match
            [140, 145, 148], // gray runway -> reject
            [100, 130, 190], // blue sky -> reject
            [240, 240, 245], // white cloud -> reject
        ];
        let img = PpmImage {
            width: 7,
            height: 1,
            rgb: pixels.into_iter().flatten().collect(),
        };
        let mask = BinaryMask::from_ppm(&img, &cfg);
        assert_eq!(mask.bits, vec![true, true, true, true, false, false, false]);
    }

    #[test]
    fn best_iou_vertical_matches_shifted_template_in_taller_strip() {
        let cfg = ColorMaskConfig {
            mode: ColorMaskMode::WarmOrGreen,
            min_green: 150,
            green_dominance: 40,
        };
        // 4x2 template with a bright yellow icon on row 0..2
        let mut tpl_rgb = Vec::new();
        for y in 0..2 {
            for x in 0..4 {
                if (x == 1 || x == 2) && y == 0 || (x == 0 || x == 3) && y == 1 {
                    tpl_rgb.extend_from_slice(&[240, 220, 40]);
                } else {
                    tpl_rgb.extend_from_slice(&[100, 100, 100]);
                }
            }
        }
        let tpl_img = PpmImage {
            width: 4,
            height: 2,
            rgb: tpl_rgb.clone(),
        };

        // 4x8 search strip with the same icon shifted down by 4 rows (and colored red!).
        let mut strip_rgb = [100u8, 100, 100].repeat(4 * 4);
        for &[r, _g, _b] in tpl_rgb.as_chunks::<3>().0 {
            if r > 200 {
                strip_rgb.extend_from_slice(&[240, 40, 40]); // red version of same shape
            } else {
                strip_rgb.extend_from_slice(&[100, 100, 100]);
            }
        }
        strip_rgb.extend([100u8, 100, 100].repeat(4 * 2));
        let strip_img = PpmImage {
            width: 4,
            height: 8,
            rgb: strip_rgb,
        };

        let mut templates = BTreeMap::new();
        templates.insert(
            "gear_down".to_string(),
            BinaryMask::from_ppm(&tpl_img, &cfg),
        );
        let matcher = TemplateMatcher::from_templates(cfg, 0.50, templates);
        let res = matcher.classify(&strip_img);
        assert_eq!(res.best, Some(("gear_down".to_string(), 1.0)));
    }
}

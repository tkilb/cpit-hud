//! Generic HUD numeric reader: segments contiguous character columns from a
//! color-masked HUD crop and matches each glyph against a directory of `.ppm`
//! templates (`0`..`9`, optional `minus`, `plus`, `dot`).

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::ColorMaskConfig;
use crate::vision::{BinaryMask, PpmImage};

const NORM_W: usize = 16;
const NORM_H: usize = 24;
const NORM_LEN: usize = NORM_W * NORM_H;
const MIN_GLYPH_PIXELS: usize = 2;

/// Fixed-size normalized binary glyph (`16x24`) preserving vertical position
/// within the text line and horizontal aspect ratio.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NormGlyph {
    bits: [bool; NORM_LEN],
}

impl NormGlyph {
    fn from_submask(mask: &BinaryMask, x0: u32, x1: u32, line_top: u32, line_bottom: u32) -> Self {
        let mut bits = [false; NORM_LEN];
        let src_w = (x1 - x0 + 1) as usize;
        let src_h = (line_bottom - line_top + 1) as usize;
        if src_w == 0 || src_h == 0 {
            return Self { bits };
        }

        // Preserve aspect ratio by scaling uniformly to fit inside NORM_W x NORM_H,
        // centering horizontally while keeping vertical alignment relative to line_top..=line_bottom.
        let scale_y = (NORM_H as f32) / (src_h as f32);
        let scale_x = (NORM_W as f32) / (src_w as f32);
        let scale = scale_y.min(scale_x);

        let dst_w = ((src_w as f32) * scale).round().clamp(1.0, NORM_W as f32) as usize;
        let dst_h = ((src_h as f32) * scale).round().clamp(1.0, NORM_H as f32) as usize;
        let pad_x = (NORM_W - dst_w) / 2;
        let pad_y = (NORM_H - dst_h) / 2;

        for dy in 0..dst_h {
            let sy = ((dy as f32 + 0.5) / (dst_h as f32) * (src_h as f32)).floor() as usize;
            let sy = sy.min(src_h - 1);
            let y = (line_top as usize) + sy;
            for dx in 0..dst_w {
                let sx = ((dx as f32 + 0.5) / (dst_w as f32) * (src_w as f32)).floor() as usize;
                let sx = sx.min(src_w - 1);
                let x = (x0 as usize) + sx;
                if mask.bits[y * (mask.width as usize) + x] {
                    bits[(pad_y + dy) * NORM_W + (pad_x + dx)] = true;
                }
            }
        }

        Self { bits }
    }

    fn iou(&self, other: &Self) -> f32 {
        let mut intersection = 0usize;
        let mut union = 0usize;
        for (&a, &b) in self.bits.iter().zip(other.bits.iter()) {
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
}

/// Horizontal column span (`x0..=x1`) of a single segmented glyph in a HUD crop.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GlyphSpan {
    pub x0: u32,
    pub x1: u32,
    pub active_pixels: usize,
}

/// Segments foreground pixels left-to-right into contiguous column spans, plus the
/// overall `(line_top, line_bottom)` bounding rows across all valid spans.
pub fn segment_line(mask: &BinaryMask) -> Option<(u32, u32, Vec<GlyphSpan>)> {
    let w = mask.width as usize;
    let h = mask.height as usize;
    if w == 0 || h == 0 || mask.active_pixels < MIN_GLYPH_PIXELS {
        return None;
    }

    let mut spans = Vec::new();
    let mut in_span = false;
    let mut span_start = 0u32;
    let mut span_pixels = 0usize;

    for x in 0..w {
        let mut col_pixels = 0usize;
        for y in 0..h {
            if mask.bits[y * w + x] {
                col_pixels += 1;
            }
        }
        if col_pixels > 0 {
            if !in_span {
                in_span = true;
                span_start = x as u32;
                span_pixels = 0;
            }
            span_pixels += col_pixels;
        } else if in_span {
            if span_pixels >= MIN_GLYPH_PIXELS {
                spans.push(GlyphSpan {
                    x0: span_start,
                    x1: (x as u32) - 1,
                    active_pixels: span_pixels,
                });
            }
            in_span = false;
        }
    }
    if in_span && span_pixels >= MIN_GLYPH_PIXELS {
        spans.push(GlyphSpan {
            x0: span_start,
            x1: (w as u32) - 1,
            active_pixels: span_pixels,
        });
    }

    if spans.is_empty() {
        return None;
    }

    let mut line_top = mask.height;
    let mut line_bottom = 0u32;
    for span in &spans {
        for y in 0..mask.height {
            let row_off = (y as usize) * w;
            let mut row_has_px = false;
            for x in span.x0..=span.x1 {
                if mask.bits[row_off + (x as usize)] {
                    row_has_px = true;
                    break;
                }
            }
            if row_has_px {
                line_top = line_top.min(y);
                line_bottom = line_bottom.max(y);
            }
        }
    }

    if line_top > line_bottom {
        return None;
    }
    Some((line_top, line_bottom, spans))
}

/// Scans horizontal rows of `mask` and returns the vertical center `y` of each contiguous
/// text-like foreground band whose height lies in `min_h..=max_h` and whose rows contain at
/// least `min_row_pixels` foreground pixels.
pub fn find_line_band_centers(
    mask: &BinaryMask,
    min_h: u32,
    max_h: u32,
    min_row_pixels: usize,
) -> Vec<i32> {
    let w = mask.width as usize;
    let h = mask.height as usize;
    let mut centers = Vec::new();
    if w == 0 || h == 0 || mask.active_pixels < MIN_GLYPH_PIXELS {
        return centers;
    }

    let mut in_band = false;
    let mut start_y = 0usize;
    for y in 0..h {
        let row_off = y * w;
        let row_px = mask.bits[row_off..row_off + w]
            .iter()
            .filter(|&&b| b)
            .count();
        if row_px >= min_row_pixels {
            if !in_band {
                in_band = true;
                start_y = y;
            }
        } else if in_band {
            let band_h = (y - start_y) as u32;
            if band_h >= min_h && band_h <= max_h {
                centers.push(((start_y + y - 1) / 2) as i32);
            }
            in_band = false;
        }
    }
    if in_band {
        let band_h = (h - start_y) as u32;
        if band_h >= min_h && band_h <= max_h {
            centers.push(((start_y + h - 1) / 2) as i32);
        }
    }
    centers
}

/// Crops each segmented glyph in `img` using the full line height (`line_top..=line_bottom`)
/// so punctuation like `-` and `.` preserve their vertical alignment within the line.
pub fn extract_glyph_crops(img: &PpmImage, mask_cfg: &ColorMaskConfig) -> Vec<PpmImage> {
    let mask = BinaryMask::from_ppm(img, mask_cfg);
    let Some((line_top, line_bottom, spans)) = segment_line(&mask) else {
        return Vec::new();
    };
    let crop_h = line_bottom - line_top + 1;
    let mut crops = Vec::with_capacity(spans.len());

    for span in spans {
        let crop_w = span.x1 - span.x0 + 1;
        let mut rgb = Vec::with_capacity((crop_w * crop_h * 3) as usize);
        for y in line_top..=line_bottom {
            for x in span.x0..=span.x1 {
                let idx = ((y * img.width + x) * 3) as usize;
                rgb.push(img.rgb[idx]);
                rgb.push(img.rgb[idx + 1]);
                rgb.push(img.rgb[idx + 2]);
            }
        }
        crops.push(PpmImage {
            width: crop_w,
            height: crop_h,
            rgb,
        });
    }
    crops
}

/// Maps a glyph character (`'0'..='9'`, `'-'`, `'+'`, `'.'`) to its canonical template filename.
pub fn glyph_filename(ch: char) -> Result<&'static str, String> {
    match ch {
        '0' => Ok("0.ppm"),
        '1' => Ok("1.ppm"),
        '2' => Ok("2.ppm"),
        '3' => Ok("3.ppm"),
        '4' => Ok("4.ppm"),
        '5' => Ok("5.ppm"),
        '6' => Ok("6.ppm"),
        '7' => Ok("7.ppm"),
        '8' => Ok("8.ppm"),
        '9' => Ok("9.ppm"),
        '-' => Ok("minus.ppm"),
        '+' => Ok("plus.ppm"),
        '.' => Ok("dot.ppm"),
        other => Err(format!(
            "unsupported glyph character '{other}' (expected 0-9, '-', '+', or '.')"
        )),
    }
}

/// Result of reading a numeric HUD region.
#[derive(Clone, Debug, PartialEq)]
pub struct NumericRead {
    /// Parsed floating-point value when every segmented glyph met `min_score` and formed a valid number.
    pub value: Option<f32>,
    /// Raw recognized character string (even if parsing failed or a glyph fell below threshold).
    pub text: String,
    /// Per-glyph `(best_char, iou_score)` diagnostics left-to-right.
    pub glyphs: Vec<(char, f32)>,
}

/// Loaded reference glyph templates for sub-millisecond HUD number reading.
#[derive(Clone, Debug)]
pub struct GlyphSet {
    mask_cfg: ColorMaskConfig,
    min_score: f32,
    templates: BTreeMap<char, NormGlyph>,
}

impl GlyphSet {
    /// Loads `0.ppm`..`9.ppm` (required) plus optional `minus.ppm`, `plus.ppm`, `dot.ppm` from `dir`.
    pub fn load_dir(dir: &Path, mask_cfg: ColorMaskConfig, min_score: f32) -> Result<Self, String> {
        let mut templates = BTreeMap::new();

        for d in '0'..='9' {
            let path = dir.join(format!("{d}.ppm"));
            let img = PpmImage::load(&path).map_err(|e| {
                format!(
                    "missing required digit template '{d}' in '{}': {e}",
                    dir.display()
                )
            })?;
            let norm = Self::normalize_template(&img, &mask_cfg).ok_or_else(|| {
                format!(
                    "digit template '{}' has no green foreground pixels with current mask",
                    path.display()
                )
            })?;
            templates.insert(d, norm);
        }

        let optional_specs: [(char, &[&str]); 3] = [
            ('-', &["minus.ppm", "-.ppm"]),
            ('+', &["plus.ppm", "+.ppm"]),
            ('.', &["dot.ppm", "decimal.ppm"]),
        ];
        for (ch, names) in optional_specs {
            for name in names {
                let path = dir.join(name);
                if path.exists() {
                    let img = PpmImage::load(&path)?;
                    if let Some(norm) = Self::normalize_template(&img, &mask_cfg) {
                        templates.insert(ch, norm);
                    }
                    break;
                }
            }
        }

        Ok(Self {
            mask_cfg,
            min_score,
            templates,
        })
    }

    /// Scans `img` using this glyph set's color mask and returns vertical center `y` coordinates
    /// of contiguous text-like foreground bands (height in `min_h..=max_h`).
    pub fn find_line_bands(
        &self,
        img: &PpmImage,
        min_h: u32,
        max_h: u32,
        min_row_pixels: usize,
    ) -> Vec<i32> {
        let mask = BinaryMask::from_ppm(img, &self.mask_cfg);
        find_line_band_centers(&mask, min_h, max_h, min_row_pixels)
    }

    #[cfg(test)]
    pub fn from_images(
        mask_cfg: ColorMaskConfig,
        min_score: f32,
        images: BTreeMap<char, PpmImage>,
    ) -> Self {
        let mut templates = BTreeMap::new();
        for (ch, img) in images {
            if let Some(norm) = Self::normalize_template(&img, &mask_cfg) {
                templates.insert(ch, norm);
            }
        }
        Self {
            mask_cfg,
            min_score,
            templates,
        }
    }

    fn normalize_template(img: &PpmImage, mask_cfg: &ColorMaskConfig) -> Option<NormGlyph> {
        let mask = BinaryMask::from_ppm(img, mask_cfg);
        if mask.active_pixels < MIN_GLYPH_PIXELS || img.width == 0 || img.height == 0 {
            return None;
        }
        // Tight horizontally, full image height vertically (matching `extract_glyph_crops` so
        // punctuation keeps its baseline position within the line height).
        let mut x0 = img.width;
        let mut x1 = 0u32;
        for y in 0..img.height {
            let row_off = (y * img.width) as usize;
            for x in 0..img.width {
                if mask.bits[row_off + (x as usize)] {
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                }
            }
        }
        if x0 > x1 {
            return None;
        }
        Some(NormGlyph::from_submask(&mask, x0, x1, 0, img.height - 1))
    }

    /// Reads and parses a number from `img`.
    #[allow(dead_code)]
    pub fn read_number(&self, img: &PpmImage) -> NumericRead {
        self.read_number_trimmed(img, 0, 0)
    }

    /// Reads and parses a number from `img`, stripping `strip_prefix` leading
    /// spans and `strip_suffix` trailing spans (e.g. unit labels like `m` or `m/s`).
    pub fn read_number_trimmed(
        &self,
        img: &PpmImage,
        strip_prefix: usize,
        strip_suffix: usize,
    ) -> NumericRead {
        let mask = BinaryMask::from_ppm(img, &self.mask_cfg);
        let Some((_all_top, _all_bottom, spans)) = segment_line(&mask) else {
            return NumericRead {
                value: None,
                text: String::new(),
                glyphs: Vec::new(),
            };
        };

        if spans.len() <= strip_prefix + strip_suffix {
            return NumericRead {
                value: None,
                text: String::new(),
                glyphs: Vec::new(),
            };
        }

        let kept = &spans[strip_prefix..spans.len() - strip_suffix];
        let w = mask.width as usize;
        let mut line_top = mask.height;
        let mut line_bottom = 0u32;
        for span in kept {
            for y in 0..mask.height {
                let row_off = (y as usize) * w;
                let mut row_has_px = false;
                for x in span.x0..=span.x1 {
                    if mask.bits[row_off + (x as usize)] {
                        row_has_px = true;
                        break;
                    }
                }
                if row_has_px {
                    line_top = line_top.min(y);
                    line_bottom = line_bottom.max(y);
                }
            }
        }
        if line_top > line_bottom {
            return NumericRead {
                value: None,
                text: String::new(),
                glyphs: Vec::new(),
            };
        }

        let mut text = String::with_capacity(kept.len());
        let mut glyphs = Vec::with_capacity(kept.len());
        let mut all_confident = true;

        for span in kept {
            let live = NormGlyph::from_submask(&mask, span.x0, span.x1, line_top, line_bottom);
            let mut best_ch = '?';
            let mut best_score = 0.0f32;
            for (&ch, tpl) in &self.templates {
                let s = live.iou(tpl);
                if s > best_score {
                    best_score = s;
                    best_ch = ch;
                }
            }
            if best_score < self.min_score {
                all_confident = false;
            }
            text.push(best_ch);
            glyphs.push((best_ch, best_score));
        }

        let value = if all_confident {
            text.parse::<f32>().ok().filter(|v| v.is_finite())
        } else {
            None
        };

        NumericRead {
            value,
            text,
            glyphs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compact 5x7 HUD pixel font for deterministic unit tests (0-9, -, .).
    fn font_bitmap(ch: char) -> &'static [&'static str; 7] {
        match ch {
            '0' => &[
                ".###.", "#...#", "#..##", "#.#.#", "##..#", "#...#", ".###.",
            ],
            '1' => &[
                "..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###.",
            ],
            '2' => &[
                ".###.", "#...#", "....#", "..##.", ".#...", "#....", "#####",
            ],
            '3' => &[
                ".###.", "#...#", "....#", "..##.", "....#", "#...#", ".###.",
            ],
            '4' => &[
                "...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#.",
            ],
            '5' => &[
                "#####", "#....", "####.", "....#", "....#", "#...#", ".###.",
            ],
            '6' => &[
                ".###.", "#....", "####.", "#...#", "#...#", "#...#", ".###.",
            ],
            '7' => &[
                "#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#...",
            ],
            '8' => &[
                ".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###.",
            ],
            '9' => &[
                ".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##..",
            ],
            '-' => &[
                ".....", ".....", ".....", "#####", ".....", ".....", ".....",
            ],
            '.' => &[
                ".....", ".....", ".....", ".....", ".....", ".##..", ".##..",
            ],
            _ => unreachable!(),
        }
    }

    fn render_hud_text(text: &str, scale: u32, pad: u32) -> PpmImage {
        let char_w = 5 * scale;
        let char_h = 7 * scale;
        let gap = 2 * scale;
        let chars: Vec<char> = text.chars().collect();
        let w =
            pad * 2 + (chars.len() as u32) * char_w + (chars.len().saturating_sub(1) as u32) * gap;
        let h = pad * 2 + char_h;
        let mut rgb = vec![12u8; (w * h * 3) as usize];

        for (i, ch) in chars.iter().enumerate() {
            let bmp = font_bitmap(*ch);
            let x_base = pad + (i as u32) * (char_w + gap);
            for (row, line) in bmp.iter().enumerate() {
                for (col, byte) in line.bytes().enumerate() {
                    if byte == b'#' {
                        for sy in 0..scale {
                            for sx in 0..scale {
                                let px = x_base + (col as u32) * scale + sx;
                                let py = pad + (row as u32) * scale + sy;
                                let idx = ((py * w + px) * 3) as usize;
                                rgb[idx] = 15;
                                rgb[idx + 1] = 240;
                                rgb[idx + 2] = 20;
                            }
                        }
                    }
                }
            }
        }

        PpmImage {
            width: w,
            height: h,
            rgb,
        }
    }

    fn build_test_glyph_set() -> GlyphSet {
        let cfg = ColorMaskConfig::default();
        // Extract reference templates from a single full-charset HUD line, just like `extract-glyphs`.
        let charset = "0123456789-.";
        let sample = render_hud_text(charset, 2, 4);
        let crops = extract_glyph_crops(&sample, &cfg);
        assert_eq!(crops.len(), charset.len());

        let mut map = BTreeMap::new();
        for (ch, crop) in charset.chars().zip(crops) {
            map.insert(ch, crop);
        }
        GlyphSet::from_images(cfg, 0.55, map)
    }

    #[test]
    fn reads_integer_altitudes_and_signed_tenth_rates() {
        let glyphs = build_test_glyph_set();

        for (text, expected) in [
            ("10", 10.0),
            ("045", 45.0),
            ("100", 100.0),
            ("0", 0.0),
            ("-12.4", -12.4),
            ("-0.1", -0.1),
            ("2.5", 2.5),
            ("9876", 9876.0),
        ] {
            let img = render_hud_text(text, 2, 6);
            let read = glyphs.read_number(&img);
            assert_eq!(read.text, text, "failed text match for '{text}'");
            let val = read.value.expect("expected parsed float");
            assert!(
                (val - expected).abs() < 1e-4,
                "for '{text}': got {val}, expected {expected}"
            );
        }
    }

    #[test]
    fn rejects_bright_sky_or_empty_frames() {
        let glyphs = build_test_glyph_set();
        // Bright white/gray sky (no green dominance) -> None.
        let sky = PpmImage {
            width: 80,
            height: 24,
            rgb: vec![235; 80 * 24 * 3],
        };
        let read = glyphs.read_number(&sky);
        assert_eq!(read.value, None);
        assert!(read.text.is_empty());
    }

    #[test]
    fn trims_prefix_and_suffix_unit_spans() {
        let glyphs = build_test_glyph_set();
        // Simulate 1 trailing unit span (e.g. "17m") using an extra glyph at the end.
        let img = render_hud_text("170", 2, 6);
        let read = glyphs.read_number_trimmed(&img, 0, 1);
        assert_eq!(read.text, "17");
        assert_eq!(read.value, Some(17.0));

        // Simulate 1 leading + 2 trailing spans.
        let img2 = render_hud_text("9-2.400", 2, 6);
        let read2 = glyphs.read_number_trimmed(&img2, 1, 2);
        assert_eq!(read2.text, "-2.4");
        assert!((read2.value.unwrap() - (-2.4)).abs() < 1e-4);

        // Over-trimming returns None cleanly.
        let read3 = glyphs.read_number_trimmed(&img, 2, 2);
        assert_eq!(read3.value, None);
    }
}

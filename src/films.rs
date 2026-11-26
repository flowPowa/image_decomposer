//! Films de sérigraphie : un calque en noir pur sur fond blanc, mis en page
//! sur une feuille (A4, A3 ou taille libre), avec hirondelles de calage et
//! nom de l'encre dans la marge.

use std::fs;
use std::path::Path;

use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, GrayImage, ImageEncoder};
use rayon::prelude::*;

use crate::{Decomposition, texte};

/// Marge autour de la zone imprimable, où se trouvent hirondelles et texte.
pub const MARGIN_MM: f32 = 15.0;
/// Diamètre du cercle de l'hirondelle.
const MARK_DIAMETER_MM: f32 = 8.0;
/// Longueur des branches de la croix (d'un bout à l'autre).
const MARK_CROSS_MM: f32 = 12.0;
/// Épaisseur des traits de l'hirondelle.
const MARK_LINE_MM: f32 = 0.3;
/// Hauteur du texte dans la marge.
const TEXT_HEIGHT_MM: f32 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageFormat {
    A4,
    A3,
    /// Taille libre, en centimètres (portrait : largeur × hauteur).
    Custom { width_cm: f32, height_cm: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FilmOptions {
    pub format: PageFormat,
    /// Page en paysage (largeur et hauteur échangées).
    pub landscape: bool,
    /// Résolution en points par pouce.
    pub dpi: u32,
    /// Film inversé gauche-droite (hirondelles et texte compris).
    pub mirror: bool,
    /// Seconde hirondelle en haut à droite (la première, en bas à gauche, est toujours là).
    pub second_mark: bool,
    /// Largeur du visuel en centimètres ; `None` = le plus grand possible dans la page.
    pub visual_width_cm: Option<f32>,
}

impl Default for FilmOptions {
    fn default() -> Self {
        Self { format: PageFormat::A4, landscape: false, dpi: 300, mirror: false, second_mark: true, visual_width_cm: None }
    }
}

/// Mise en page calculée d'un film, en pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub page_w: u32,
    pub page_h: u32,
    pub margin: u32,
    pub vis_x: u32,
    pub vis_y: u32,
    pub vis_w: u32,
    pub vis_h: u32,
    /// Pixels du film par pixel de l'image.
    pub scale: f64,
}

impl FilmOptions {
    /// Taille de la page en millimètres (orientation appliquée).
    pub fn page_mm(&self) -> (f32, f32) {
        let (w, h) = match self.format {
            PageFormat::A4 => (210.0, 297.0),
            PageFormat::A3 => (297.0, 420.0),
            PageFormat::Custom { width_cm, height_cm } => (width_cm * 10.0, height_cm * 10.0),
        };
        if self.landscape { (h, w) } else { (w, h) }
    }

    pub fn mm_to_px(&self, mm: f32) -> u32 {
        (mm as f64 / 25.4 * self.dpi as f64).round() as u32
    }

    fn px_to_cm(&self, px: u32) -> f64 {
        px as f64 / self.dpi as f64 * 2.54
    }

    /// Calcule la mise en page d'une image de `img_w` × `img_h` pixels.
    /// Erreur si les réglages sont invalides ou si le visuel ne tient pas dans la page.
    pub fn layout(&self, img_w: u32, img_h: u32) -> Result<Layout, String> {
        if !(50..=2400).contains(&self.dpi) {
            return Err("la résolution doit être entre 50 et 2400 points par pouce".into());
        }
        let (wmm, hmm) = self.page_mm();
        if !(wmm > 0.0 && hmm > 0.0) {
            return Err("la taille de page doit être positive".into());
        }
        if img_w == 0 || img_h == 0 {
            return Err("image vide".into());
        }
        let (page_w, page_h) = (self.mm_to_px(wmm), self.mm_to_px(hmm));
        let margin = self.mm_to_px(MARGIN_MM);
        if page_w <= 2 * margin || page_h <= 2 * margin {
            return Err(format!("la page est trop petite pour les marges de {MARGIN_MM} mm"));
        }
        let (area_w, area_h) = (page_w - 2 * margin, page_h - 2 * margin);

        let (scale, vis_w, vis_h) = match self.visual_width_cm {
            Some(cm) if cm > 0.0 => {
                let vis_w = self.mm_to_px(cm * 10.0).max(1);
                let scale = vis_w as f64 / img_w as f64;
                (scale, vis_w, ((img_h as f64 * scale).round() as u32).max(1))
            }
            Some(_) => return Err("la largeur du visuel doit être positive".into()),
            None => {
                let scale = (area_w as f64 / img_w as f64).min(area_h as f64 / img_h as f64);
                let vis_w = ((img_w as f64 * scale).floor() as u32).clamp(1, area_w);
                let vis_h = ((img_h as f64 * scale).floor() as u32).clamp(1, area_h);
                (scale, vis_w, vis_h)
            }
        };
        if vis_w > area_w || vis_h > area_h {
            return Err(format!(
                "le visuel ({:.1} × {:.1} cm) dépasse la zone imprimable ({:.1} × {:.1} cm, hors marges de 15 mm)",
                self.px_to_cm(vis_w),
                self.px_to_cm(vis_h),
                self.px_to_cm(area_w),
                self.px_to_cm(area_h),
            )
            .replace('.', ","));
        }
        Ok(Layout {
            page_w,
            page_h,
            margin,
            vis_x: margin + (area_w - vis_w) / 2,
            vis_y: margin + (area_h - vis_h) / 2,
            vis_w,
            vis_h,
            scale,
        })
    }

    /// Résumé lisible de la mise en page (affiché dans l'interface).
    pub fn describe(&self, l: &Layout) -> String {
        format!(
            "Page {:.1} × {:.1} cm, visuel {:.1} × {:.1} cm, {} × {} px à {} ppp",
            self.px_to_cm(l.page_w),
            self.px_to_cm(l.page_h),
            self.px_to_cm(l.vis_w),
            self.px_to_cm(l.vis_h),
            l.page_w,
            l.page_h,
            self.dpi
        )
        .replace('.', ",")
    }
}

/// Nom de fichier du film `i` : `film_01_rouge-vif.png`.
pub fn film_file_name(d: &Decomposition, i: usize) -> String {
    let slug: String = texte::normalize(&d.layers[i].name)
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = slug.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-");
    if slug.is_empty() { format!("film_{:02}.png", i + 1) } else { format!("film_{:02}_{slug}.png", i + 1) }
}

/// Dessine le film du calque `i` : noir (0) là où le calque est encré, blanc (255) ailleurs.
pub fn render_film(d: &Decomposition, i: usize, opts: &FilmOptions, l: &Layout) -> GrayImage {
    let (pw, ph) = (l.page_w, l.page_h);
    let mut buf = vec![255u8; (pw * ph) as usize];
    let (iw, ih) = (d.width as usize, d.height as usize);
    let target = i as u8;

    // Pixel source de chaque colonne du visuel (plus proche voisin : noir et blanc purs).
    let src_x: Vec<usize> = (0..l.vis_w).map(|x| (((x as f64 + 0.5) / l.scale) as usize).min(iw - 1)).collect();
    buf.par_chunks_exact_mut(pw as usize).enumerate().for_each(|(y, row)| {
        let y = y as u32;
        if y < l.vis_y || y >= l.vis_y + l.vis_h {
            return;
        }
        let sy = (((y - l.vis_y) as f64 + 0.5) / l.scale) as usize;
        let src_row = &d.labels[sy.min(ih - 1) * iw..][..iw];
        let dst = &mut row[l.vis_x as usize..(l.vis_x + l.vis_w) as usize];
        for (px, &sx) in dst.iter_mut().zip(&src_x) {
            if src_row[sx] == target {
                *px = 0;
            }
        }
    });

    // Hirondelles : en bas à gauche, et en haut à droite si demandé.
    let half = l.margin / 2;
    draw_mark(&mut buf, pw, ph, half, ph - half, opts);
    if opts.second_mark {
        draw_mark(&mut buf, pw, ph, pw - half, half, opts);
    }

    // Texte dans la marge du bas : passage, nom de l'encre, couleur.
    let layer = &d.layers[i];
    let text = format!("PASSAGE {}/{} - {} - #{}", i + 1, d.layers.len(), layer.name, layer.hex());
    let dot = (opts.mm_to_px(TEXT_HEIGHT_MM) / 7).max(1);
    let text_y = (ph - half).saturating_sub(7 * dot / 2);
    texte::draw(&mut buf, pw, ph, l.margin, text_y, &text, dot);

    if opts.mirror {
        buf.par_chunks_exact_mut(pw as usize).for_each(|row| row.reverse());
    }
    GrayImage::from_raw(pw, ph, buf).expect("taille cohérente")
}

/// Hirondelle : cercle et croix centrés en (cx, cy).
fn draw_mark(buf: &mut [u8], w: u32, h: u32, cx: u32, cy: u32, opts: &FilmOptions) {
    let r = opts.mm_to_px(MARK_DIAMETER_MM / 2.0) as f64;
    let arm = opts.mm_to_px(MARK_CROSS_MM / 2.0) as i64;
    let t = (opts.mm_to_px(MARK_LINE_MM).max(1)) as f64;
    let half_t = t / 2.0;
    let reach = arm.max((r + t).ceil() as i64);
    let (cx, cy) = (cx as i64, cy as i64);
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let (x, y) = (cx + dx, cy + dy);
            if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                continue;
            }
            // Centre du pixel par rapport au centre de l'hirondelle.
            let (fx, fy) = (dx as f64, dy as f64);
            let dist = (fx * fx + fy * fy).sqrt();
            let on_ring = (dist - r).abs() <= half_t;
            let on_cross = (fy.abs() < half_t && dx.abs() <= arm) || (fx.abs() < half_t && dy.abs() <= arm);
            if on_ring || on_cross {
                buf[(y as u32 * w + x as u32) as usize] = 0;
            }
        }
    }
}

/// Enregistre un film en PNG niveaux de gris, avec sa résolution inscrite
/// (bloc pHYs) pour qu'il s'imprime à la bonne taille.
pub fn save_png_dpi(img: &GrayImage, dpi: u32, path: &Path) -> Result<(), String> {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::L8)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let png = with_phys(png, dpi);
    fs::write(path, png).map_err(|e| format!("{}: {e}", path.display()))
}

/// Insère un bloc pHYs (pixels par mètre) juste après l'en-tête IHDR.
fn with_phys(png: Vec<u8>, dpi: u32) -> Vec<u8> {
    // Signature (8) + longueur (4) + « IHDR » (4) + données (13) + CRC (4) = 33 octets.
    const IHDR_END: usize = 33;
    if png.len() < IHDR_END || &png[12..16] != b"IHDR" {
        return png;
    }
    let ppm = (dpi as f64 / 0.0254).round() as u32;
    let mut data = Vec::with_capacity(13);
    data.extend_from_slice(b"pHYs");
    data.extend_from_slice(&ppm.to_be_bytes());
    data.extend_from_slice(&ppm.to_be_bytes());
    data.push(1); // unité : le mètre
    let mut out = Vec::with_capacity(png.len() + 21);
    out.extend_from_slice(&png[..IHDR_END]);
    out.extend_from_slice(&9u32.to_be_bytes());
    out.extend_from_slice(&data);
    out.extend_from_slice(&crc32(&data).to_be_bytes());
    out.extend_from_slice(&png[IHDR_END..]);
    out
}

/// CRC-32 (polynôme 0xEDB88320) utilisé par le format PNG.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 20×10 : moitié gauche noire (calque 0), moitié droite rouge (calque 1).
    fn two_halves() -> Decomposition {
        let labels: Vec<Option<usize>> = (0..200).map(|p| Some(if p % 20 < 10 { 0 } else { 1 })).collect();
        let mut d = Decomposition::from_labels(20, 10, &[[0, 0, 0], [220, 0, 0]], &labels).unwrap();
        d.layers[1].name = "Rouge vif".into();
        d
    }

    fn custom(w: f32, h: f32) -> FilmOptions {
        FilmOptions { format: PageFormat::Custom { width_cm: w, height_cm: h }, ..Default::default() }
    }

    #[test]
    fn ten_cm_at_300_dpi_is_1181_px() {
        let l = custom(10.0, 10.0).layout(20, 10).unwrap();
        assert_eq!(l.page_w, 1181);
    }

    #[test]
    fn a3_portrait_at_300_dpi() {
        let opts = FilmOptions { format: PageFormat::A3, ..Default::default() };
        let l = opts.layout(20, 10).unwrap();
        assert_eq!((l.page_w, l.page_h), (3508, 4961));
        let land = FilmOptions { landscape: true, ..opts };
        let l = land.layout(20, 10).unwrap();
        assert_eq!((l.page_w, l.page_h), (4961, 3508));
    }

    #[test]
    fn visual_too_wide_is_refused() {
        let opts = FilmOptions { visual_width_cm: Some(25.0), ..Default::default() };
        let err = opts.layout(20, 10).unwrap_err();
        assert!(err.contains("dépasse"), "{err}");
        let ok = FilmOptions { visual_width_cm: Some(10.0), ..Default::default() };
        assert_eq!(ok.layout(20, 10).unwrap().vis_w, 1181);
    }

    #[test]
    fn films_are_pure_black_and_white() {
        let d = two_halves();
        let opts = custom(12.0, 10.0);
        let l = opts.layout(d.width, d.height).unwrap();
        for i in 0..2 {
            let f = render_film(&d, i, &opts, &l);
            assert!(f.as_raw().iter().all(|&v| v == 0 || v == 255));
        }
    }

    #[test]
    fn each_visual_pixel_is_black_on_exactly_one_film() {
        let d = two_halves();
        let opts = custom(12.0, 10.0);
        let l = opts.layout(d.width, d.height).unwrap();
        let films: Vec<_> = (0..2).map(|i| render_film(&d, i, &opts, &l)).collect();
        for y in l.vis_y..l.vis_y + l.vis_h {
            for x in l.vis_x..l.vis_x + l.vis_w {
                let black = films.iter().filter(|f| f.get_pixel(x, y)[0] == 0).count();
                assert_eq!(black, 1, "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn marks_are_identical_on_all_films() {
        let d = two_halves();
        let opts = custom(12.0, 10.0);
        let l = opts.layout(d.width, d.height).unwrap();
        let (a, b) = (render_film(&d, 0, &opts, &l), render_film(&d, 1, &opts, &l));
        let m = l.margin;
        let mut inked = 0;
        // Coin bas gauche (sans la zone du texte) et coin haut droit.
        for (x0, y0) in [(0, l.page_h - m), (l.page_w - m, 0)] {
            for y in y0..y0 + m {
                for x in x0..(x0 + m).min(x0 + m) {
                    if x >= m && y >= l.page_h - m {
                        continue; // zone du texte, qui diffère selon le film
                    }
                    assert_eq!(a.get_pixel(x, y), b.get_pixel(x, y), "({x}, {y})");
                    inked += (a.get_pixel(x, y)[0] == 0) as usize;
                }
            }
        }
        assert!(inked > 0, "les hirondelles doivent être dessinées");
    }

    #[test]
    fn second_mark_can_be_removed() {
        let d = two_halves();
        let opts = FilmOptions { second_mark: false, ..custom(12.0, 10.0) };
        let l = opts.layout(d.width, d.height).unwrap();
        let f = render_film(&d, 0, &opts, &l);
        let m = l.margin;
        for y in 0..m {
            for x in l.page_w - m..l.page_w {
                assert_eq!(f.get_pixel(x, y)[0], 255);
            }
        }
    }

    #[test]
    fn mirror_flips_everything() {
        let d = two_halves();
        let normal = custom(12.0, 10.0);
        let mirrored = FilmOptions { mirror: true, ..normal.clone() };
        let l = normal.layout(d.width, d.height).unwrap();
        let a = render_film(&d, 1, &normal, &l);
        let b = render_film(&d, 1, &mirrored, &l);
        assert_eq!(image::imageops::flip_horizontal(&a), b);
    }

    #[test]
    fn png_carries_its_resolution() {
        let d = two_halves();
        let opts = custom(12.0, 10.0);
        let l = opts.layout(d.width, d.height).unwrap();
        let f = render_film(&d, 0, &opts, &l);
        let path = std::env::temp_dir().join(format!("film_test_{}.png", std::process::id()));
        save_png_dpi(&f, 300, &path).unwrap();
        let bytes = fs::read(&path).unwrap();
        let pos = bytes.windows(4).position(|w| w == b"pHYs").expect("bloc pHYs");
        let ppm = u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
        assert_eq!(ppm, 11811);
        let back = image::open(&path).unwrap().to_luma8();
        assert_eq!(back, f);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn crc_matches_reference() {
        // Valeur de référence du CRC-32 de « IEND ».
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }

    #[test]
    fn file_names_are_clean() {
        let d = two_halves();
        assert_eq!(film_file_name(&d, 1), "film_02_rouge-vif.png");
        assert_eq!(film_file_name(&d, 0), "film_01_encre-1.png");
    }
}

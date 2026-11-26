//! Décomposition d'une image en calques de couleur unie, pour la sérigraphie.
//!
//! 1. Les pixels sont convertis dans l'espace CIE Lab (distance ≈ perception humaine).
//! 2. Un k-means (initialisé par k-means++) trouve les N couleurs dominantes.
//! 3. Chaque pixel est affecté à la couleur la plus proche → un calque par couleur.
//!
//! Le résultat (`Decomposition`) peut ensuite être retouché (fusion, suppression,
//! ordre des passages, nettoyage, bouchage des trous) puis exporté en films
//! noir sur blanc (module `films`).

pub mod films;
pub mod nettoyage;
mod texte;

use std::fs;
use std::path::{Path, PathBuf};

use image::{Rgba, RgbaImage};
use rayon::prelude::*;

/// Nombre minimal et maximal de calques.
pub const MIN_COLORS: usize = 2;
pub const MAX_COLORS: usize = 64;

/// Label des pixels sans encre (transparents ou fond ignoré).
pub(crate) const NONE: u8 = u8::MAX;

#[derive(Clone, Debug)]
pub struct Options {
    /// Nombre de couleurs / calques.
    pub colors: usize,
    /// Nombre maximal d'itérations du k-means.
    pub iterations: usize,
    /// Nombre max de pixels échantillonnés pour apprendre la palette (0 = tous).
    pub sample: usize,
    /// Graine du générateur aléatoire (résultat reproductible).
    pub seed: u64,
    /// Seuil d'alpha en dessous duquel un pixel est ignoré.
    pub alpha_threshold: u8,
    /// Couleur de fond à ignorer (choisie à la pipette), ou aucune.
    pub ignore_color: Option<[u8; 3]>,
    /// Écart de couleur (ΔE, distance dans l'espace Lab) sous lequel un pixel
    /// est considéré comme faisant partie du fond ignoré.
    pub ignore_tolerance: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            colors: 6,
            iterations: 50,
            sample: 200_000,
            seed: 42,
            alpha_threshold: 128,
            ignore_color: None,
            ignore_tolerance: 12.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Layer {
    /// Couleur du calque (modifiable avant export).
    pub color: [u8; 3],
    /// Nom de l'encre (écrit dans la marge des films).
    pub name: String,
    /// Nombre de pixels du calque.
    pub count: usize,
    /// Part des pixels encrés couverts (0..1).
    pub fraction: f64,
}

impl Layer {
    pub fn hex(&self) -> String {
        let [r, g, b] = self.color;
        format!("{r:02x}{g:02x}{b:02x}")
    }
}

/// Résultat d'une décomposition. L'ordre des calques est l'ordre d'impression
/// (le premier calque est le premier passage).
#[derive(Clone)]
pub struct Decomposition {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<Layer>,
    /// Pour chaque pixel : index du calque, ou `NONE`.
    pub(crate) labels: Vec<u8>,
}

pub fn decompose(img: &RgbaImage, opts: &Options) -> Result<Decomposition, String> {
    if opts.colors < MIN_COLORS || opts.colors > MAX_COLORS {
        return Err(format!("le nombre de couleurs doit être entre {MIN_COLORS} et {MAX_COLORS}"));
    }
    let (w, h) = img.dimensions();
    let raw = img.as_raw();
    let ignore = opts.ignore_color.map(|[r, g, b]| rgb_to_lab(r, g, b));
    let tol2 = opts.ignore_tolerance.max(0.0).powi(2);

    // Lab de chaque pixel (None si transparent ou proche du fond ignoré).
    let lab: Vec<Option<Lab>> = raw
        .par_chunks_exact(4)
        .map(|p| {
            if p[3] < opts.alpha_threshold {
                return None;
            }
            let c = rgb_to_lab(p[0], p[1], p[2]);
            match &ignore {
                Some(bg) if dist2(bg, &c) <= tol2 => None,
                _ => Some(c),
            }
        })
        .collect();
    let opaque: Vec<Lab> = lab.iter().flatten().copied().collect();
    if opaque.is_empty() {
        return Err("l'image ne contient aucun pixel à encrer (tout est transparent ou fond ignoré)".into());
    }

    let mut rng = XorShift::new(opts.seed);
    let samples: Vec<Lab> = if opts.sample == 0 || opaque.len() <= opts.sample {
        opaque
    } else {
        (0..opts.sample).map(|_| opaque[rng.below(opaque.len())]).collect()
    };

    let k = opts.colors.min(samples.len());
    let centers = kmeans(&samples, k, opts.iterations, &mut rng);

    // Affectation de chaque pixel à la couleur la plus proche.
    let raw_labels: Vec<u8> = lab
        .par_iter()
        .map(|c| c.map_or(NONE, |c| nearest(&centers, &c).0 as u8))
        .collect();
    let mut counts = vec![0usize; centers.len()];
    for &l in &raw_labels {
        if l != NONE {
            counts[l as usize] += 1;
        }
    }

    // Tri des calques par taille décroissante, suppression des couleurs vides.
    let mut order: Vec<usize> = (0..centers.len()).filter(|&c| counts[c] > 0).collect();
    order.sort_by_key(|&c| std::cmp::Reverse(counts[c]));
    let mut remap = [NONE; 256];
    for (rank, &c) in order.iter().enumerate() {
        remap[c] = rank as u8;
    }
    let labels = raw_labels
        .par_iter()
        .map(|&l| if l == NONE { NONE } else { remap[l as usize] })
        .collect();

    let layers = order
        .iter()
        .enumerate()
        .map(|(rank, &c)| Layer {
            color: lab_to_rgb(&centers[c]),
            name: format!("Encre {}", rank + 1),
            count: 0,
            fraction: 0.0,
        })
        .collect();

    let mut d = Decomposition { width: w, height: h, layers, labels };
    d.recount();
    Ok(d)
}

impl Decomposition {
    /// Construit une décomposition à partir d'une carte de labels (tests, outils).
    /// `labels[i]` = index du calque du pixel i, ou `None` pour « sans encre ».
    pub fn from_labels(width: u32, height: u32, colors: &[[u8; 3]], labels: &[Option<usize>]) -> Result<Self, String> {
        if labels.len() != (width * height) as usize {
            return Err("taille de la carte de labels incohérente".into());
        }
        if colors.is_empty() || colors.len() > MAX_COLORS {
            return Err(format!("entre 1 et {MAX_COLORS} couleurs"));
        }
        let mut lab = Vec::with_capacity(labels.len());
        for l in labels {
            match l {
                Some(i) if *i < colors.len() => lab.push(*i as u8),
                Some(_) => return Err("label hors palette".into()),
                None => lab.push(NONE),
            }
        }
        let layers = colors
            .iter()
            .enumerate()
            .map(|(i, &color)| Layer { color, name: format!("Encre {}", i + 1), count: 0, fraction: 0.0 })
            .collect();
        let mut d = Self { width, height, layers, labels: lab };
        d.recount();
        Ok(d)
    }

    /// Calque du pixel (x, y), ou `None` s'il n'est pas encré.
    pub fn label_at(&self, x: u32, y: u32) -> Option<usize> {
        let l = self.labels[(y * self.width + x) as usize];
        (l != NONE).then_some(l as usize)
    }

    /// Recalcule le nombre de pixels et la part de chaque calque.
    pub fn recount(&mut self) {
        let mut counts = vec![0usize; self.layers.len()];
        for &l in &self.labels {
            if l != NONE {
                counts[l as usize] += 1;
            }
        }
        let total: usize = counts.iter().sum::<usize>().max(1);
        for (layer, n) in self.layers.iter_mut().zip(counts) {
            layer.count = n;
            layer.fraction = n as f64 / total as f64;
        }
    }

    /// Applique une table de correspondance ancien label → nouveau label.
    fn remap_labels(&mut self, remap: &[u8; 256]) {
        self.labels.par_iter_mut().for_each(|l| {
            if *l != NONE {
                *l = remap[*l as usize];
            }
        });
    }

    /// Fusionne le calque `from` dans le calque `into` (qui garde sa couleur).
    pub fn merge(&mut self, from: usize, into: usize) -> Result<(), String> {
        let n = self.layers.len();
        if from >= n || into >= n || from == into {
            return Err("fusion impossible : calques invalides".into());
        }
        let mut remap = [NONE; 256];
        for (i, slot) in remap.iter_mut().enumerate().take(n) {
            let target = if i == from { into } else { i };
            // Les calques situés après `from` remontent d'un rang.
            *slot = if target > from { target - 1 } else { target } as u8;
        }
        self.remap_labels(&remap);
        self.layers.remove(from);
        self.recount();
        Ok(())
    }

    /// Supprime le calque `i` : ses pixels vont à la couleur restante la plus proche.
    pub fn delete(&mut self, i: usize) -> Result<(), String> {
        let n = self.layers.len();
        if i >= n {
            return Err("calque invalide".into());
        }
        if n < 2 {
            return Err("impossible de supprimer le dernier calque".into());
        }
        let c = self.layers[i].color;
        let me = rgb_to_lab(c[0], c[1], c[2]);
        let nearest_other = (0..n)
            .filter(|&j| j != i)
            .min_by(|&a, &b| {
                let la = self.layers[a].color;
                let lb = self.layers[b].color;
                let da = dist2(&me, &rgb_to_lab(la[0], la[1], la[2]));
                let db = dist2(&me, &rgb_to_lab(lb[0], lb[1], lb[2]));
                da.total_cmp(&db)
            })
            .expect("au moins deux calques");
        self.merge(i, nearest_other)
    }

    /// Déplace le calque `from` à la position `to` (ordre des passages).
    pub fn move_layer(&mut self, from: usize, to: usize) -> Result<(), String> {
        let n = self.layers.len();
        if from >= n || to >= n {
            return Err("calque invalide".into());
        }
        if from == to {
            return Ok(());
        }
        let mut order: Vec<usize> = (0..n).collect();
        let moved = order.remove(from);
        order.insert(to, moved);
        // order[nouvelle position] = ancien index
        let mut remap = [NONE; 256];
        for (new_pos, &old) in order.iter().enumerate() {
            remap[old] = new_pos as u8;
        }
        self.remap_labels(&remap);
        self.layers = order.iter().map(|&old| self.layers[old].clone()).collect();
        Ok(())
    }

    /// Calque `i` seul : couleur unie sur fond transparent.
    pub fn layer_image(&self, i: usize) -> RgbaImage {
        let mut visible = vec![false; self.layers.len()];
        visible[i] = true;
        self.composite(&visible, None)
    }

    /// Superposition des calques visibles, sur fond transparent ou sur la couleur du support.
    pub fn composite(&self, visible: &[bool], support: Option<[u8; 3]>) -> RgbaImage {
        let colors: Vec<Option<[u8; 4]>> = self
            .layers
            .iter()
            .zip(visible)
            .map(|(l, &v)| v.then_some([l.color[0], l.color[1], l.color[2], 255]))
            .collect();
        let bg = support.map_or([0, 0, 0, 0], |[r, g, b]| [r, g, b, 255]);
        let mut buf = vec![0u8; self.labels.len() * 4];
        buf.par_chunks_exact_mut(4).zip(&self.labels).for_each(|(px, &l)| match colors.get(l as usize) {
            Some(Some(c)) => px.copy_from_slice(c),
            _ => px.copy_from_slice(&bg),
        });
        RgbaImage::from_raw(self.width, self.height, buf).expect("taille cohérente")
    }

    /// Bande de 64 px par couleur, dans l'ordre des calques.
    pub fn palette_image(&self) -> RgbaImage {
        let sw = 64;
        let mut pal = RgbaImage::new(sw * self.layers.len().max(1) as u32, sw);
        for (x, _, px) in pal.enumerate_pixels_mut() {
            if let Some(l) = self.layers.get((x / sw) as usize) {
                let [r, g, b] = l.color;
                *px = Rgba([r, g, b, 255]);
            }
        }
        pal
    }

    pub fn layer_file_name(&self, i: usize) -> String {
        format!("calque_{:02}_{}.png", i + 1, self.layers[i].hex())
    }

    /// Liste des encres (fichier `encres.txt`).
    pub fn inks_text(&self) -> String {
        let mut s = String::from("Passage\tNom\tCouleur\tSurface\n");
        for (i, l) in self.layers.iter().enumerate() {
            s.push_str(&format!("{}\t{}\t#{}\t{:.1} %\n", i + 1, l.name, l.hex(), 100.0 * l.fraction));
        }
        s
    }

    /// Écrit dans `dir` :
    /// - `apercu.png`, `palette.png`, `encres.txt` ;
    /// - `calques/` : un PNG en couleur par calque (fond transparent) ;
    /// - `films/` : un film noir sur blanc par calque, si `films` est fourni.
    pub fn save(&self, dir: &Path, films: Option<&films::FilmOptions>) -> Result<Vec<PathBuf>, String> {
        // Vérifie la mise en page avant d'écrire quoi que ce soit.
        let layout = films.map(|f| f.layout(self.width, self.height)).transpose()?;

        let calques = dir.join("calques");
        fs::create_dir_all(&calques).map_err(|e| format!("{}: {e}", calques.display()))?;
        let n = self.layers.len();
        let mut written: Vec<PathBuf> = (0..n + 2)
            .into_par_iter()
            .map(|i| {
                let (path, img) = match i {
                    i if i < n => (calques.join(self.layer_file_name(i)), self.layer_image(i)),
                    i if i == n => (dir.join("apercu.png"), self.composite(&vec![true; n], None)),
                    _ => (dir.join("palette.png"), self.palette_image()),
                };
                img.save(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                Ok(path)
            })
            .collect::<Result<_, String>>()?;

        let inks = dir.join("encres.txt");
        fs::write(&inks, self.inks_text()).map_err(|e| format!("{}: {e}", inks.display()))?;
        written.push(inks);

        if let (Some(opts), Some(layout)) = (films, layout) {
            let films_dir = dir.join("films");
            fs::create_dir_all(&films_dir).map_err(|e| format!("{}: {e}", films_dir.display()))?;
            let paths: Vec<PathBuf> = (0..n)
                .into_par_iter()
                .map(|i| {
                    let path = films_dir.join(films::film_file_name(self, i));
                    let film = films::render_film(self, i, opts, &layout);
                    films::save_png_dpi(&film, opts.dpi, &path)?;
                    Ok(path)
                })
                .collect::<Result<_, String>>()?;
            written.extend(paths);
        }
        Ok(written)
    }
}

// ---------------------------------------------------------------- k-means

pub(crate) type Lab = [f32; 3];

pub(crate) fn dist2(a: &Lab, b: &Lab) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

fn nearest(centers: &[Lab], c: &Lab) -> (usize, f32) {
    let mut best = (0, f32::INFINITY);
    for (i, z) in centers.iter().enumerate() {
        let d = dist2(z, c);
        if d < best.1 {
            best = (i, d);
        }
    }
    best
}

/// k-means++ : chaque nouveau centre est tiré avec une probabilité
/// proportionnelle à sa distance² au centre existant le plus proche.
fn init_plus_plus(data: &[Lab], k: usize, rng: &mut XorShift) -> Vec<Lab> {
    let mut centers = vec![data[rng.below(data.len())]];
    let mut d: Vec<f32> = data.par_iter().map(|p| dist2(p, &centers[0])).collect();
    while centers.len() < k {
        let sum: f64 = d.iter().map(|&x| x as f64).sum();
        if sum == 0.0 {
            break; // moins de couleurs distinctes que k
        }
        let mut target = rng.unit() * sum;
        let mut pick = data.len() - 1;
        for (i, &x) in d.iter().enumerate() {
            target -= x as f64;
            if target <= 0.0 {
                pick = i;
                break;
            }
        }
        let c = data[pick];
        centers.push(c);
        d.par_iter_mut().zip(data).for_each(|(di, p)| *di = di.min(dist2(p, &c)));
    }
    centers
}

fn kmeans(data: &[Lab], k: usize, iterations: usize, rng: &mut XorShift) -> Vec<Lab> {
    let mut centers = init_plus_plus(data, k, rng);
    let k = centers.len();
    for _ in 0..iterations {
        // Somme et effectif par centre, calculés en parallèle.
        let (sums, counts) = data
            .par_iter()
            .fold(
                || (vec![[0f64; 3]; k], vec![0usize; k]),
                |(mut s, mut n), p| {
                    let i = nearest(&centers, p).0;
                    for j in 0..3 {
                        s[i][j] += p[j] as f64;
                    }
                    n[i] += 1;
                    (s, n)
                },
            )
            .reduce(
                || (vec![[0f64; 3]; k], vec![0usize; k]),
                |(mut s, mut n), (s2, n2)| {
                    for i in 0..k {
                        for j in 0..3 {
                            s[i][j] += s2[i][j];
                        }
                        n[i] += n2[i];
                    }
                    (s, n)
                },
            );
        let mut moved = 0f32;
        for i in 0..k {
            if counts[i] == 0 {
                continue; // centre orphelin : on le laisse en place
            }
            let n = counts[i] as f64;
            let new = [(sums[i][0] / n) as f32, (sums[i][1] / n) as f32, (sums[i][2] / n) as f32];
            moved = moved.max(dist2(&new, &centers[i]));
            centers[i] = new;
        }
        if moved < 1e-4 {
            break;
        }
    }
    centers
}

// ---------------------------------------------------------- couleurs sRGB ↔ Lab (D65)

const WHITE: [f32; 3] = [0.95047, 1.0, 1.08883];

fn srgb_to_linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let v = if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (v * 255.0).round() as u8
}

pub(crate) fn rgb_to_lab(r: u8, g: u8, b: u8) -> Lab {
    let (r, g, b) = (srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b));
    let x = 0.4124 * r + 0.3576 * g + 0.1805 * b;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = 0.0193 * r + 0.1192 * g + 0.9505 * b;
    let f = |t: f32| if t > 0.008856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
    let (fx, fy, fz) = (f(x / WHITE[0]), f(y / WHITE[1]), f(z / WHITE[2]));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn lab_to_rgb(lab: &Lab) -> [u8; 3] {
    let fy = (lab[0] + 16.0) / 116.0;
    let fx = fy + lab[1] / 500.0;
    let fz = fy - lab[2] / 200.0;
    let inv = |t: f32| if t.powi(3) > 0.008856 { t.powi(3) } else { (t - 16.0 / 116.0) / 7.787 };
    let (x, y, z) = (inv(fx) * WHITE[0], inv(fy) * WHITE[1], inv(fz) * WHITE[2]);
    let r = 3.2406 * x - 1.5372 * y - 0.4986 * z;
    let g = -0.9689 * x + 1.8758 * y + 0.0415 * z;
    let b = 0.0557 * x - 0.2040 * y + 1.0570 * z;
    [linear_to_srgb(r), linear_to_srgb(g), linear_to_srgb(b)]
}

/// Lit une couleur « #rrggbb » ou « rrggbb ».
pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let v = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([v(0)?, v(2)?, v(4)?])
}

// ---------------------------------------------------------- PRNG minimal

struct XorShift(u64);

impl XorShift {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

// ---------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    /// Image 30×10 : trois bandes rouge / vert / bleu, opaques.
    fn three_bands() -> RgbaImage {
        RgbaImage::from_fn(30, 10, |x, _| match x / 10 {
            0 => Rgba([220, 30, 30, 255]),
            1 => Rgba([30, 200, 30, 255]),
            _ => Rgba([30, 30, 220, 255]),
        })
    }

    #[test]
    fn transparent_png_three_colors_gives_three_layers() {
        // Bandes colorées au centre, bord transparent.
        let img = RgbaImage::from_fn(40, 20, |x, y| {
            if !(5..35).contains(&x) || !(5..15).contains(&y) {
                Rgba([0, 0, 0, 0])
            } else {
                match (x - 5) / 10 {
                    0 => Rgba([220, 30, 30, 255]),
                    1 => Rgba([30, 200, 30, 255]),
                    _ => Rgba([30, 30, 220, 255]),
                }
            }
        });
        let d = decompose(&img, &Options { colors: 3, ..Default::default() }).unwrap();
        assert_eq!(d.layers.len(), 3);
        assert_eq!(d.label_at(0, 0), None);
        assert_eq!(d.layers.iter().map(|l| l.count).sum::<usize>(), 300);
    }

    #[test]
    fn asking_more_colors_than_present_keeps_only_real_ones() {
        let d = decompose(&three_bands(), &Options { colors: 8, ..Default::default() }).unwrap();
        assert_eq!(d.layers.len(), 3);
    }

    #[test]
    fn ignored_background_produces_no_layer() {
        let img = RgbaImage::from_fn(20, 20, |x, y| {
            if (5..15).contains(&x) && (5..15).contains(&y) { Rgba([200, 20, 20, 255]) } else { Rgba([255, 255, 255, 255]) }
        });
        let opts = Options { colors: 2, ignore_color: Some([250, 250, 250]), ..Default::default() };
        let d = decompose(&img, &opts).unwrap();
        assert_eq!(d.layers.len(), 1);
        assert_eq!(d.label_at(0, 0), None);
        assert_eq!(d.label_at(10, 10), Some(0));
    }

    #[test]
    fn same_settings_same_result() {
        let img = RgbaImage::from_fn(50, 50, |x, y| Rgba([(x * 5) as u8, (y * 5) as u8, ((x + y) * 2) as u8, 255]));
        let a = decompose(&img, &Options::default()).unwrap();
        let b = decompose(&img, &Options::default()).unwrap();
        assert_eq!(a.labels, b.labels);
        assert_eq!(a.layers.iter().map(|l| l.color).collect::<Vec<_>>(), b.layers.iter().map(|l| l.color).collect::<Vec<_>>());
    }

    #[test]
    fn composite_covers_every_inked_pixel_once() {
        let img = three_bands();
        let d = decompose(&img, &Options { colors: 3, ..Default::default() }).unwrap();
        let comp = d.composite(&[true; 3], None);
        assert!(comp.pixels().all(|p| p[3] == 255));
        let sum: usize = d.layers.iter().map(|l| l.count).sum();
        assert_eq!(sum, 300);
    }

    #[test]
    fn merge_and_delete() {
        let mut d = decompose(&three_bands(), &Options { colors: 3, ..Default::default() }).unwrap();
        let before = d.clone();
        d.merge(2, 0).unwrap();
        assert_eq!(d.layers.len(), 2);
        assert_eq!(d.layers.iter().map(|l| l.count).sum::<usize>(), 300);
        d.delete(1).unwrap();
        assert_eq!(d.layers.len(), 1);
        assert_eq!(d.layers[0].count, 300);
        assert!(d.delete(0).is_err());
        // L'état d'avant n'a pas bougé (base de l'annulation).
        assert_eq!(before.layers.len(), 3);
    }

    #[test]
    fn move_layer_keeps_pixels_with_their_color() {
        let mut d = decompose(&three_bands(), &Options { colors: 3, ..Default::default() }).unwrap();
        let color_at = |d: &Decomposition, x| d.layers[d.label_at(x, 0).unwrap()].color;
        let before: Vec<_> = (0..30).map(|x| color_at(&d, x)).collect();
        d.move_layer(0, 2).unwrap();
        let after: Vec<_> = (0..30).map(|x| color_at(&d, x)).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn parse_hex_works() {
        assert_eq!(parse_hex("#ff8000"), Some([255, 128, 0]));
        assert_eq!(parse_hex("FF8000"), Some([255, 128, 0]));
        assert_eq!(parse_hex("xyz"), None);
    }
}

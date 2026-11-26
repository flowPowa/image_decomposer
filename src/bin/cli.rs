//! Version ligne de commande.

use std::path::PathBuf;

use clap::{Parser, ValueEnum};
use image_decomposition::films::{FilmOptions, PageFormat};
use image_decomposition::nettoyage::{self, SpeckMode};
use image_decomposition::{MAX_COLORS, MIN_COLORS, Options, decompose, parse_hex};

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    A4,
    A3,
    /// Taille libre : voir --largeur-page et --hauteur-page
    Libre,
}

#[derive(Clone, Copy, ValueEnum)]
enum Isoles {
    /// Les petits groupes prennent la couleur majoritaire autour d'eux
    Reaffecter,
    /// Les petits groupes sont supprimés
    Supprimer,
}

#[derive(Parser)]
#[command(about = "Décompose une image en calques de couleur et prépare les films de sérigraphie")]
struct Args {
    /// Image source (png, jpg, webp, bmp, gif, tiff)
    input: PathBuf,

    /// Nombre de couleurs / calques (2-64)
    #[arg(short = 'k', long, default_value_t = 6)]
    colors: usize,

    /// Dossier de sortie
    #[arg(short, long, default_value = "calques")]
    output: PathBuf,

    /// Couleur de fond à ignorer, ex. ffffff
    #[arg(long = "ignorer-fond", value_name = "RRGGBB")]
    ignore: Option<String>,

    /// Tolérance pour le fond ignoré (écart de couleur ΔE)
    #[arg(long = "tolerance-fond", default_value_t = 12.0)]
    tolerance: f32,

    /// Taille max (en pixels) des groupes isolés à traiter (0 = aucun)
    #[arg(long = "isoles", default_value_t = 0)]
    specks: usize,

    /// Traitement des groupes isolés
    #[arg(long = "isoles-mode", value_enum, default_value_t = Isoles::Reaffecter)]
    speck_mode: Isoles,

    /// Taille max (en pixels) des trous à boucher dans tous les calques (0 = aucun)
    #[arg(long = "trous", default_value_t = 0)]
    holes: usize,

    /// Ne pas produire les films (seulement les calques en couleur)
    #[arg(long = "sans-films")]
    no_films: bool,

    /// Format de page des films
    #[arg(long, value_enum, default_value_t = Format::A4)]
    format: Format,

    /// Largeur de page en cm (format libre)
    #[arg(long = "largeur-page", default_value_t = 21.0)]
    page_width: f32,

    /// Hauteur de page en cm (format libre)
    #[arg(long = "hauteur-page", default_value_t = 29.7)]
    page_height: f32,

    /// Page en paysage
    #[arg(long)]
    paysage: bool,

    /// Résolution des films en points par pouce
    #[arg(long, default_value_t = 300)]
    dpi: u32,

    /// Largeur du visuel en cm (par défaut : le plus grand possible)
    #[arg(long = "largeur-visuel")]
    visual_width: Option<f32>,

    /// Films inversés gauche-droite
    #[arg(long)]
    miroir: bool,

    /// Pas de seconde hirondelle en haut à droite
    #[arg(long = "une-hirondelle")]
    one_mark: bool,

    /// Nombre maximal d'itérations du k-means
    #[arg(long, default_value_t = 50)]
    iterations: usize,

    /// Nombre max de pixels échantillonnés pour apprendre la palette (0 = tous)
    #[arg(long, default_value_t = 200_000)]
    sample: usize,

    /// Graine du générateur aléatoire (résultat reproductible)
    #[arg(long, default_value_t = 42)]
    seed: u64,

    /// Seuil d'alpha en dessous duquel un pixel est ignoré (0-255)
    #[arg(long, default_value_t = 128)]
    alpha_threshold: u8,
}

fn main() {
    if let Err(e) = run(Args::parse()) {
        eprintln!("Erreur : {e}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<(), String> {
    if args.colors < MIN_COLORS || args.colors > MAX_COLORS {
        return Err(format!("-k doit être entre {MIN_COLORS} et {MAX_COLORS}"));
    }
    let ignore_color = match &args.ignore {
        Some(s) => Some(parse_hex(s).ok_or_else(|| format!("couleur invalide : {s} (attendu : RRGGBB)"))?),
        None => None,
    };
    let films = (!args.no_films).then_some(FilmOptions {
        format: match args.format {
            Format::A4 => PageFormat::A4,
            Format::A3 => PageFormat::A3,
            Format::Libre => PageFormat::Custom { width_cm: args.page_width, height_cm: args.page_height },
        },
        landscape: args.paysage,
        dpi: args.dpi,
        mirror: args.miroir,
        second_mark: !args.one_mark,
        visual_width_cm: args.visual_width,
    });

    let img = image::open(&args.input)
        .map_err(|e| format!("{}: {e}", args.input.display()))?
        .to_rgba8();
    if let Some(f) = &films {
        f.layout(img.width(), img.height())?; // erreur de mise en page avant tout calcul
    }
    let opts = Options {
        colors: args.colors,
        iterations: args.iterations,
        sample: args.sample,
        seed: args.seed,
        alpha_threshold: args.alpha_threshold,
        ignore_color,
        ignore_tolerance: args.tolerance,
    };
    let mut d = decompose(&img, &opts)?;
    if args.specks > 0 {
        let mode = match args.speck_mode {
            Isoles::Reaffecter => SpeckMode::Reassign,
            Isoles::Supprimer => SpeckMode::Remove,
        };
        let n = nettoyage::clean_specks(&mut d, args.specks, mode);
        println!("Pixels isolés traités : {n}");
    }
    if args.holes > 0 {
        let fills = nettoyage::find_holes(&d, args.holes, &vec![true; d.layers.len()]);
        let n = nettoyage::apply_fills(&mut d, &fills);
        println!("Pixels de trous bouchés : {n}");
    }
    d.save(&args.output, films.as_ref())?;

    println!("{} → {} calques dans {}", args.input.display(), d.layers.len(), args.output.display());
    for (i, l) in d.layers.iter().enumerate() {
        println!("  {:>2}. #{}  {:>5.1} %  {}", i + 1, l.hex(), 100.0 * l.fraction, l.name);
    }
    if let Some(f) = &films {
        let layout = f.layout(d.width, d.height)?;
        println!("  Films : {}", f.describe(&layout));
    }
    println!("  + apercu.png, palette.png, encres.txt");
    Ok(())
}

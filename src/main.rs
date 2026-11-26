//! Interface graphique.
#![cfg_attr(windows, windows_subsystem = "windows")] // pas de console sous Windows

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Color32, RichText, Sense, TextureHandle, TextureOptions, load::SizedTexture};
use image::RgbaImage;
use image::imageops::{self, FilterType};
use image_decomposition::films::{FilmOptions, PageFormat};
use image_decomposition::nettoyage::{self, Fill, SpeckMode};
use image_decomposition::{Decomposition, MAX_COLORS, MIN_COLORS, Options, decompose, parse_hex};

/// Taille max (en px) des textures affichées : au-delà, on affiche une version réduite.
const MAX_DISPLAY: u32 = 4096;
/// Nombre maximal d'étapes d'annulation conservées.
const MAX_UNDO: usize = 30;
/// Couleur de surlignage des trous bouchés dans l'aperçu.
const HIGHLIGHT: [u8; 4] = [255, 0, 255, 255];

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Décomposition en calques — films de sérigraphie")
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([760.0, 480.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "image_decomposition",
        options,
        Box::new(|cc| {
            let mut app = App::default();
            settings::load(&mut app);
            // Image passée en argument (ou glissée sur l'exécutable sous Windows).
            if let Some(p) = std::env::args_os().nth(1) {
                app.open(&cc.egui_ctx, PathBuf::from(p));
            }
            Ok(Box::new(app))
        }),
    )
}

/// Retouche à appliquer sur la décomposition.
type EditFn = Box<dyn FnOnce(&mut Decomposition) -> Result<(), String>>;

/// Résultat d'une tâche de fond.
enum Done {
    Loaded(PathBuf, Result<RgbaImage, String>),
    Decomposed(Result<Decomposition, String>),
    /// Retouche longue (nettoyage, trous) : nouvel état + message.
    Edited(Result<(Decomposition, String), String>),
    HolesFound(Vec<Fill>),
    Saved(Result<(PathBuf, usize), String>),
}

#[derive(PartialEq, Clone, Copy)]
enum View {
    Original,
    Layers,
}

#[derive(PartialEq, Clone, Copy)]
enum FormatChoice {
    A4,
    A3,
    Custom,
}

struct App {
    opts: Options,
    // Fond et support
    ignore_bg: bool,
    bg_color: [u8; 3],
    picking: bool,
    support: [u8; 3],
    // Nettoyage
    speck_size: usize,
    speck_mode: SpeckMode,
    hole_size: usize,
    hole_layers: Vec<bool>,
    hole_preview: Option<Vec<Fill>>,
    // Films
    format: FormatChoice,
    custom_w: f32,
    custom_h: f32,
    landscape: bool,
    dpi: u32,
    mirror: bool,
    second_mark: bool,
    auto_width: bool,
    visual_w: f32,
    // État
    path: Option<PathBuf>,
    source: Option<Arc<RgbaImage>>,
    original_tex: Option<TextureHandle>,
    result: Option<Arc<Decomposition>>,
    undo: Vec<Arc<Decomposition>>,
    redo: Vec<Arc<Decomposition>>,
    visible: Vec<bool>,
    result_tex: Option<TextureHandle>,
    result_dirty: bool,
    view: View,
    job: Option<(String, Receiver<Done>)>,
    status: Result<String, String>,
    saved_settings: String,
}

impl Default for App {
    fn default() -> Self {
        let f = FilmOptions::default();
        Self {
            opts: Options::default(),
            ignore_bg: false,
            bg_color: [255, 255, 255],
            picking: false,
            support: [255, 255, 255],
            speck_size: 4,
            speck_mode: SpeckMode::Reassign,
            hole_size: 20,
            hole_layers: Vec::new(),
            hole_preview: None,
            format: FormatChoice::A4,
            custom_w: 21.0,
            custom_h: 29.7,
            landscape: f.landscape,
            dpi: f.dpi,
            mirror: f.mirror,
            second_mark: f.second_mark,
            auto_width: true,
            visual_w: 15.0,
            path: None,
            source: None,
            original_tex: None,
            result: None,
            undo: Vec::new(),
            redo: Vec::new(),
            visible: Vec::new(),
            result_tex: None,
            result_dirty: false,
            view: View::Layers,
            job: None,
            status: Ok("Ouvrez une image ou glissez-la dans la fenêtre.".into()),
            saved_settings: String::new(),
        }
    }
}

impl App {
    fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn film_options(&self) -> FilmOptions {
        FilmOptions {
            format: match self.format {
                FormatChoice::A4 => PageFormat::A4,
                FormatChoice::A3 => PageFormat::A3,
                FormatChoice::Custom => PageFormat::Custom { width_cm: self.custom_w, height_cm: self.custom_h },
            },
            landscape: self.landscape,
            dpi: self.dpi,
            mirror: self.mirror,
            second_mark: self.second_mark,
            visual_width_cm: (!self.auto_width).then_some(self.visual_w),
        }
    }

    /// Lance `work` dans un thread ; le résultat arrive via `poll_job`.
    fn spawn(&mut self, ctx: &egui::Context, label: &str, work: impl FnOnce() -> Done + Send + 'static) {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
        self.job = Some((label.to_string(), rx));
    }

    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.busy() {
            return;
        }
        self.spawn(ctx, "Chargement…", move || {
            let img = image::open(&path).map(|i| i.to_rgba8()).map_err(|e| e.to_string());
            Done::Loaded(path, img)
        });
    }

    fn run_decomposition(&mut self, ctx: &egui::Context) {
        let Some(src) = self.source.clone() else { return };
        if self.busy() {
            return;
        }
        let mut opts = self.opts.clone();
        opts.ignore_color = self.ignore_bg.then_some(self.bg_color);
        self.spawn(ctx, "Décomposition…", move || Done::Decomposed(decompose(&src, &opts)));
    }

    /// Remplace le résultat par un nouvel état, en gardant l'ancien pour « Annuler ».
    fn commit(&mut self, new: Decomposition) {
        if let Some(old) = self.result.take() {
            self.undo.push(old);
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.set_result(Arc::new(new));
    }

    fn set_result(&mut self, d: Arc<Decomposition>) {
        let n = d.layers.len();
        if self.visible.len() != n {
            self.visible = vec![true; n];
        }
        if self.hole_layers.len() != n {
            self.hole_layers = vec![true; n];
        }
        self.result = Some(d);
        self.hole_preview = None;
        self.result_dirty = true;
    }

    /// Retouche rapide, faite tout de suite.
    fn edit(&mut self, f: impl FnOnce(&mut Decomposition) -> Result<(), String>) {
        let Some(cur) = &self.result else { return };
        let mut new = (**cur).clone();
        match f(&mut new) {
            Ok(()) => self.commit(new),
            Err(e) => self.status = Err(e),
        }
    }

    fn undo(&mut self) {
        if self.busy() {
            return;
        }
        if let Some(prev) = self.undo.pop() {
            if let Some(cur) = self.result.take() {
                self.redo.push(cur);
            }
            self.visible.clear();
            self.set_result(prev);
            self.status = Ok("Action annulée.".into());
        }
    }

    fn redo(&mut self) {
        if self.busy() {
            return;
        }
        if let Some(next) = self.redo.pop() {
            if let Some(cur) = self.result.take() {
                self.undo.push(cur);
            }
            self.visible.clear();
            self.set_result(next);
            self.status = Ok("Action rétablie.".into());
        }
    }

    fn clean_specks(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.result.clone() else { return };
        let (size, mode) = (self.speck_size, self.speck_mode);
        self.spawn(ctx, "Nettoyage…", move || {
            let mut d = (*cur).clone();
            let n = nettoyage::clean_specks(&mut d, size, mode);
            Done::Edited(Ok((d, format!("{n} pixels isolés traités."))))
        });
    }

    fn find_holes(&mut self, ctx: &egui::Context) {
        let Some(cur) = self.result.clone() else { return };
        let (size, layers) = (self.hole_size, self.hole_layers.clone());
        self.spawn(ctx, "Recherche des trous…", move || Done::HolesFound(nettoyage::find_holes(&cur, size, &layers)));
    }

    fn apply_holes(&mut self) {
        let Some(fills) = self.hole_preview.take() else { return };
        let n = fills.len();
        self.edit(|d| {
            nettoyage::apply_fills(d, &fills);
            Ok(())
        });
        self.status = Ok(format!("{n} pixels de trous bouchés."));
    }

    fn export(&mut self, ctx: &egui::Context) {
        let Some(result) = self.result.clone() else { return };
        let films = self.film_options();
        let mut dialog = rfd::FileDialog::new().set_title("Dossier où écrire les calques et les films");
        if let Some(parent) = self.path.as_deref().and_then(Path::parent) {
            dialog = dialog.set_directory(parent);
        }
        let Some(base) = dialog.pick_folder() else { return };
        let stem = self
            .path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".into());
        let dir = base.join(format!("{stem}_calques"));
        self.spawn(ctx, "Export…", move || Done::Saved(result.save(&dir, Some(&films)).map(|files| (dir, files.len()))));
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.job else { return };
        let Ok(done) = rx.try_recv() else { return };
        self.job = None;
        match done {
            Done::Loaded(path, Ok(img)) => {
                self.status = Ok(format!("{} × {} px", img.width(), img.height()));
                self.original_tex = Some(texture(ctx, "original", &img, FilterType::Triangle));
                self.source = Some(Arc::new(img));
                self.path = Some(path);
                self.result = None;
                self.result_tex = None;
                self.run_decomposition(ctx);
            }
            Done::Loaded(path, Err(e)) => self.status = Err(format!("{} : {e}", path.display())),
            Done::Decomposed(Ok(d)) => {
                self.status = Ok(format!("{} calques", d.layers.len()));
                // Nouvelle décomposition : l'historique repart de zéro.
                self.undo.clear();
                self.redo.clear();
                self.result = None;
                self.visible.clear();
                self.hole_layers.clear();
                self.set_result(Arc::new(d));
                self.view = View::Layers;
            }
            Done::Decomposed(Err(e)) => self.status = Err(e),
            Done::Edited(Ok((d, msg))) => {
                self.commit(d);
                self.status = Ok(msg);
            }
            Done::Edited(Err(e)) => self.status = Err(e),
            Done::HolesFound(fills) => {
                self.status = Ok(if fills.is_empty() {
                    "Aucun trou trouvé avec ce seuil.".into()
                } else {
                    format!("{} pixels à boucher, surlignés en magenta. Appliquez ou annulez.", fills.len())
                });
                self.hole_preview = (!fills.is_empty()).then_some(fills);
                self.result_dirty = true;
                self.view = View::Layers;
            }
            Done::Saved(Ok((dir, n))) => self.status = Ok(format!("{n} fichiers écrits dans {}", dir.display())),
            Done::Saved(Err(e)) => self.status = Err(e),
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let ctx = ui.ctx().clone();
            if ui.add_enabled(!self.busy(), egui::Button::new("Ouvrir une image…")).clicked()
                && let Some(p) = rfd::FileDialog::new()
                    .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff"])
                    .pick_file()
            {
                self.open(&ctx, p);
            }
            let can_export = !self.busy() && self.result.is_some() && self.layout_error().is_none();
            if ui.add_enabled(can_export, egui::Button::new("Exporter calques et films…")).clicked() {
                self.export(&ctx);
            }
            ui.separator();
            if ui.add_enabled(!self.busy() && !self.undo.is_empty(), egui::Button::new("Annuler")).on_hover_text("Ctrl+Z").clicked() {
                self.undo();
            }
            if ui.add_enabled(!self.busy() && !self.redo.is_empty(), egui::Button::new("Rétablir")).on_hover_text("Ctrl+Y").clicked() {
                self.redo();
            }
            ui.separator();
            if let Some(p) = &self.path {
                ui.label(RichText::new(p.file_name().unwrap_or_default().to_string_lossy()).strong());
            }
            match &self.job {
                Some((label, _)) => {
                    ui.spinner();
                    ui.label(label);
                }
                None => match &self.status {
                    Ok(s) => drop(ui.label(s)),
                    Err(e) => drop(ui.colored_label(Color32::from_rgb(220, 60, 60), format!("Erreur : {e}"))),
                },
            }
        });
    }

    /// Message d'erreur de mise en page des films, s'il y en a un.
    fn layout_error(&self) -> Option<String> {
        let r = self.result.as_ref()?;
        self.film_options().layout(r.width, r.height).err()
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::ScrollArea::vertical().show(ui, |ui| {
            self.section_decomposition(ui, &ctx);
            self.section_fond(ui, &ctx);
            self.section_nettoyage(ui, &ctx);
            self.section_films(ui);
            self.section_calques(ui);
        });
    }

    fn section_decomposition(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::CollapsingHeader::new(RichText::new("Décomposition").strong()).default_open(true).show(ui, |ui| {
            let slider = ui.add_enabled(
                !self.busy(),
                egui::Slider::new(&mut self.opts.colors, MIN_COLORS..=MAX_COLORS).text("couleurs").logarithmic(true),
            );
            let mut rerun = slider.drag_stopped() || (slider.changed() && !slider.dragged());
            egui::CollapsingHeader::new("Avancé").show(ui, |ui| {
                ui.add_enabled_ui(!self.busy(), |ui| {
                    ui.add(egui::Slider::new(&mut self.opts.iterations, 1..=200).text("itérations max"));
                    ui.add(egui::Slider::new(&mut self.opts.sample, 10_000..=2_000_000).logarithmic(true).text("échantillon (px)"));
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.opts.seed));
                        ui.label("graine");
                        if ui.button("aléatoire").on_hover_text("Nouvelle graine").clicked() {
                            self.opts.seed = self.opts.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) >> 16;
                            rerun = true;
                        }
                    });
                    ui.add(egui::Slider::new(&mut self.opts.alpha_threshold, 0..=255).text("seuil alpha"));
                });
            });
            let can_run = !self.busy() && self.source.is_some();
            if ui.add_enabled(can_run, egui::Button::new("Décomposer")).on_hover_text("Recalcule les calques (efface l'historique)").clicked() {
                rerun = true;
            }
            if rerun {
                self.run_decomposition(ctx);
            }
        });
    }

    fn section_fond(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::CollapsingHeader::new(RichText::new("Fond et support").strong()).default_open(true).show(ui, |ui| {
            ui.add_enabled_ui(!self.busy(), |ui| {
                ui.horizontal(|ui| {
                    ui.color_edit_button_srgb(&mut self.support);
                    ui.label("couleur du support (aperçu)");
                })
                .response
                .on_hover_text("Papier, t-shirt… : sert seulement à l'aperçu.");
                let mut rerun = false;
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut self.ignore_bg, "ignorer le fond").changed() {
                        rerun = true;
                    }
                    if ui.color_edit_button_srgb(&mut self.bg_color).changed() && self.ignore_bg {
                        rerun = true;
                    }
                    let label = if self.picking { "cliquez sur l'original…" } else { "pipette" };
                    if ui.add_enabled(self.source.is_some(), egui::Button::new(label).selected(self.picking)).clicked() {
                        self.picking = !self.picking;
                        if self.picking {
                            self.view = View::Original;
                        }
                    }
                });
                let tol = ui.add_enabled(self.ignore_bg, egui::Slider::new(&mut self.opts.ignore_tolerance, 0.0..=50.0).text("tolérance"));
                if tol.drag_stopped() || (tol.changed() && !tol.dragged()) {
                    rerun = true;
                }
                if rerun {
                    self.run_decomposition(ctx);
                }
            });
        });
    }

    fn section_nettoyage(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::CollapsingHeader::new(RichText::new("Nettoyage").strong()).default_open(true).show(ui, |ui| {
            let ready = !self.busy() && self.result.is_some();
            ui.label("Pixels isolés");
            ui.add(egui::Slider::new(&mut self.speck_size, 1..=500).logarithmic(true).text("px max par groupe"));
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.speck_mode, SpeckMode::Reassign, "couleur voisine");
                ui.radio_value(&mut self.speck_mode, SpeckMode::Remove, "supprimer");
            });
            if ui.add_enabled(ready, egui::Button::new("Nettoyer les pixels isolés")).clicked() {
                self.clean_specks(ctx);
            }
            ui.separator();
            ui.label("Trous");
            ui.add(egui::Slider::new(&mut self.hole_size, 1..=5000).logarithmic(true).text("px max par trou"));
            ui.label(RichText::new("Calques à boucher : cochés dans la liste « Calques » (colonne T).").weak().small());
            ui.horizontal(|ui| {
                if self.hole_preview.is_none() {
                    if ui.add_enabled(ready, egui::Button::new("Chercher les trous")).clicked() {
                        self.find_holes(ctx);
                    }
                } else {
                    if ui.add_enabled(!self.busy(), egui::Button::new("Boucher")).clicked() {
                        self.apply_holes();
                    }
                    if ui.button("Annuler l'aperçu").clicked() {
                        self.hole_preview = None;
                        self.result_dirty = true;
                        self.status = Ok("Aperçu des trous annulé.".into());
                    }
                }
            });
        });
    }

    fn section_films(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(RichText::new("Films").strong()).default_open(true).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.format, FormatChoice::A4, "A4");
                ui.selectable_value(&mut self.format, FormatChoice::A3, "A3");
                ui.selectable_value(&mut self.format, FormatChoice::Custom, "Libre");
                ui.separator();
                ui.checkbox(&mut self.landscape, "paysage");
            });
            if self.format == FormatChoice::Custom {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.custom_w).range(4.0..=200.0).speed(0.1).suffix(" cm"));
                    ui.label("×");
                    ui.add(egui::DragValue::new(&mut self.custom_h).range(4.0..=200.0).speed(0.1).suffix(" cm"));
                });
            }
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut self.dpi).range(50..=2400).speed(5).suffix(" ppp"));
                ui.label("résolution (points par pouce)");
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.auto_width, "visuel le plus grand possible");
            });
            if !self.auto_width {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.visual_w).range(0.5..=200.0).speed(0.1).suffix(" cm"));
                    ui.label("largeur du visuel");
                });
            }
            ui.checkbox(&mut self.mirror, "miroir (inversé gauche-droite)");
            ui.checkbox(&mut self.second_mark, "seconde hirondelle en haut à droite");
            if let Some(r) = &self.result {
                let f = self.film_options();
                match f.layout(r.width, r.height) {
                    Ok(l) => drop(ui.label(RichText::new(f.describe(&l)).weak().small())),
                    Err(e) => drop(ui.colored_label(Color32::from_rgb(220, 60, 60), e)),
                }
            }
        });
    }

    fn section_calques(&mut self, ui: &mut egui::Ui) {
        let editable = !self.busy();
        let Some(result) = self.result.clone() else { return };
        egui::CollapsingHeader::new(RichText::new("Calques (ordre des passages)").strong()).default_open(true).show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.small_button("tous").clicked() {
                    self.visible.fill(true);
                    self.result_dirty = true;
                }
                if ui.small_button("aucun").clicked() {
                    self.visible.fill(false);
                    self.result_dirty = true;
                }
            });
            ui.label(RichText::new("V : visible · T : trous à boucher · pastille : changer la couleur").weak().small());
            let n = result.layers.len();
            let mut action: Option<EditFn> = None;
            for i in 0..n {
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut self.visible[i], "").on_hover_text("Visible dans l'aperçu").changed() {
                        self.result_dirty = true;
                    }
                    ui.checkbox(&mut self.hole_layers[i], "").on_hover_text("Boucher les trous de ce calque");
                    ui.label(format!("{}.", i + 1));
                    let mut color = result.layers[i].color;
                    if ui.add_enabled_ui(editable, |ui| ui.color_edit_button_srgb(&mut color)).inner.changed()
                        && let Some(r) = &mut self.result
                    {
                        Arc::make_mut(r).layers[i].color = color;
                        self.result_dirty = true;
                    }
                    let mut name = result.layers[i].name.clone();
                    let edit = ui.add_enabled(editable, egui::TextEdit::singleline(&mut name).desired_width(96.0));
                    if edit.changed()
                        && let Some(r) = &mut self.result
                    {
                        Arc::make_mut(r).layers[i].name = name;
                    }
                    ui.label(format!("{:5.1} %", 100.0 * result.layers[i].fraction));
                });
                ui.horizontal(|ui| {
                    ui.add_space(52.0);
                    ui.monospace(format!("#{}", result.layers[i].hex()));
                    if ui.small_button("solo").on_hover_text("N'afficher que ce calque").clicked() {
                        self.visible.iter_mut().enumerate().for_each(|(j, v)| *v = j == i);
                        self.result_dirty = true;
                        self.view = View::Layers;
                    }
                    ui.add_enabled_ui(editable, |ui| {
                        if ui.add_enabled(i > 0, egui::Button::new(RichText::new("↑").monospace()).small()).on_hover_text("Passer plus tôt").clicked() {
                            action = Some(Box::new(move |d| d.move_layer(i, i - 1)));
                        }
                        if ui.add_enabled(i + 1 < n, egui::Button::new(RichText::new("↓").monospace()).small()).on_hover_text("Passer plus tard").clicked() {
                            action = Some(Box::new(move |d| d.move_layer(i, i + 1)));
                        }
                        egui::ComboBox::from_id_salt(("fusion", i)).selected_text("fusionner").width(84.0).show_ui(ui, |ui| {
                            for j in (0..n).filter(|&j| j != i) {
                                let label = format!("dans {}. {}", j + 1, result.layers[j].name);
                                if ui.selectable_label(false, label).clicked() {
                                    action = Some(Box::new(move |d| d.merge(i, j)));
                                }
                            }
                        });
                        if ui
                            .add_enabled(n > 1, egui::Button::new("×").small())
                            .on_hover_text("Supprimer : les pixels vont à la couleur la plus proche")
                            .clicked()
                        {
                            action = Some(Box::new(move |d| d.delete(i)));
                        }
                    });
                });
            }
            if let Some(a) = action {
                self.visible.clear(); // le nombre ou l'ordre des calques change
                self.hole_layers.clear();
                self.edit(a);
            }
        });
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        if self.source.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Glissez une image ici\nou cliquez sur « Ouvrir une image… »").size(20.0).weak());
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.view, View::Original, "Original");
            ui.add_enabled_ui(self.result.is_some(), |ui| {
                ui.selectable_value(&mut self.view, View::Layers, "Calques");
            });
            if self.picking {
                ui.label(RichText::new("Pipette : cliquez sur la couleur de fond à ignorer.").strong());
            }
        });
        ui.separator();

        if self.result_dirty
            && let Some(r) = &self.result
        {
            let mut img = r.composite(&self.visible, Some(self.support));
            if let Some(fills) = &self.hole_preview {
                let raw: &mut [u8] = &mut img;
                for &(p, _) in fills {
                    raw[p as usize * 4..][..4].copy_from_slice(&HIGHLIGHT);
                }
            }
            self.result_tex = Some(texture(ui.ctx(), "result", &img, FilterType::Nearest));
            self.result_dirty = false;
        }
        let tex = match self.view {
            View::Layers => self.result_tex.as_ref().or(self.original_tex.as_ref()),
            View::Original => self.original_tex.as_ref(),
        };
        let Some(tex) = tex else { return };
        // Image ajustée à la zone disponible, centrée.
        let avail = ui.available_rect_before_wrap();
        let size = tex.size_vec2();
        let scale = (avail.width() / size.x).min(avail.height() / size.y);
        let rect = egui::Rect::from_center_size(avail.center(), size * scale);
        if self.view == View::Original {
            paint_checker(ui.painter(), rect);
        }
        let response = ui.put(
            rect,
            egui::Image::from_texture(SizedTexture::from_handle(tex)).fit_to_exact_size(rect.size()).sense(Sense::click()),
        );
        if self.picking
            && self.view == View::Original
            && response.clicked()
            && let (Some(pos), Some(src)) = (response.interact_pointer_pos(), self.source.clone())
        {
            let fx = ((pos.x - rect.min.x) / rect.width()).clamp(0.0, 0.9999);
            let fy = ((pos.y - rect.min.y) / rect.height()).clamp(0.0, 0.9999);
            let (x, y) = ((fx * src.width() as f32) as u32, (fy * src.height() as f32) as u32);
            let p = src.get_pixel(x, y);
            self.bg_color = [p[0], p[1], p[2]];
            self.ignore_bg = true;
            self.picking = false;
            self.status = Ok(format!("Fond ignoré : #{:02x}{:02x}{:02x}", p[0], p[1], p[2]));
            let ctx = ui.ctx().clone();
            self.run_decomposition(&ctx);
        }
    }
}

fn paint_checker(painter: &egui::Painter, rect: egui::Rect) {
    let s = 12.0;
    let (a, b) = (Color32::from_gray(200), Color32::from_gray(235));
    painter.rect_filled(rect, 0.0, b);
    let (nx, ny) = ((rect.width() / s).ceil() as i32, (rect.height() / s).ceil() as i32);
    for y in 0..ny {
        for x in (y % 2..nx).step_by(2) {
            let min = rect.min + egui::vec2(x as f32 * s, y as f32 * s);
            let cell = egui::Rect::from_min_max(min, (min + egui::vec2(s, s)).min(rect.max));
            painter.rect_filled(cell, 0.0, a);
        }
    }
}

/// Crée une texture, réduite si l'image dépasse `MAX_DISPLAY`.
fn texture(ctx: &egui::Context, name: &str, img: &RgbaImage, filter: FilterType) -> TextureHandle {
    let (w, h) = img.dimensions();
    let scaled;
    let img = if w.max(h) > MAX_DISPLAY {
        let f = MAX_DISPLAY as f32 / w.max(h) as f32;
        let (nw, nh) = (((w as f32 * f) as u32).max(1), ((h as f32 * f) as u32).max(1));
        scaled = imageops::resize(img, nw, nh, filter);
        &scaled
    } else {
        img
    };
    let color = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
    ctx.load_texture(name, color, TextureOptions::LINEAR)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_job(&ctx);

        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()));
        if let Some(p) = dropped {
            self.open(&ctx, p);
        }
        // Raccourcis : Ctrl+Z annuler, Ctrl+Y ou Ctrl+Maj+Z rétablir (hors saisie de texte).
        if !ctx.egui_wants_keyboard_input() {
            let (undo, redo) = ctx.input(|i| {
                let z = i.modifiers.command && i.key_pressed(egui::Key::Z);
                (z && !i.modifiers.shift, (z && i.modifiers.shift) || (i.modifiers.command && i.key_pressed(egui::Key::Y)))
            });
            if undo {
                self.undo();
            } else if redo {
                self.redo();
            }
        }

        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.add_space(4.0);
            self.toolbar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::left("params").resizable(true).default_size(360.0).min_size(300.0).show(ui, |ui| self.side_panel(ui));
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));

        settings::save_if_changed(self);
    }
}

/// Réglages retrouvés d'un lancement à l'autre (fichier texte « clé=valeur »).
mod settings {
    use super::{App, FormatChoice, SpeckMode, parse_hex};
    use std::path::PathBuf;

    fn path() -> Option<PathBuf> {
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        }?;
        Some(base.join("image_decomposition").join("reglages.txt"))
    }

    fn hex(c: [u8; 3]) -> String {
        format!("{:02x}{:02x}{:02x}", c[0], c[1], c[2])
    }

    fn to_string(a: &App) -> String {
        let format = match a.format {
            FormatChoice::A4 => "a4",
            FormatChoice::A3 => "a3",
            FormatChoice::Custom => "libre",
        };
        let mode = match a.speck_mode {
            SpeckMode::Reassign => "voisine",
            SpeckMode::Remove => "supprimer",
        };
        [
            format!("couleurs={}", a.opts.colors),
            format!("tolerance_fond={}", a.opts.ignore_tolerance),
            format!("support={}", hex(a.support)),
            format!("isoles_taille={}", a.speck_size),
            format!("isoles_mode={mode}"),
            format!("trous_taille={}", a.hole_size),
            format!("format={format}"),
            format!("largeur_page={}", a.custom_w),
            format!("hauteur_page={}", a.custom_h),
            format!("paysage={}", a.landscape),
            format!("dpi={}", a.dpi),
            format!("miroir={}", a.mirror),
            format!("seconde_hirondelle={}", a.second_mark),
            format!("visuel_auto={}", a.auto_width),
            format!("largeur_visuel={}", a.visual_w),
        ]
        .join("\n")
    }

    pub fn load(a: &mut App) {
        let Some(text) = path().and_then(|p| std::fs::read_to_string(p).ok()) else { return };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "couleurs" => set(&mut a.opts.colors, v),
                "tolerance_fond" => set(&mut a.opts.ignore_tolerance, v),
                "support" => {
                    if let Some(c) = parse_hex(v) {
                        a.support = c;
                    }
                }
                "isoles_taille" => set(&mut a.speck_size, v),
                "isoles_mode" => a.speck_mode = if v == "supprimer" { SpeckMode::Remove } else { SpeckMode::Reassign },
                "trous_taille" => set(&mut a.hole_size, v),
                "format" => {
                    a.format = match v {
                        "a3" => FormatChoice::A3,
                        "libre" => FormatChoice::Custom,
                        _ => FormatChoice::A4,
                    }
                }
                "largeur_page" => set(&mut a.custom_w, v),
                "hauteur_page" => set(&mut a.custom_h, v),
                "paysage" => set(&mut a.landscape, v),
                "dpi" => set(&mut a.dpi, v),
                "miroir" => set(&mut a.mirror, v),
                "seconde_hirondelle" => set(&mut a.second_mark, v),
                "visuel_auto" => set(&mut a.auto_width, v),
                "largeur_visuel" => set(&mut a.visual_w, v),
                _ => {}
            }
        }
        a.opts.colors = a.opts.colors.clamp(super::MIN_COLORS, super::MAX_COLORS);
        a.dpi = a.dpi.clamp(50, 2400);
        a.saved_settings = to_string(a);
    }

    fn set<T: std::str::FromStr>(slot: &mut T, v: &str) {
        if let Ok(x) = v.parse() {
            *slot = x;
        }
    }

    pub fn save_if_changed(a: &mut App) {
        let s = to_string(a);
        if s == a.saved_settings {
            return;
        }
        if let Some(p) = path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(p, &s);
        }
        a.saved_settings = s;
    }
}

//! Nettoyage des calques : pixels isolés et petits trous.
//!
//! Tout se fait sur la carte des labels : chaque pixel appartient à un seul
//! calque (ou à aucun), donc nettoyer un calque revient à changer le label
//! de quelques pixels.

use crate::{Decomposition, MAX_COLORS, NONE};

/// Que faire des groupes de pixels isolés.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeckMode {
    /// Le groupe prend la couleur majoritaire autour de lui (aucun trou créé).
    Reassign,
    /// Le groupe est supprimé (il ne sera imprimé par aucune encre).
    Remove,
}

/// Composantes connexes d'une carte : pixels voisins « identiques » regroupés.
struct Components {
    /// Numéro de composante de chaque pixel (`u32::MAX` = pixel non concerné).
    id: Vec<u32>,
    /// Taille de chaque composante.
    size: Vec<u32>,
    /// La composante touche-t-elle le bord de l'image ?
    border: Vec<bool>,
    /// Un pixel de chaque composante (point de départ).
    first: Vec<u32>,
}

/// Regroupe les pixels `active` voisins pour lesquels `same(a, b)` est vrai.
/// `eight` : voisinage à 8 (diagonales comprises) au lieu de 4.
fn components(w: usize, h: usize, active: impl Fn(usize) -> bool, same: impl Fn(usize, usize) -> bool, eight: bool) -> Components {
    let n = w * h;
    let mut c = Components { id: vec![u32::MAX; n], size: Vec::new(), border: Vec::new(), first: Vec::new() };
    let mut stack: Vec<usize> = Vec::new();
    for start in 0..n {
        if c.id[start] != u32::MAX || !active(start) {
            continue;
        }
        let cid = c.size.len() as u32;
        let (mut size, mut border) = (0u32, false);
        c.id[start] = cid;
        stack.push(start);
        while let Some(p) = stack.pop() {
            size += 1;
            let (x, y) = (p % w, p / w);
            if x == 0 || y == 0 || x == w - 1 || y == h - 1 {
                border = true;
            }
            for (dx, dy) in neighbours(eight) {
                let (nx, ny) = (x as isize + dx, y as isize + dy);
                if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                    continue;
                }
                let q = ny as usize * w + nx as usize;
                if c.id[q] == u32::MAX && active(q) && same(p, q) {
                    c.id[q] = cid;
                    stack.push(q);
                }
            }
        }
        c.size.push(size);
        c.border.push(border);
        c.first.push(start as u32);
    }
    c
}

fn neighbours(eight: bool) -> &'static [(isize, isize)] {
    const FOUR: [(isize, isize); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
    const EIGHT: [(isize, isize); 8] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)];
    if eight { &EIGHT } else { &FOUR }
}

/// Pixels d'une composante (parcours depuis son premier pixel).
fn pixels_of(c: &Components, cid: u32, w: usize, h: usize, eight: bool) -> Vec<usize> {
    let start = c.first[cid as usize] as usize;
    let mut out = vec![start];
    let mut seen = std::collections::HashSet::from([start]);
    let mut i = 0;
    while i < out.len() {
        let p = out[i];
        i += 1;
        let (x, y) = (p % w, p / w);
        for (dx, dy) in neighbours(eight) {
            let (nx, ny) = (x as isize + dx, y as isize + dy);
            if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                continue;
            }
            let q = ny as usize * w + nx as usize;
            if c.id[q] == cid && seen.insert(q) {
                out.push(q);
            }
        }
    }
    out
}

/// Traite les groupes de `max_size` pixels ou moins (voisinage à 4).
/// Renvoie le nombre de pixels modifiés.
pub fn clean_specks(d: &mut Decomposition, max_size: usize, mode: SpeckMode) -> usize {
    if max_size == 0 {
        return 0;
    }
    let (w, h) = (d.width as usize, d.height as usize);
    let mut changed_total = 0;
    // Quelques passes : un groupe réaffecté peut en libérer un autre.
    for _ in 0..4 {
        let labels = &d.labels;
        let comps = components(w, h, |p| labels[p] != NONE, |a, b| labels[a] == labels[b], false);
        let mut decisions: Vec<(Vec<usize>, u8)> = Vec::new();
        for cid in 0..comps.size.len() as u32 {
            if comps.size[cid as usize] as usize > max_size {
                continue;
            }
            let pixels = pixels_of(&comps, cid, w, h, false);
            let new = match mode {
                SpeckMode::Remove => NONE,
                SpeckMode::Reassign => {
                    // Vote des voisins : index 0..MAX_COLORS = calques, MAX_COLORS = sans encre.
                    let mut votes = [0u32; MAX_COLORS + 1];
                    for &p in &pixels {
                        let (x, y) = (p % w, p / w);
                        for (dx, dy) in neighbours(false) {
                            let (nx, ny) = (x as isize + dx, y as isize + dy);
                            if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                                continue;
                            }
                            let q = ny as usize * w + nx as usize;
                            if comps.id[q] != cid {
                                let l = labels[q];
                                votes[if l == NONE { MAX_COLORS } else { l as usize }] += 1;
                            }
                        }
                    }
                    let Some((best, &n)) = votes.iter().enumerate().max_by_key(|&(i, &n)| (n, std::cmp::Reverse(i))) else {
                        continue;
                    };
                    if n == 0 {
                        continue; // aucun voisin : le groupe est toute l'image
                    }
                    if best == MAX_COLORS { NONE } else { best as u8 }
                }
            };
            decisions.push((pixels, new));
        }
        if decisions.is_empty() {
            break;
        }
        let mut changed = 0;
        for (pixels, new) in decisions {
            for p in pixels {
                if d.labels[p] != new {
                    d.labels[p] = new;
                    changed += 1;
                }
            }
        }
        changed_total += changed;
        if changed == 0 || mode == SpeckMode::Remove {
            break;
        }
    }
    d.recount();
    changed_total
}

/// Un pixel à remplir : (index du pixel, calque qui le recouvre).
pub type Fill = (u32, u8);

/// Cherche les trous de `max_size` pixels ou moins dans les calques choisis.
/// Un trou est une zone entièrement entourée par le calque, sans contact avec
/// le bord de l'image. Rien n'est modifié : le résultat sert d'aperçu,
/// puis `apply_fills` l'applique.
pub fn find_holes(d: &Decomposition, max_size: usize, layers: &[bool]) -> Vec<Fill> {
    let (w, h) = (d.width as usize, d.height as usize);
    let mut fills = Vec::new();
    if max_size == 0 {
        return fills;
    }
    for (li, _) in layers.iter().enumerate().filter(|(_, on)| **on) {
        if li >= d.layers.len() {
            break;
        }
        let l = li as u8;
        let labels = &d.labels;
        // Zones « hors calque », voisinage à 8 (complément du voisinage à 4 du calque).
        let comps = components(w, h, |p| labels[p] != l, |_, _| true, true);
        for cid in 0..comps.size.len() as u32 {
            if comps.border[cid as usize] || comps.size[cid as usize] as usize > max_size {
                continue;
            }
            fills.extend(pixels_of(&comps, cid, w, h, true).into_iter().map(|p| (p as u32, l)));
        }
    }
    // Un pixel ne peut être rempli que par un seul calque : le premier trouvé.
    let mut seen = std::collections::HashSet::new();
    fills.retain(|(p, _)| seen.insert(*p));
    fills
}

/// Applique les remplissages trouvés par `find_holes`. Renvoie le nombre de pixels modifiés.
pub fn apply_fills(d: &mut Decomposition, fills: &[Fill]) -> usize {
    let mut changed = 0;
    for &(p, l) in fills {
        if let Some(slot) = d.labels.get_mut(p as usize)
            && *slot != l
        {
            *slot = l;
            changed += 1;
        }
    }
    d.recount();
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: [u8; 3] = [0, 0, 0];
    const RED: [u8; 3] = [220, 0, 0];

    /// Carte à partir d'un dessin : '#' = noir (0), 'r' = rouge (1), '.' = sans encre.
    fn from_art(art: &[&str]) -> Decomposition {
        let h = art.len() as u32;
        let w = art[0].len() as u32;
        let labels: Vec<Option<usize>> = art
            .iter()
            .flat_map(|row| {
                row.chars().map(|c| match c {
                    '#' => Some(0),
                    'r' => Some(1),
                    _ => None,
                })
            })
            .collect();
        Decomposition::from_labels(w, h, &[BLACK, RED], &labels).unwrap()
    }

    #[test]
    fn isolated_red_pixel_in_black_becomes_black() {
        let mut d = from_art(&["#####", "#####", "##r##", "#####", "#####"]);
        let n = clean_specks(&mut d, 4, SpeckMode::Reassign);
        assert_eq!(n, 1);
        assert_eq!(d.label_at(2, 2), Some(0));
        assert_eq!(d.layers[1].count, 0);
    }

    #[test]
    fn remove_mode_leaves_no_ink() {
        let mut d = from_art(&["#####", "#####", "##r##", "#####", "#####"]);
        clean_specks(&mut d, 4, SpeckMode::Remove);
        assert_eq!(d.label_at(2, 2), None);
    }

    #[test]
    fn large_groups_are_kept() {
        let mut d = from_art(&["######", "#rrr##", "#rrr##", "######"]);
        let n = clean_specks(&mut d, 4, SpeckMode::Reassign);
        assert_eq!(n, 0);
        assert_eq!(d.layers[1].count, 6);
    }

    #[test]
    fn small_hole_is_filled_and_big_hole_kept() {
        // À gauche un trou d'1 pixel, à droite un « o » de 3×3 = 9 pixels.
        let d0 = from_art(&[
            "###.#####", //
            "#.#.#...#", //
            "###.#...#", //
            "....#...#", //
            "....#####", //
        ]);
        let fills = find_holes(&d0, 4, &[true, false]);
        assert_eq!(fills, vec![(10, 0)]);
        let mut d = d0.clone();
        assert_eq!(apply_fills(&mut d, &fills), 1);
        assert_eq!(d.label_at(1, 1), Some(0));
        assert_eq!(d.label_at(6, 2), None); // l'intérieur du « o » est conservé
    }

    #[test]
    fn region_touching_border_is_not_a_hole() {
        let d = from_art(&["#.#", "#.#", "###"]);
        assert!(find_holes(&d, 10, &[true, false]).is_empty());
    }

    #[test]
    fn unselected_layer_is_not_filled() {
        let d = from_art(&["###", "#.#", "###"]);
        assert!(find_holes(&d, 4, &[false, true]).is_empty());
    }
}

# image_decomposition

Décompose une image en calques de couleur unie et prépare les **films de
sérigraphie** : un film noir sur blanc par encre, mis en page sur A4, A3 ou une
taille libre, avec hirondelles de calage et nom de l'encre dans la marge.

Tout se passe sur l'ordinateur, sans connexion : l'image n'est envoyée nulle part.

## Télécharger

Page **Releases** du dépôt : prendre `image_decomposition-windows-x86_64.zip`
(Windows 10/11 64 bits, rien à installer) ou la version Linux.

## Utilisation (fenêtre)

1. **Ouvrir une image** (PNG, JPG, WebP, BMP, GIF, TIFF) ou la glisser dans la fenêtre.
2. **Fond et support** : couleur du support pour l'aperçu ; « ignorer le fond »
   avec la **pipette** (cliquer sur le fond dans la vue « Original »).
3. **Décomposition** : nombre de couleurs (2 à 64).
4. **Calques** : renommer chaque encre, changer sa couleur, la monter ou la
   descendre (ordre des passages), la **fusionner** dans une autre ou la
   **supprimer** (ses pixels vont à la couleur la plus proche).
5. **Nettoyage** : pixels isolés (couleur voisine ou suppression) ; trous
   (chercher → aperçu en magenta → boucher). Colonne « T » : calques concernés.
6. **Films** : A4, A3 ou libre, paysage, résolution, taille du visuel, miroir,
   seconde hirondelle.
7. **Exporter calques et films…** : choisir un dossier.

Ctrl+Z annule, Ctrl+Y rétablit. Les réglages sont retrouvés au prochain lancement.

## Ce qui est exporté

```
image_calques/
├── apercu.png        image recomposée
├── palette.png       les couleurs, dans l'ordre des passages
├── encres.txt        passage, nom, couleur, surface
├── calques/          un PNG en couleur par encre (fond transparent)
└── films/            un PNG noir et blanc par encre, à la taille de la page
```

Les films contiennent leur résolution : ils s'impriment à la bonne taille.

## Ligne de commande

```bash
image_decomposition_cli photo.png -k 4 --ignorer-fond ffffff --isoles 6 --trous 30 \
  --format a3 --paysage --dpi 300 --miroir -o sortie
image_decomposition_cli --help    # toutes les options
```

## Pour les développeurs

- `src/lib.rs` : décomposition (Lab, k-means++), retouches de la palette, export
- `src/nettoyage.rs` : pixels isolés, trous
- `src/films.rs` : mise en page, hirondelles, PNG avec résolution
- `src/texte.rs` : petite police pour la marge des films
- `src/main.rs` : interface graphique (egui) ; `src/bin/cli.rs` : ligne de commande

```bash
cargo test --release     # tests automatiques
cargo run --release      # interface
```

Une nouvelle étiquette `vX.Y.Z` poussée sur GitHub lance la fabrication
automatique (`.github/workflows/fabrication.yml`). `build.sh` permet aussi une
fabrication croisée Linux → Windows en local.

Licence MIT. Version d'origine (0.1.0) écrite par l'IA Claude d'un collègue.

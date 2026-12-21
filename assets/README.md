# Configurator icon atlas (`designer_icons.atlas`)

Runtime asset for `src/ui/designer_skin.rs` (the Configurator / designer skin).

## Format

`eframe` is built without an image-decoding feature (`image`/`png` crates are not
in `Cargo.toml`), so the icons are packed into one small binary atlas embedded
with `include_bytes!` and uploaded once to egui as a nearest-filtered texture:

```
"DSGN" | u16 atlas_width | u16 atlas_height | 4 pad bytes | RGBA8 pixels (row-major)
```

Current atlas: 256x68, RGBA8 with transparent pixels outside the glyphs.

## Origin of the icons

All sprites are original procedural glyphs drawn by
`assets/tools/gen_designer_atlas.py` from simple geometric primitives
(rectangles, lines and circles). The generator uses no external images,
screenshots, icons or third-party artwork. Sprite geometry and packing
coordinates are taken from the `SPRITES` table in `src/ui/designer_skin.rs`, so
the atlas stays in sync with the Rust sprite list.

Regenerate from the repository root:

```
python3 assets/tools/gen_designer_atlas.py
```

The script prints the atlas path and size after writing it.

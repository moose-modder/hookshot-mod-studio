# Hookshot Mod Studio

Model mods for Hookshot installs, without hand-assembling tools: pick a model from your own game files, get a
Blender scene, edit it, and turn the scene into a mod that Hookshot loads.

> Working name. Status: **early**. The app (`app/`) and the `modstudio` CLI run the whole flow; the game's formats
> and the resource size table are handled in Rust (`crates/`), the editing and baking happen in your Blender
> (`pipeline/`). See [docs/plan.md](docs/plan.md).

## What it does

1. **Find a model** in the `romfs` of your Hookshot install (your own dump; nothing from the game is in this repo),
   and look at it in 3D.
2. **Make a project**: the model exported, a Blender scene made from it (the model, its textures, materials set up
   for editing).
3. **Edit** in your own Blender: shape, new meshes and materials, painted textures, and the cloth: its colliders
   (moved, resized, put on other bones) and each simulated part's settings (gravity, damping, stiffness, swing
   range, which colliders it meets).
4. **Build and install**: changed looks are baked into the game's textures, the model is rebuilt with the
   game's formats (unedited meshes kept exactly as the game has them), the result is compared with your scene,
   and the mod goes into Hookshot's `mods` folder with one resource size table for all mods.
5. **Turn mods on and off.**

You need a Hookshot install and [Blender](https://www.blender.org/) 5 or newer.

## The app

The app's first page asks for your Hookshot folder (the game files and mods folder in it), a folder for
projects, and Blender. Then:

- **Models**: the game's models by kind (characters, enemies, items, ...; map pieces hidden unless asked), with a
  3D view. *Make a project* exports the model and makes its Blender scene; the project's page opens it in
  Blender.
- **Projects**: each project's scene and mod. *Build* / *Build and install* show the build's steps as they run
  and its report afterwards: which meshes were kept or replaced, textures changed, warnings, and whether the
  result looks like your scene (with pictures where it doesn't), and what changed in the cloth. The 3D view switches
  between your mod and the game's model. *Add cloth to the scene* puts the model's cloth into a scene made before
  scenes came with it.
- **Cloth physics** (in the 3D view, for models with hair, hoods or capes): the model's cloth simulated live, as
  the game does it. Drag the model to turn it or lift it and drop it, and the cloth swings; *Test cloth animation*
  moves it through a set turn, run and jump. On a project's *Your mod* tab it runs the built mod: your meshes, and
  the mod's own cloth file where it has one.
- **Animations** (in the 3D view): the model's animations from the game (the ones its actors play, the player's
  bundles among them, and its cutscenes), searched by name and played in a loop, a run shown in place. With cloth
  physics on, the cloth follows the animation. On a project's page, *Add to the scene* puts the one playing into the
  Blender scene as an action to edit; the build writes the bones you change into the game's animation file
  ([pipeline/README.md](pipeline/README.md), *Editing animations*). An action of another length gives the animation
  that length: replace any of the game's animations with your own.
- **New bones**: bones added to the armature in Blender are added to the game's skeleton, with the meshes weighted
  to them; they follow their parent in game, and move as you animate them in the game's animations you edit.
  Bones named `Ph_...`, or with *Simulate as cloth* ticked in the Bone tab, are simulated (a part of the model's
  cloth file is made for them). They swing and bend but keep their roll, with the bend stiffness the game's own cloth
  has; a few models' cloth files have none to copy (the build says so), and there they may twist.
- **Retargeting** (a project's options): *Fit the animations to moved bones* lets you reshape a character's
  skeleton in Blender (adult Link made a child, a child grown up): the model takes the scene's bone places, and every
  animation it plays (its actors', its own, its cutscenes) and its cloth are fitted to them. *Motion from* takes
  another character's animations of the same names (adult Link's runs and idles for child Link, say), and *Add moves
  it lacks from* adds the ones it doesn't have (adult Link's hammer swings for child Link). The game's collision,
  camera and reach stay the character's, held items keep their size, and nothing keeps hands or feet on the world
  beyond the ground.
- **Map pieces and objects**: most of the game's map pieces and many objects keep their geometry as *meshlets*
  (small packed clusters) rather than ordinary meshes. They're exported, shown and rebuilt like any other model:
  the build packs your mesh, and each of its distance versions (LODs), into meshlets the way the game's are.
  Collision isn't in the model file: a map piece you reshape is drawn as you made it, but the game still collides
  with its old shape.
- **Installed mods**: Hookshot's mods folder, mods on and off, the shared size table. Mods deeper in the folder,
  as emulators keep them (`contents/<title id>/<name>`), count too. Hookshot reads its mods when it starts. The table's `table-stamp.json` names the app that built it and its rules' version: an app with
  older rules (an older Mod Studio or mod manager) leaves a newer table alone and says which app to update.

## The CLI

The same steps, with the same settings file:

```
modstudio settings --hookshot "C:\Games\OOT_Remake" --workspace "C:\Modding\projects"
modstudio models hylia
modstudio new Npc_Hylia_MN_001 --name townsman
modstudio build <workspace>\townsman --install
modstudio mods off TownsmanMod
modstudio cloth <workspace>\townsman --open
modstudio cloth <workspace>\townsman --add-to-scene
```

And the format tools: `inspect`, `export` (`.glb` + PNG + `model.json`), `replace`, `texture`, `decompress`
(`modstudio help`). The Blender side and the project file are described in [pipeline/README.md](pipeline/README.md).

## Layout

| Path | |
|---|---|
| `crates/modstudio-formats` | the game's file formats: zstd with the game's dictionaries, SARC, BYML (reading), BNTX, BFRES (reading and writing), the cloth files' wrapper and parameter archives |
| `crates/havok-formats`, `crates/havok-cloth` | Havok tagfiles and the cloth simulation, vendored from Kalmarv's crates and adapted to the game's Havok version (THIRD_PARTY.md) |
| `crates/modstudio-mods` | the game's mods folder: mods on and off, one resource size table for all of them (shared with the mod manager) |
| `crates/modstudio-core` | what the CLI and the app do: export, replace, previews, settings, projects, builds |
| `crates/modstudio-cli` | `modstudio`, the command line |
| `app/` | the app: Tauri (`app/src-tauri`, Rust) with a Svelte page and a three.js 3D view (`app/src`) |
| `pipeline/` | the Python that runs inside Blender (scene creation, baking, the build check); built into the CLI and the app |
| `docs/` | plan and notes |

## Building

```
cargo build --release          # modstudio (target/release/modstudio)
cargo test
```

The app needs [Node.js](https://nodejs.org/) as well:

```
cd app
npm ci
npm run tauri dev              # the app, reloading the page as you edit it
npm run tauri build            # target/release/hookshot-mod-studio, and an installer
```

The Rust toolchain is pinned in `rust-toolchain.toml` (rustup picks it up). Windows and Linux (the app needs
WebKitGTK there: `libwebkit2gtk-4.1-dev`). A `cargo build` of the whole workspace builds the app with an empty page
unless `npm run build` ran first.

A release to hand out as a zip: `python app/scripts/make_dist.py` makes `dist/HookshotModStudio` (both programs, a
blank `settings.json`, a README, the licenses of everything built in; no paths of the build PC in the programs)
and `dist/hookshot-mod-studio-source.zip` (the source of the current commit, which goes with it); `--zip` zips the
folder too.

Releases on GitHub: set the version in `Cargo.toml`, `app/package.json` and `app/src-tauri/tauri.conf.json`, commit,
and push a tag `v<version>`. The Release workflow (`.github/workflows/release.yml`) builds on Windows with
`make_dist.py --zip` and attaches the zip and the source to the release of that tag. Run it by hand from the
Actions tab for a test build (kept as the run's artifact, no release).

## Rules

- **No game files, and nothing made from them**, in the repo, issues or CI: models, textures, archives, exported
  `.png`/`.glb`/`.fbx`, `.blend` scenes, JSON dumps of models, built mods, screenshots of them. Tests use
  synthetic data; checks against a real dump are run locally and reported.
- Every Rust dependency must pass `cargo deny check` (known GPL-compatible license, crates.io, built from source).

## License

GPL-3.0-or-later (see `LICENSE`). Third-party code and references: [THIRD_PARTY.md](THIRD_PARTY.md).

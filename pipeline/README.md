# The Blender side of the build

The scripts here run inside the user's Blender (5.x). The app and `modstudio` (the CLI) run them; both carry them
built in and write them to `<workspace>/.modstudio/pipeline` before a run. To try a change to a script without
rebuilding, set `MODSTUDIO_PIPELINE` to this folder.

| Script | |
|---|---|
| `make_scene.py` | a new project's Blender scene, from the model's `.glb` export and its textures |
| `prep_for_game.py` | a build's Blender step: bakes the scene's look into the game's textures, exports glTF |
| `check_result.py` | the build check: renders the scene and the built model the same way and compares them |
| `scene_nodes.py` | shared by the others: the RG normal node group, material fingerprints |
| `cloth_preview.py` | the cloth preview: the game's cloth, simulated, as an action on the scene's armature |
| `cloth_scene.py` | the model's cloth in the scene to edit (colliders, parts' settings), and read back for the build |

**Save the .blend in Blender before building.** The build reads the file from disk and never changes it.

## Starting a new model

In the app: **Models**, pick one, **Make a project**. Or:

```
modstudio new Zelda_Adult --name zelda
```

The model can be a path in the romfs (`Model/Zelda_Adult.Zelda_Adult.bfres.zs`) or part of its name (several
matches are listed). It makes `<workspace>\zelda\`:

1. The model as `.glb` (`modstudio export`: skeleton, the most detailed LOD of each mesh, skin weights, UVs,
   vertex colours), every texture its materials use as `.png` (shared `CmnTex_*` ones too) and `model.json`
   (meshes, materials, skin counts, vertex attributes, texture formats). Textures the game doesn't ship (some
   materials name ones that don't exist) are listed.
2. `zelda.blend` (`make_scene.py`): the model imported, the armature named `Armature`, each material made from
   its textures as `model.json`'s `look` says: the texture on the colour sampler (`_a0`) to colour, and to
   alpha unless the game draws the material opaque (`alpha`; the Zoras' skin keeps other data in alpha); a grey
   texture times the material's colour (`tint`, a "Tint" node: shared eyebrow and eyelash textures get each
   character's colour), or the tint alone where the game has no colour texture (child Link's hair); for eyes the
   game draws with its eye shader, the iris over the sclera at the material's iris scale (a Mapping node
   labelled "Iris scale"); the eye's overlays (cornea highlights, eye shadows) see-through. Textures are loaded
   "Channel Packed" so colour stays as it is where alpha is 0. `_Nrm` goes through the RG normal group so the
   viewport shows it right, the others are image nodes to paint on.
3. `project.json`: the project (mod `ZeldaMod`, installed to `<mods>\ZeldaMod`). Merge rules and other settings
   go here (*Project file* below).

An existing project is never overwritten, nor an existing `.blend`.

## Building

In the app: the project's **Build** or **Build and install**. Or:

```
modstudio build <workspace>\zelda --install
```

1. **Reads the game's model** (`modstudio export`): `model.json` and the original textures as PNG, into
   `build\original` (with every colour version of a clothes texture, see below).
2. **Prepares the scene** (Blender in the background, `prep_for_game.py`):
   - meshes named `<name>_WORK` are used for `<name>` (an old `<name>` export copy is ignored)
   - **puts the scene's look into the game's textures** (see *Materials and textures* below)
   - one material per mesh, only the UV maps and colour layers the game mesh has, at most 8 bone weights per
     vertex, faces with more than 3 corners triangulated (Blender exports tangents for triangles only)
   - exports `build\model.glb` and `build\textures\*.png`
3. **Builds the mod** (`modstudio-core`'s replace): the game's model with each scene mesh in place of the game
   mesh of its name, in that mesh's vertex formats, skin count (the strongest influences) and LOD count (the lower
   LODs are the mesh decimated in the proportions of the game's own, see `prep.lods`; symmetrically in X, but for
   map pieces and objects); a game mesh missing from the scene is removed. A mesh the game keeps as meshlets (map
   pieces, objects, a few NPC models) is written in meshlets again, each LOD packed the way the game's are. A scene mesh left as the scene was made (its fingerprint, stamped on it when the project
   was made, still the same: its vertices, faces, normals, UVs, attributes, weights, materials, modifiers) is
   **kept** as the game has it, its LODs and tangents included: the round trip through Blender changes a few of
   the game's meshes a little (the normals of a hard edge's two sides, positions on bones whose bind place isn't
   quite their rest place), and an untouched mesh shouldn't pick that up. In a project made by an older version
   (no fingerprints) a mesh is kept when it is still the game's own: the same triangles with the same positions, UVs,
   colours and skinning, normals within 1 degree. Each changed texture is written in its own format, or for ASTC (not encoded here) as BC5 (normal
   maps), BC4 (one channel) or BC7. Files of an earlier build are removed first. The mod is `mod\romfs`.
4. **Checks the result** against the game's model: every mesh keeps its material, skin count and LOD count.
5. **Compares the result with the scene** (`check_result.py`, Blender): the built model is read back (with the
   mod's textures) and rendered the way the scene is: base colour and opacity, from the front, back and both
   sides, in the rest pose and in a test pose (every game bone turned a little, so skinning shows). Where the
   two differ, the build says which meshes and in which views, and leaves images in `build\check`
   (`differs_<view>_<pose>.png`: scene | result | differences in red; the app shows them). An edit the build
   lost, a mesh that didn't come along or a vertex skinned to the wrong bone shows up here. Lighting, normal
   maps, roughness and other maps are not compared, nor are distance versions (LODs). `--no-check` skips it.
6. **Resource size table** for the mod on its own (`modstudio-core`'s `sizetable.rs`):
   `romfs\System\Resource\ResourceSizeTable.Product.<version>.Nin_Ounce_NVN2.rsizetable.zs`, the game's table
   with larger sizes for the files that grew (none needed when every file fits the game's sizes).
7. **Install** (`--install`, the app's *Build and install*): replaces the `romfs` of `<mods>\<name>` with the
   mod's, without its size table. The game reads **one** table, and with several mods Hookshot takes the one of
   the mod that sorts last, so the others' grown files would fail to load (textures show as a flat default).
   Instead one table is made over every enabled mod and installed as the mod `zzz-ResourceSizeTable`, which
   sorts last. Turning a mod on or off in the app's **Installed mods** (or `modstudio mods on|off <folder>`)
   makes it again; `modstudio mods table` does it by hand. A mod that was turned off is turned on by installing.

Logs of every step are in `build` (`2_blender.log`, `5_check_scene.log`, ...), with
`prep_report.json`, `check\check_report.json` and the build's report, `build_report.json`.

## Cloth preview

Hair, hoods, belts and capes are simulated in the game (Havok Cloth), and the simulation moves the `Ph_` bones
their meshes are skinned to. The app simulates the model's cloth file itself (`modstudio-core`'s `cloth`), after
letting the cloth settle at rest. The model's cloth file is the one the game's actors give it (read from their packs
once and kept in `.modstudio\actor_links.json` in the projects folder), which isn't always named after the model:
the Great Fairy's is `Npc_U_GreantFairy`, and Dark Link wears adult Link's.

- **In the app**: *Cloth physics* in the 3D view runs it live: drag the model to turn it, drag it up and let go to
  drop it (a drag beside the model still moves the camera). *Test cloth animation* moves the model through a set
  motion (it turns to both sides, runs and stops, jumps; a larger model moves further and slower). On a project's
  *Your mod* tab it runs the built mod: the built model, and the mod's own cloth file where the mod has one (else
  the game's). This is where a build's result is checked.
- **In Blender, before building** (to see the scene's meshes swing without a build):

  ```
  modstudio cloth <workspace>\zelda --open
  ```

  Blender opens the scene with the result as the armature's action **Cloth preview** (`cloth_preview.py`); press
  Space to play it. If the scene was already open in Blender, this is a second copy: save your work in one of them
  only. Without `--open`, only `build\cloth_preview.json` is written. The action only poses the armature; the
  build drops it and puts every bone at rest before it reads the scene, so it can stay in the .blend.

Either way:
- It's a preview: the vendored havok-cloth's simulation of the game's own cloth data (`docs/plan.md`), not the
  game's code. The notes list what it leaves out (volume and bone plane constraints in a few files, wind), and
  colliders the cloth starts deep inside at rest (they fit the model's animated poses, which aren't read yet).
- Meshes swing with the bones they're weighted to: reshaped hair swings in the preview, as in game, as long as it
  keeps its weights on the `Ph_` bones.

## Editing the cloth

A model with cloth gets it in its scene, as the collection **Cloth** (`cloth_scene.py`; a new project gets it
when it's made; an older one with the project's **Add cloth to the scene**, or `modstudio cloth <project>
--add-to-scene`, with the scene closed in Blender):

- **Cloth colliders**: a wireframe capsule, sphere or plane per collider, named after it and following its bone
  (the shapes the cloth collides with: the head, the limbs, the gear on the back). Move and turn the object to move
  the collider; scale it to resize it (a capsule: along its length to lengthen it, across to widen it; a sphere:
  its radius; a plane: turned and moved only); parent it to another bone (Object > Parent > Bone) to have it follow
  that one, which every part using the collider has to have in its skeleton. Only the object counts: changes to
  its mesh in edit mode aren't read.
  - **Which parts have it**: its custom property `cloth_parts`, the parts' names separated by commas (or `all`).
    Add a part's name to give the collider to that part (the part's skeleton has to have the collider's bone);
    take one away and that part no longer collides with it.
  - **A new collider**: copy one (Shift+D) and move or scale the copy: it's a new collider of the same kind, for the
    parts its `cloth_parts` lists (the original's, unless changed), named after the object. Or add a mesh (a UV
    sphere, a cylinder, a plane) to the collection *Cloth colliders*, parent it to a bone (Object > Parent > Bone)
    and give it a `cloth_parts` property (Object properties > Custom Properties > New, type Text): its size makes
    the shape (about as wide as long: a sphere; longer: a capsule along its longest side; flat: a plane, the cloth
    kept on the side its +Z points to). A part has at most 30 colliders.
  - **Deleting a collider**: delete its object. No part collides with it any more (the file keeps it, unused, as
    it keeps some of its own).
- **Cloth parts**: an empty per simulated part (hair, hood, skirt, ...), at the middle of the bones it moves, with
  its settings as custom properties (Object properties > Custom Properties):
  - `gravity` (in Blender's axes, down is -Z), `damping` (the share of speed lost each second), `substeps`,
    `iterations`;
  - scales of the game's values, 1 keeping them: `particle_radius` (how far the cloth keeps from colliders),
    `friction`, `stretch_stiffness`, `bend_stiffness` (stiffness stays at most 1), `swing_range` (how far the
    cloth may swing from the skinned mesh);
  - `meets <collider>`: whether the part's cloth collides with each of its colliders.

The build reads it back at rest (`prep_for_game.py`: `build\cloth_edits.json`), and writes the game's cloth file
with the differences into the mod (`modstudio-core`'s `cloth_edit`): only what changed is written, the rest of the
file stays byte for byte as the game has it, and a scene left as it was gives no cloth file at all (the game's is
used). What it wrote is read back and simulated before it goes into the mod; the build report lists each change
("Cloth changed"), and *Cloth physics* on *Your mod* runs the written file. Some models share a cloth file (adult
Link and Dark Link, ReDead and Gibdo, ...): the change then shows on the other model too, and the build says so.

New colliders are named in the cloth file's own list of colliders (its parameter archive); the actor's pack has a
list of them too (`Phive/ClothParam/<model>.phive__ClothParam.bgyml`), which the build doesn't change yet.

## Editing animations

The game's animations of the model can be edited in the scene. In the app, play one with *Animations* in a project's
3D view and press *Add to the scene* (or `modstudio anim <project> --add <name>`; `--list --search <words>` lists
them): it becomes an action of that name on the armature, with a key on every frame on each bone the animation moves
(frame 1 is the game's frame 0; the scene is set to 30 frames a second). The action keeps the game's file and
animation as custom properties and has a fake user, so several stay in the scene; pick one in the Action editor to
edit it. Adding the same animation again replaces its action (and the changes made to it). Close the scene in Blender
before adding: saving it there afterwards would drop the new action.

Edit the action with Blender's tools: move keys, add and delete them, use constraints or drivers (the pose they give is
what counts). The build plays every such action (`anim_scene.py`, from `prep_for_game.py`: `build\anim_edits.json`),
reads each bone's place at every frame of the game's animation, and compares each bone's own translation, rotation
and scale with the game's (`modstudio-core`'s `anim_edit`). A bone whose translation, rotation or scale changed gets
new curves for that, with a key at every frame; the rest of the animation file stays as the game has it. The build
report lists each animation changed ("Animations changed"), and *Animations* on *Your mod* plays the result (with the
cloth following, with *Cloth physics* on).

A bone the action moves that the game's animation has no track for (a new bone, or one of the game's the animation
leaves at rest) gets a track in it: the build lists them ("track(s) added"). A new bone animated this way moves in
game in that animation; in the others it follows its parent. Cutscene animations too: where the model's animations
have a skeleton file of their own (the player's shared event animations: bottles, chests, items, the ocarina), the
build adds the new bones to it as well.

**Your own animations, any length.** An action plays as long as its frame range: its manual frame range where it
has one (the Action panel), else to its last key; frame 1 is the game's frame 0. An action of another length than
the game's animation gives the animation that length, every bone written as the action has it. So to replace one of
the game's animations with your own (a new idle, a pose, a dance), add it to the scene, delete the action's keys
and animate it as you like, as long as you like. Any action can stand for one too: give it the custom properties
`game_anim_file` (`Model/Player_Adult_04_Animation.anim.bfres.zs`) and `game_anim_name` (`Wait`). The game picks
animations by name, so a new one replaces one of its own; there are no new names. The game's events for an
animation (sounds, effects and the like at given frames, `AnimationEvent/Animation/*.baev`) stay at their frames:
the build warns where the length changed, and events past a shortened animation's end don't come.

What isn't written (the build says so where it applies):
- Motion between whole frames: keys are read at every frame. A few of the game's curves (some bosses') have keys
  between frames; a bone changed in those loses that detail.
- NLA strips: only the action itself is played.

## Materials and textures

The game draws each mesh with its own material and that material's textures; Blender materials don't come
along. So the build bakes what the scene shows into the model's own textures (the ones named after the model,
e.g. `Mt_Skin_Npc_U_GreatFairy_Alb`; shared `CmnTex_*` and detail textures are never baked into), and takes
painted textures as they are. Nothing needs configuring for this:

- **Custom materials.** Give the faces you change their own material (anything not named like the mesh's game
  material; a `.001` copy counts as the game material). Shader nodes, extra UV maps, attributes and masks all
  work: it's baked as Blender renders it.
  1. *Which faces change*: the faces are baked twice into a scratch layout, with their material and with the
     game material: base colour, normals and opacity. Faces that differ, plus one ring of faces around them
     (`grow`), are baked; the rest keep their original UVs. (A material that blends a change in with a mask only
     costs texture space where the mask is.)
  2. *New UV layout*: those faces get a new unwrap packed into the free space of the texture, around the islands
     of **every** mesh whose material uses the same textures (e.g. body, finger nails and leaves on the Great
     Fairy's skin textures). Stacked and mirrored UVs are handled. The original islands stay byte-identical.
  3. *Bake*, for each texture of the game material: `_Alb` gets the base colour (alpha: the material's opacity,
     where the texture has alpha; for a material the game draws opaque, whose alpha is data, the original's
     alpha sampled where the face was; a texture the game tints gets a warning, as the baked colour would be
     tinted again), `_Nrm` the tangent-space normals, the rest (AO, roughness, thickness, ...)
     the original texture sampled where the face was. Where the colour changed (e.g. leaves turned into skin),
     those maps instead take the values the original texture has where its colour is similar (skin's AO and
     roughness, not the leaves' that were there), blending with the sampled ones as the change fades. Merge-rule
     materials with `source_uv` settings keep their own sampling. Metallic and specular settings don't darken
     the colour.
- **Painted textures.** If a scene image of any texture the model uses differs from the game's, it's used:
  painted in Blender, edited in another program, or a new picture opened in the texture's image node (whatever
  its file is called) or named after the texture. Pack or save the image so the `.blend` has it. A texture not
  named after the model (props' textures are often named after their material, e.g. `Kokiri_WoodBoard_A_01_Alb`;
  `CmnTex_*` ones are shared) may be used by other models too: they all get the painted version, and the build
  warns. Putting a new picture in a game material's image node doesn't count as changing the material.
- **Changes inside a game material** (new nodes in `Mt_Face`, e.g. a mask that recolours part of the texture,
  or a changed value, link or image) are baked the same way: the material counts as a custom one, and the faces
  that look different are moved and baked. `make_scene.py` stamps each material with a fingerprint of its nodes
  so the build sees any change; in scenes made before that, only nodes the import doesn't make are noticed. A
  change that doesn't show in colour, normals or opacity (e.g. roughness) is reported: it doesn't reach the game.
- **Colour versions.** Some shared townsfolk models have their clothes texture in up to 14 colours
  (`..._Alb.0`, `.1`, ...; the game picks one per character). The scene shows version 0; the build decodes the
  others and bakes the moved faces into every one: for each version the scene's images of version 0 show that
  version while baking, so a material that mixes in the original colour (stripes over the shirt) comes out in
  each character's colour. A painted texture changes version 0 only.
- Bakes keep clear of this model's meshes only. A texture file another model also uses (unusual for the
  model's own textures: they're named after the model) isn't checked.

The log lists per mesh how many faces were baked, the new layout (`resolution_vs_original`: texel size of the
baked faces relative to the rest; a warning below 0.5) and per texture the share of pixels changed.
`prep_report.json` has the details.

## Project file

`project.json`, in the project's folder. Paths are relative to that folder (absolute ones work too, so project
files of the older Python pipeline load as they are; their `tools`, `game_romfs` and `toolbox_options` are
ignored: those are settings now).

| Key | |
|---|---|
| `name` | the mod's name: its folder in Hookshot's mods folder |
| `model` | model to replace, relative to the game's romfs |
| `blend` | Blender scene |
| `work_dir` | optional: intermediate files and logs (default `build`) |
| `mod_dir` | optional: the mod; files go to `mod_dir\romfs\...` (default `mod`) |
| `install_dir` | optional: where it's installed (default `<mods>\<name>`) |
| `prep.armature` | armature object name |
| `prep.max_weights` | bone weights per vertex (at least 8 are kept) |
| `prep.merge` | optional list of rules, see below |
| `prep.lods` | `"decimate"` (default): an edited mesh's lower LODs are made from it with Blender's Decimate, in the proportions of the game's own LODs (`prep.lod_symmetry`, default true; `prep.lod_weld`, a weld distance first, default off); `"full"`: every LOD gets the full mesh. Meshes kept as the game's keep the game's LODs either way |
| `prep.join` | optional `{"<new mesh>": "<game mesh>"}`: where a mesh the game model doesn't have goes (default: the game mesh with its material) |
| `prep.grow` | rings of faces baked around the changed ones (default 1) |
| `prep.color_threshold`, `normal_threshold`, `opacity_threshold` | how different a face must look to be baked (defaults 3/255, 0.02, 3/255) |
| `prep.samples`, `bake_margin`, `probe_size`, `pack_grid`, `pack_margin` | bake samples (4), bake margin in pixels (3), scratch layout size (2048), packing grid (512), space between islands (0.006) |
| `check` | optional settings of step 5: `color_tolerance` (out of 255, default 24), `min_pixels` (smallest area reported, default 80), `pose_degrees` (test pose, default 12), `resolution` (default 1024) |

A merge rule is only needed to override the automatic choice for one mesh: all faces of its extra materials are
baked (no detection, unless `"detect": true`), with per-material settings:

```json
{
  "mesh": "Skin_Body_W__Mt_Skin",
  "into_material": "Mt_Skin",
  "materials": {
    "Mt_Skin_BareArms_Test": { "source_uv": "BareArmSourceUV", "source_weight": "BareArmSourceWeight" }
  }
}
```

- `into_material`: game material the faces end up on (default: the game mesh's material).
- `materials`: optional per extra material. Textures other than `_Alb`/`_Nrm` (AO, Gn2, Thc, ...) can't be
  baked from Blender materials; they are filled by sampling the original texture, by default through the
  faces' own UVs (where they were in the texture). `source_uv` names another UV map to sample through (for new
  geometry whose UVs don't point anywhere useful), blended by the `source_weight` attribute (0 = the original's
  typical value, 1 = sampled); `"source": "median"` uses the typical value.
- Optional `textures` (list of texture names to bake; default: the model's own textures of the material),
  `roles` (`{"<texture>": "color" | "normal" | "aux"}`), `uv` (game UV map; default: the first) and `grow`.

## Settings

`settings.json` beside the program (the app's and the CLI's are one file when they sit in one folder, as in
`target/release`; `MODSTUDIO_SETTINGS` or the CLI's `--settings` name another). The app's **Settings** page writes
it; `modstudio settings --hookshot <Hookshot folder> --workspace <dir>` too.

| Key | |
|---|---|
| `game_romfs` | the game's files, `<Hookshot>\romfs`. Only read. |
| `install_mods` | Hookshot's mods folder, `<Hookshot>\mods` |
| `workspace` | where projects are kept, one folder each |
| `tools.blender` | Blender 5 |
| `game_version` | optional, e.g. `"111"`, shown on the settings page; else read from the name of the game's own size table |

## Notes

- Meshes are matched to the game's by name (`<mesh>__<material>`, as the export names them). The model is
  edited in place, so a **new mesh** is joined into a game mesh, with that mesh's UV maps and colour layers
  (vertex colours it lacks are copied from the nearest vertices: game meshes keep shading data there):
  - on a game material (a beard on the hair material): the game mesh with that material (the nearest of
    several);
  - on a new material (a hat, a bracelet): among the game meshes near it with textures of their own, the
    nearest whose textures have room to bake it at half their resolution or better (else the one with the most
    room), a skinned one if the new mesh bends with several bones. Its faces are always baked into that mesh's
    textures; the log names the choice and the others it weighed.
  To choose yourself: `"prep": {"join": {"<new mesh>": "<game mesh>"}}` in the project file. The new mesh
  keeps its bone weights (up to the target's skin count), and is drawn with the target's material.
- A mesh may use any number of materials: the game gets one, its own, with the others baked into its textures.
- **Bones.** The game's bones are kept as they are; new ones are added:
  - A **new bone** (e.g. for an antenna; added in edit mode, parented, weighted): the build adds it to the
    skeleton, on its parent (the nearest bone above it; the game's root for one without), at its place relative to
    that parent as the scene has it, and the meshes keep their weights on it (the build lists the bones added).
    In game it follows its parent (as the game's own bones do that their animations don't know), except in the
    animations you give it motion in (*Editing animations*).
  - A new bone named **`Ph_...`** (the game's own prefix for bones its physics moves) or with **Simulate as cloth**
    ticked, hanging from one that isn't, is simulated: the build makes it a part of the model's cloth file, a chain
    down the bones under it that are simulated too (a strip of particles two wide, the top fixed to the bone above,
    each bone set from it), and lists it ("new part"). The tick box is in the Bone tab's *Mod Studio* panel when the
    app opens the scene (`scene_tools.py`); it is the bone's custom property `modstudio_cloth`, so a scene opened
    otherwise shows it under *Custom Properties* (or add it there: a boolean of that name, ticked).
    It swings as a pendulum from its top (hanging straight down when still), within half its length of where its
    parent would carry it; with a *Stiffness* it springs back to the angle it was made at instead (a bone that
    sticks out: it bounces and settles where it was, sagging a little under gravity). Make the last bone as long as what hangs from it: the build reads its tip from the
    scene. It meets the model's colliders within its reach (the nearest 22; not the ones it starts inside of, such
    as those of the bone it hangs from); the build lists them. It needs the model to have a cloth file.
    **Its settings**, on the chain's top bone (ticking the box adds them, or the panel's *Cloth settings* button
    on a `Ph_` bone; custom properties, so they can be set without the panel too): *Swing* (`modstudio_cloth_swing`, 0.5: how far each point may
    swing from where the bone above would carry it, as a share of its distance down the chain), *Stiffness*
    (`modstudio_cloth_stiffness`, 0: how firmly it keeps the shape it was made in, its first bone's angle to the
    bone it hangs from and the angles at its joints; 0 hangs and swings freely; at 0.3 a bone sticking out sideways
    sags a degree or two and bounces back, at 1 it barely moves; small bones sag more: raise it, or lower
    *Gravity*), *Gravity* (`modstudio_cloth_gravity`, 1: the game's times this) and *Colliders*
    (`modstudio_cloth_colliders`: `auto`, the nearest as above; `none`; or collider names, commas between, the
    objects of the scene's Cloth collection). Rigid meshes (one bone per vertex: eyes) can't go on a new bone; their weights go to the
    nearest parent that can hold one.
  - A **moved bone** (in edit mode): the game's animations set each animated bone's own position (the
    townsman's animations hold the rest positions of most of his bones, `examples/anim_probe.rs`), so it would
    be put back. The mesh stays as modelled and bends around the bone's place in the game; the log lists moved
    bones. Reshape the mesh instead, or turn on the project's *Fit the animations to moved bones*
    (`modstudio retarget <project> --proportions on`): then the model takes the scene's bone places (each bone's
    rotation stays the game's), and every animation the model plays and its cloth file are fitted to them
    (docs/plan.md, *Retargeting*). A uniformly smaller or larger armature is then taken as meant, unless its size is
    a power of ten (a glTF import's unit scale).
  - **Scene size.** The model has to be at the game's size: the game keeps its skeleton, so a model built 100
    times larger is drawn 100 times larger around it (the camera ends up inside it and it looks like nothing is
    there). Keep the scene's unit scale at 1: Blender's glTF import into a scene with unit scale 0.01 makes the
    model 100 times larger, and a scaled armature does the same. When the scene's skeleton is the game's at
    another size, the build takes the model back to the game's size and warns ("The scene is 100 times the
    game's size ..."). Models with a single bone (props) can't be told apart from a deliberately larger prop:
    they're built as the scene has them.
- Normal maps are baked in Blender's tangent space (+Y), the same convention the scene's
  "Reconstruct RG Normal" node group reads them with.
- Vertex colours: each of a mesh's colour sets is a float colour layer named after it, `_C0`, `_C1`, ... with the
  game's values as they are (game meshes keep data there: hair shading, values above 1 or below 0). Paint those
  layers; a new mesh joined into a game mesh gets them from the nearest vertices. Scenes made before these layers
  have 8-bit layers ("Color"), which still build.
- "the game mesh has vertex colours, this mesh has none" is fine for a mesh you haven't painted: white is written.
- `make_scene.py --fbx` and `prep_for_game.py`'s `fbx_name` are the older Switch Toolbox route; the build no
  longer uses them.

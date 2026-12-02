<script lang="ts">
  import { onDestroy } from "svelte";
  import { api, message, type BuildReport, type ProjectView, type RetargetOptions, type SettingsView } from "../lib/api";
  import { ago, base, count } from "../lib/format";
  import { go } from "../lib/nav.svelte";
  import { Task } from "../lib/task.svelte";
  import TaskLog from "../lib/TaskLog.svelte";
  import Viewer from "../lib/Viewer.svelte";

  let { file, settings }: { file: string; settings: SettingsView } = $props();

  let view = $state<ProjectView | null>(null);
  let error = $state<string | null>(null);
  let check = $state(true);
  let notice = $state<string | null>(null);
  const task = new Task();
  let showLog = $state(false);

  let tab = $state<"mod" | "game">("mod");
  let glb = $state<ArrayBuffer | null>(null);
  let previewError = $state<string | null>(null);
  let loadingPreview = $state(false);
  let images = $state<{ path: string; url: string }[]>([]);
  let bigImage = $state<string | null>(null);

  const report = $derived<BuildReport | null>(view?.last_build ?? null);
  const built = $derived(!!report?.ok);
  const stale = $derived(
    !!view?.summary.blend_saved && !!view?.summary.last_build && view.summary.blend_saved > view.summary.last_build,
  );
  const canBuild = $derived(settings.status.problems.length === 0);

  async function load() {
    try {
      view = await api.getProject(file);
      error = null;
      if (!view.last_build?.ok) tab = "game";
      void loadPreview();
      void loadImages();
    } catch (e) {
      error = message(e);
    }
  }

  async function loadPreview() {
    if (!view) return;
    const which = tab;
    glb = null;
    previewError = null;
    loadingPreview = true;
    try {
      const data = await api.modelPreview(view.data.model, which === "mod" ? view.mod_romfs : undefined);
      if (tab === which) glb = data;
    } catch (e) {
      if (tab === which) previewError = message(e);
    } finally {
      if (tab === which) loadingPreview = false;
    }
  }

  function dropImages() {
    for (const i of images) URL.revokeObjectURL(i.url);
    images = [];
  }

  async function loadImages() {
    dropImages();
    const paths = view?.last_build?.check?.images ?? [];
    const loaded = [];
    for (const path of paths) {
      try {
        const data = await api.readImage(path);
        loaded.push({ path, url: URL.createObjectURL(new Blob([data], { type: "image/png" })) });
      } catch {
        // (an older build's pictures may be gone)
      }
    }
    images = loaded;
  }

  onDestroy(dropImages);

  async function build(install: boolean) {
    if (!view) return;
    showLog = true;
    notice = null;
    const result = await task.run<BuildReport>(install ? "Build and install" : "Build", "build_project", {
      file,
      install,
      check,
    });
    if (result && !result.ok) task.error = result.error ?? "The build failed";
    await load();
    if (result?.ok) {
      tab = "mod";
      void loadPreview();
    }
  }

  async function openBlender() {
    notice = null;
    try {
      await api.openInBlender(file);
      notice = "Blender is opening the scene. Save it there (Ctrl+S), then come back and build.";
    } catch (e) {
      notice = message(e);
    }
  }

  /** The project's retargeting options, saved as they're changed. */
  async function setRetarget(change: Partial<RetargetOptions>) {
    if (!view) return;
    try {
      view.data = await api.setRetarget(file, { ...(view.data.retarget ?? {}), ...change });
    } catch (e) {
      notice = message(e);
    }
  }
  const setProportions = (on: boolean) => setRetarget({ proportions: on });

  /** The characters a project can take motion from (the Models page's characters and player). */
  let characters = $state<{ path: string; name: string }[]>([]);
  async function loadCharacters() {
    try {
      const list = await api.listModels();
      characters = list.models
        .filter((m) => m.category === "Characters" || m.category === "Player" || m.category === "Enemies")
        .filter((m) => m.path !== view?.data.model)
        .map((m) => ({ path: m.path, name: m.name }));
    } catch {
      characters = [];
    }
  }
  $effect(() => {
    if (view && characters.length === 0) void loadCharacters();
  });

  let confirmCloth = $state(false);

  async function addCloth() {
    confirmCloth = false;
    showLog = true;
    notice = null;
    const colliders = await task.run<number>("Add cloth to the scene", "add_cloth_to_scene", { file });
    if (colliders !== null) {
      notice =
        `The scene has the model's cloth now (${colliders} colliders), in the collection "Cloth": open it in Blender ` +
        `and move or resize the colliders, or change a part's settings (its custom properties). The build writes them ` +
        `into the cloth file; "Cloth physics" on "Your mod" shows the result.`;
    }
    await load();
  }

  /** An animation the 3D view asked to add to the scene, waiting for the go-ahead. */
  let pendingAnim = $state<{ file: string; name: string } | null>(null);
  const pendingInScene = $derived(
    pendingAnim !== null && (view?.data.scene_anims ?? []).includes(`${pendingAnim.file}:${pendingAnim.name}`),
  );

  async function addAnim() {
    const a = pendingAnim;
    pendingAnim = null;
    if (!a) return;
    showLog = true;
    notice = null;
    const added = await task.run<number>("Add an animation to the scene", "add_anims_to_scene", {
      file,
      picks: [[a.file, a.name]],
    });
    if (added !== null) {
      notice =
        `The scene has "${a.name}" now, as an action of that name on the armature (frame 1 is the game's frame 0): ` +
        `open the scene in Blender and change its keys. The build writes the bones you change into the game's ` +
        `animation file; "Animations" on "Your mod" plays the result.`;
    }
    await load();
  }

  function setTab(t: "mod" | "game") {
    if (tab === t) return;
    tab = t;
    void loadPreview();
  }

  $effect(() => {
    void file;
    void load();
  });

  const statusClass: Record<string, string> = { kept: "", replaced: "accent", removed: "bad" };
</script>

<div class="page">
  <button class="ghost small back" onclick={() => go("projects")}>← All projects</button>

  {#if error}
    <div class="notice bad">{error}</div>
  {:else if !view}
    <span class="spinner"></span>
  {:else}
    <header>
      <div>
        <h1>{view.data.name}</h1>
        <div class="muted meta">
          {view.summary.model_name} · scene saved {ago(view.summary.blend_saved)}
          {#if view.summary.installed === true}
            · <span class="okText">installed</span>
          {:else if view.summary.installed === false}
            · installed, turned off
          {/if}
        </div>
      </div>
      <div class="actions">
        <button class="ghost" onclick={() => api.showInFolder(view!.summary.dir)}>Show folder</button>
        <button onclick={openBlender} disabled={!settings.status.blender}>Open in Blender</button>
        {#if view.has_cloth && !view.data.cloth_scene}
          <button
            onclick={() => (confirmCloth = true)}
            disabled={task.running || !settings.status.blender}
            title="Adds the model's colliders and cloth settings to the Blender scene, to edit there"
            >Add cloth to the scene</button
          >
        {/if}
        <button onclick={() => build(false)} disabled={task.running || !canBuild}>Build</button>
        <button class="primary" onclick={() => build(true)} disabled={task.running || !canBuild}>Build and install</button>
      </div>
    </header>

    <div class="options">
      <label><input type="checkbox" bind:checked={check} disabled={task.running} /> Compare the result with the scene</label>
      <label
        title="Bones moved in the scene keep their new places: the model's skeleton takes them, and every animation it plays and its cloth are fitted to them (a character made smaller or a child, say). Off: the game keeps its skeleton and puts moved bones back."
        ><input
          type="checkbox"
          checked={!!view.data.retarget?.proportions}
          disabled={task.running}
          onchange={(e) => setProportions(e.currentTarget.checked)}
        /> Fit the animations to moved bones</label
      >
      <label
        title="The model's animations that this character also has (by name) are taken from it, fitted to the model's skeleton: another character's motion (a child's walk and idles for adult Link, say)."
        >Motion from
        <select
          value={view.data.retarget?.motion_from ?? ""}
          disabled={task.running}
          onchange={(e) => setRetarget({ motion_from: e.currentTarget.value || null })}
        >
          <option value="">its own</option>
          {#each characters as c (c.path)}<option value={c.path}>{c.name}</option>{/each}
        </select></label
      >
      {#if view.data.retarget?.motion_from}
        <label
          title="Also take the clips the other character has at another length. The game's sounds and effects for those clips stay at their frames, so they can come early or late."
          ><input
            type="checkbox"
            checked={!!view.data.retarget?.motion_other_lengths}
            disabled={task.running}
            onchange={(e) => setRetarget({ motion_other_lengths: e.currentTarget.checked })}
          /> also those of another length</label
        >
      {/if}
      <label
        title="The moves this character has that the model lacks (by name) are added to the model's animation files, fitted to its skeleton: adult Link's hammer swings for child Link, say. The game plays them where the model's animation sequence asks for them by name."
        >Add moves it lacks from
        <select
          value={view.data.retarget?.add_from ?? ""}
          disabled={task.running}
          onchange={(e) => setRetarget({ add_from: e.currentTarget.value || null })}
        >
          <option value="">none</option>
          {#each characters as c (c.path)}<option value={c.path}>{c.name}</option>{/each}
        </select></label
      >
      {#if view.data.retarget?.add_from}
        <label title="Only the moves whose names hold one of these words (spaces between them); empty: all of them, which can add a lot."
          >only
          <input
            type="text"
            placeholder="e.g. Hammer Movable"
            value={view.data.retarget?.add_filter ?? ""}
            disabled={task.running}
            onchange={(e) => setRetarget({ add_filter: e.currentTarget.value.trim() })}
          /></label
        >
      {/if}
      {#if stale}<span class="pill warn">The scene changed since the last build</span>{/if}
      {#if !canBuild}<span class="pill warn">Finish the setup in Settings to build</span>{/if}
    </div>
    {#if confirmCloth}
      <div class="notice">
        This changes {view.summary.blend} (Blender keeps the scene as it was as a .blend1 file beside it). If the scene is
        open in Blender, save and close it there first: saving it there afterwards would drop the cloth again.
        <div class="confirm">
          <button class="primary small" onclick={addCloth}>Add the cloth</button>
          <button class="ghost small" onclick={() => (confirmCloth = false)}>Cancel</button>
        </div>
      </div>
    {/if}
    {#if pendingAnim}
      <div class="notice">
        Adds the game's animation "{pendingAnim.name}" to {view.summary.blend} as an action (Blender keeps the scene as it
        was as a .blend1 file beside it). If the scene is open in Blender, save and close it there first: saving it there
        afterwards would drop the action again.
        {#if pendingInScene}
          The scene has it already: adding it again replaces that action, and the changes made to it.
        {/if}
        <div class="confirm">
          <button class="primary small" onclick={addAnim} disabled={task.running || !settings.status.blender}
            >{pendingInScene ? "Replace it" : "Add it"}</button
          >
          <button class="ghost small" onclick={() => (pendingAnim = null)}>Cancel</button>
        </div>
      </div>
    {/if}
    {#if notice}<div class="notice">{notice}</div>{/if}

    {#if showLog && (task.running || task.events.length || task.error)}
      <TaskLog {task} onclose={() => (showLog = false)} />
    {/if}

    <div class="body">
      <section class="preview">
        <div class="tabs">
          <button class="tab" class:on={tab === "mod"} disabled={!built} onclick={() => setTab("mod")}>Your mod</button>
          <button class="tab" class:on={tab === "game"} onclick={() => setTab("game")}>The game's model</button>
        </div>
        <div class="view">
          <Viewer
            {glb}
            loading={loadingPreview}
            error={previewError}
            empty="Build the mod to see it here"
            cloth={{ path: view.data.model, overlay: tab === "mod" ? view.mod_romfs : undefined }}
            addAnim={(a) => (pendingAnim = a)}
            sceneAnims={view.data.scene_anims ?? []}
          />
        </div>
      </section>

      <section class="report">
        {#if !report}
          <div class="card pad">
            <h2>Not built yet</h2>
            <ol class="steps muted">
              <li><strong>Open in Blender</strong> and edit the scene: shapes, materials, paint.</li>
              <li>Save it in Blender.</li>
              <li><strong>Build and install</strong>: the studio bakes your changes into the game's textures, rebuilds the model, checks it against your scene and puts it in Hookshot's mods folder.</li>
              <li>Restart Hookshot to see it.</li>
            </ol>
          </div>
        {:else}
          <div class="card pad summary">
            {#if report.ok}
              <div class="line"><span class="pill ok">Built</span> {ago(report.finished)} in {Math.round(report.seconds)} s</div>
              {#if report.installed}
                <div class="muted small">Installed to {report.installed}. Restart Hookshot to see it.</div>
              {:else}
                <div class="muted small">Not installed by this build.</div>
              {/if}
            {:else}
              <div class="line"><span class="pill bad">Failed</span> {ago(report.finished)}</div>
              <div class="notice bad">{report.error}</div>
            {/if}
          </div>

          {#if report.check}
            <div class="card pad">
              {#if report.check.matches}
                <div class="line"><span class="pill ok">✓</span> The result looks like your scene: four sides, at rest and in a test pose.</div>
              {:else}
                <div class="line"><span class="pill warn">!</span> The result looks different from your scene in {count(report.check.differences.length, "place")}:</div>
                <ul class="diffs">
                  {#each report.check.differences as d, i (i)}
                    <li><strong>{d.meshes.join(", ")}</strong> <span class="muted">{d.view}, {d.pose}: {d.kind}, {d.pixels} px</span></li>
                  {/each}
                </ul>
                {#if images.length}
                  <div class="muted small">Scene · result · differences in red:</div>
                  <div class="images">
                    {#each images as img (img.path)}
                      <button class="thumb" onclick={() => (bigImage = img.url)} title={base(img.path)}>
                        <img src={img.url} alt={base(img.path)} />
                      </button>
                    {/each}
                  </div>
                {/if}
              {/if}
              {#if report.check.not_compared.length}
                <div class="muted small">Not compared exactly: {report.check.not_compared.join(", ")}</div>
              {/if}
            </div>
          {/if}

          {#if report.warnings.length}
            <div class="card pad">
              <h3>Warnings</h3>
              <ul class="warnings">
                {#each report.warnings as w, i (i)}<li>{w}</li>{/each}
              </ul>
            </div>
          {/if}

          {#if report.meshes.length}
            <div class="card pad">
              <h3>Meshes</h3>
              <table>
                <thead><tr><th>Mesh</th><th></th><th class="num">Vertices</th><th class="num">LODs</th></tr></thead>
                <tbody>
                  {#each report.meshes as m (m.name)}
                    <tr>
                      <td>
                        {m.name}
                        {#if m.joined?.length}<div class="muted small">+ {m.joined.join(", ")}</div>{/if}
                      </td>
                      <td><span class="pill {statusClass[m.status] ?? ''}">{m.status}</span></td>
                      <td class="num">
                        {#if m.vertices !== m.game_vertices}<span class="muted">{m.game_vertices.toLocaleString()} →</span>{/if}
                        {m.vertices.toLocaleString()}
                      </td>
                      <td class="num">{m.lods}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}

          {#if report.cloth?.length}
            <div class="card pad">
              <h3>Cloth changed</h3>
              <ul class="warnings">
                {#each report.cloth as c, i (i)}<li>{c}</li>{/each}
              </ul>
            </div>
          {/if}

          {#if report.added_bones?.length}
            <div class="card pad">
              <h3>Bones added</h3>
              <ul class="warnings">
                {#each report.added_bones as b, i (i)}<li>{b}</li>{/each}
              </ul>
            </div>
          {/if}

          {#if report.moved_bones?.length}
            <div class="card pad">
              <h3>Skeleton changed</h3>
              <p class="muted">
                {report.moved_bones.length} bone(s) at the scene's places; the model's animations and cloth fitted to them
              </p>
              <ul class="warnings">
                {#each report.moved_bones.slice(0, 12) as b, i (i)}<li>{b}</li>{/each}
                {#if report.moved_bones.length > 12}<li>...</li>{/if}
              </ul>
            </div>
          {/if}

          {#if report.retargeted?.length}
            <div class="card pad">
              <h3>Animations fitted</h3>
              <ul class="warnings">
                {#each report.retargeted as c, i (i)}<li>{c}</li>{/each}
              </ul>
            </div>
          {/if}

          {#if report.motion?.length}
            <div class="card pad">
              <h3>Motion taken</h3>
              <ul class="warnings">
                {#each report.motion as c, i (i)}<li>{c}</li>{/each}
              </ul>
            </div>
          {/if}

          {#if report.added_clips?.length}
            <div class="card pad">
              <h3>Moves added</h3>
              <ul class="warnings">
                {#each report.added_clips as c, i (i)}<li>{c}</li>{/each}
              </ul>
            </div>
          {/if}

          {#if report.animations?.length}
            <div class="card pad">
              <h3>Animations changed</h3>
              <ul class="warnings">
                {#each report.animations as c, i (i)}<li>{c}</li>{/each}
              </ul>
            </div>
          {/if}

          {#if report.textures.length}
            <div class="card pad">
              <h3>Textures changed</h3>
              <table>
                <tbody>
                  {#each report.textures as t (t.name)}
                    <tr><td>{t.name}</td><td class="muted">{t.width}×{t.height}</td><td class="muted">{t.from} → {t.to}</td></tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        {/if}
      </section>
    </div>
  {/if}
</div>

{#if bigImage}
  <button class="lightbox" onclick={() => (bigImage = null)} title="Close">
    <img src={bigImage} alt="Scene, result and differences" />
  </button>
{/if}

<style>
  .confirm {
    display: flex;
    gap: 8px;
    margin-top: 8px;
  }
  .page {
    height: 100%;
    overflow: auto;
    padding: 16px 24px 24px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .back {
    align-self: flex-start;
    margin-left: -10px;
  }
  header {
    display: flex;
    justify-content: space-between;
    align-items: flex-end;
    gap: 16px;
    flex-wrap: wrap;
  }
  .meta {
    margin-top: 2px;
  }
  .okText {
    color: var(--ok);
  }
  .actions {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .options {
    display: flex;
    gap: 14px;
    align-items: center;
    flex-wrap: wrap;
    font-size: 13px;
  }
  .options label {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  .body {
    display: grid;
    grid-template-columns: minmax(360px, 1.1fr) minmax(340px, 1fr);
    gap: 14px;
    align-items: start;
  }
  .preview {
    position: sticky;
    top: 0;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .tabs {
    display: flex;
    gap: 4px;
  }
  .tab {
    background: transparent;
    border-color: transparent;
    color: var(--muted);
  }
  .tab.on {
    background: var(--panel-2);
    border-color: var(--border);
    color: var(--text);
  }
  .view {
    height: min(62vh, 620px);
  }
  .report {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: 0;
  }
  .pad {
    padding: 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .line {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .small {
    font-size: 12.5px;
  }
  .steps {
    margin: 0;
    padding-left: 20px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .steps strong {
    color: var(--text);
  }
  .diffs,
  .warnings {
    margin: 0;
    padding-left: 18px;
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 13px;
  }
  .warnings li {
    color: var(--warn);
  }
  .images {
    display: grid;
    grid-template-columns: 1fr;
    gap: 8px;
  }
  .thumb {
    padding: 0;
    border-radius: 8px;
    overflow: hidden;
    background: var(--panel-2);
  }
  .thumb img {
    display: block;
    width: 100%;
  }
  .lightbox {
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.8);
    border: none;
    border-radius: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 32px;
    z-index: 10;
  }
  .lightbox img {
    max-width: 100%;
    max-height: 100%;
  }
</style>

# AssetTray

A searchable shelf for your 3D models. Point AssetTray at the folders that hold your models, and it renders a thumbnail of every model, tags each one, and gives you a fast window to search, filter, and get the file where you need it: drag it into Explorer, Blender or Resonite, copy it, or open it in a viewer.

It can also hold 2D sprites: images, sprite sheets, GIFs and numbered frame files, and plays them.

Windows only. Built with Rust, wgpu and egui.

- **Input:** folders with model files, as many as you like: `.glb`, `.gltf`, `.vrm`, `.fbx`, `.obj`, `.stl`, `.ply`. A folder can hold sprites (`.png`, `.gif`, `.apng`) instead, or both.
- **Processing:** thumbnails, automatic tags and (optionally) AI tags, for new and changed files only.
- **What you get:** a file browser for 3D models with full-text search, tag filters and many ways to grab a file.

## Features

**Folders and formats**
- Add folders with **Add folder…** or by dropping them on the window. They're checked for new, changed and deleted files every time AssetTray starts.
- **Formats:** glTF (`.glb`, `.gltf` with separate files, `.vrm`), FBX and OBJ (read by [ufbx](https://github.com/ufbx/ufbx), with materials, textures, skeletons and animations), STL and PLY.
- **One model, many formats.** Files with the same name in the same folder (`chair.fbx`, `chair.glb`, `chair.obj`) are one model. The top left corner of every thumbnail names its formats, the shown file's first.
  - The thumbnail and details come from the file that tells the most: animations, then skeleton, then textures, then materials. On a tie, the richer format wins (glTF, FBX, OBJ, PLY, STL).
  - Every format stays reachable from the details panel.
- Rendering runs in the background with a progress bar and Cancel, so you can keep browsing while it works.
- Each folder has a **faces -Z (Unreal)** switch for game exports whose models would otherwise be shown from behind.

**Sprites**
- Each folder holds models, sprites or both. The default is models, so texture files don't show up as sprites. Select a folder in the **Folders** panel to change it, or use the [command line](#command-line). If a new folder has no models but images, AssetTray says so.
- A sprite is always its own entry: `chair.png` and `chair.glb` in one folder are two entries, and so are `walk.png` and `walk.gif`.
- **Numbered frames are one animated sprite.** `walk_01.png`, `walk_02.png`, `walk_03.png` become `walk`, if there are at least 3, no number is missing or used twice, and all images have the same size. Otherwise each file is its own sprite.
- **Sprite sheets, GIF and APNG** are animated sprites, too. See [where frames come from](#sprite-frames).
- **Playback:** an animated sprite plays when you rest the pointer on it, and in the details panel when you select it. There you can pause, step through the frames, change the speed (0.25x to 4x, only for looking at it) and choose one of its clips. Space pauses, the left and right arrow keys step, unless you are typing.
- **Play all**, next to the thumbnail size, plays every animated sprite in view at once. It is off at first and remembered. It uses more memory and processor time, so turn it off if the window gets slow. The tiles stand still while you work in another window. They share up to 256 MB of graphics memory: if many are in view, the long ones leave out frames but keep their speed, and if that is not enough, some keep their still picture.
- **Corrections:** if the frames are wrong, set columns, rows, number of frames and speed with **Correct frames** in the details panel. They are kept, also when the file is processed again or its folder is removed and added again.
- **Ungroup** in the details panel splits an animation into single sprites, **Group again** on one of them undoes it.
- If a frame of a known animation goes missing later, it stays one entry (and keeps your tags) and gets the tag `incomplete`.
- In a folder with both, images listed as [original textures](#original-textures-optional) of a model are left out.
- Thumbnails keep transparency and the original pixels. Images over 512 pixels are shrunk. An animation shows the frame with the most in it, not the whole sheet.
- The window shows sprites with sharp pixels, enlarged by whole numbers only. The number in the top right corner of a thumbnail is the frame count.
- Sprites get the same path, name, format and colour tags as models, plus `animated` or `static`. Clip names can be searched, too. They get no AI tags.

**Thumbnails**
- Each model is rendered on the GPU from a 3/4 front view, about 30 files a second on a mid-range card.
- Thumbnails show textures, cut-outs, transparency and emissive parts. Rigged models are shown in their rest pose.
- Point (pixelated) texture filtering by default, or linear.

**Tags**
- **Automatic tags:**
  - `root:` (the folder you added) and `folder:` (its first subfolder)
  - `format:` for each format the model comes in
  - words from the folder path and file name (camelCase and `_` are split)
  - `static` / `rigged` / `animated`
  - `size:tiny` to `size:huge`
  - `transparent`, `cutout`, `emissive`, `doublesided`, `untextured`
  - `color:` (the main colours of the thumbnail)
- **AI tags (optional):** a local image model (SigLIP 2) looks at each thumbnail and adds tags such as `ai:chair` (plus its group, `ai:furniture`), `material:wood` and `form:handheld`.
  - It runs on your PC.
  - You can edit its word list. Re-tagging after an edit takes seconds.
- **Your own tags:** add them to any model. They stay when models are processed again.

**Search and filters**
- Words match names, tags, materials and animation names, including partial words.
- Exact tags (`ai:chair`, `format:fbx`), exclusions (`-cutout`), phrases (`"office chair"`) and numbers (`tris<5000`, `clips>10`, `height>2`, `mb>50`).
- A dropdown suggests tags while you type.
- Filter chips show the most common tags in the current results. Click one to keep only those, right-click to hide them, click again to undo.

**Getting the file**
- **Drag** a thumbnail out of the window to copy the file into Explorer, Blender, Resonite or any app that takes files. A sprite gives Resonite a `.resonitepackage` and every other app a GIF, or the image file if it doesn't move. See [dragging sprites](#dragging-sprites).
- **Touch screens:** swipe to scroll, also over thumbnails; tap to select, press and hold for the menu. Dragging files out needs a mouse: Windows doesn't let a finger do it, so use **Copy file** in the menu.
- **Files** in the details panel lists every format of the model. Drag any of them out, or right-click for more.
- **Frames** in the details panel lists the files of an animated sprite. Drag one out to get that original file, such as the whole sheet or a single frame.
- **Textures** in the details panel lists the original image files of a model, also swap textures that aren't embedded in it, if its exporter [listed them](#original-textures-optional). Drag them out, or use **Copy all files**.
- **Double-click** to open the model in [F3D](https://f3d.app) if it's installed, otherwise in the default app. Sprites always open in the default app.
- **Right-click** or use the buttons in the details panel: Open, Show in Explorer, Copy path, Copy file (then paste it anywhere).
- **Command-line search** (`assettray search …`) prints matching paths for scripts.

**Window**
- The details panel shows size, triangle count, bones, tags and animation names; for sprites the pixel size, frames and speed, and where those come from.
- Keys: ↑/↓ scroll a row, PgUp/PgDn a page, Home/End jump to the top or bottom.
- Middle-mouse autoscroll works like in a browser.
- The look is a terminal-style UI (the Avipack TUI design system): one monospace font, 1px line boxes, square corners and purple for what is selected. The top row is also the title bar: drag an empty part of it to move the window, double-click it to fill the screen. Light or dark follows Windows.

## Install

### What you need

- Windows 10 or 11 and a graphics card with DirectX 12 or Vulkan.
- [Rust](https://rustup.rs) (stable) and the Visual Studio C++ build tools to build it (ufbx is a C library).
- Optional: [F3D](https://f3d.app) for quick 3D previews: `winget install f3d-app.f3d`.
- Optional, for AI tags: [Python](https://www.python.org/downloads/) 3.10 or newer. Tick "Add python.exe to PATH" when you install it. An NVIDIA card makes tagging fast; without one it runs on the CPU, slower.

### Build

```powershell
git clone https://github.com/higepup/modelshelf
cd modelshelf
cargo build --release
```

The program is `target\release\assettray.exe`. You can copy it anywhere; it needs no other files.

To find it from the Start menu, add a shortcut:

```powershell
$s = (New-Object -ComObject WScript.Shell).CreateShortcut("$([Environment]::GetFolderPath('Programs'))\AssetTray.lnk")
$s.TargetPath = "$PWD\target\release\assettray.exe"
$s.Save()
```

## Usage

### First start

1. Open AssetTray.
2. Click **Add folder…** (or drop a folder on the window). AssetTray finds every model in it and its subfolders and renders them, with a progress bar at the bottom. Thumbnails show up as they are done.
3. Add more folders the same way. They appear in the **Folders** panel on the left; the **Folders** button at the top shows or hides it.
4. Optional: in the Folders panel, click **Set up AI tags…**. It downloads about 5 GB (PyTorch and the image model) into the library, then tags every model.

Next time you open AssetTray, it checks all folders and processes only what is new or changed.

If a folder holds 2D sprites, select it in the Folders panel and choose **sprites** or **both**.

If a folder's thumbnails show models from behind (common with Unreal and other game exports), select the folder and turn on **faces -Z (Unreal)**. The folder is rendered again.

### Finding models

- Type in the search box. ↑/↓ pick a suggestion, Tab or Enter insert it, Esc closes the list.
- Click a filter chip under the search box to narrow down; right-click to leave those out.
- Click a thumbnail to see its details. Click any tag there to search for it.
- Add your own tags in the details panel: type and press Enter. Separate several with commas. × removes one of your tags.

| You type | It finds |
|---|---|
| `chair wood` | names, tags, materials or animation names starting with both words |
| `"office chair"` | that exact phrase |
| `root:props` `size:large` `color:red` `ai:furniture` `material:metal` | models with that exact tag |
| `format:fbx` | models that come in that format (among others) |
| `tag:cozy` `tag:pine*` | any tag, exact or by its start |
| `-cutout` `-root:old` | leave these out |
| `kind:sprite` `kind:model` | only sprites, only models |
| `clips>10` `verts<5000` `tris>1e5` `bones>0` | number filters |
| `height>2` `width<1` `depth<1` `mb>50` | size in metres, file size in MB |

Everything combines, e.g. `ai:chair material:wood -rigged tris<5000`.

### Getting a model out

- Drag the thumbnail to Explorer, Blender, Resonite or another app (it's copied, never moved).
- To get another format of the same model, drag it from **Files** in the details panel.
- Double-click to open it in F3D or the default app.
- Right-click for Open, Show in Explorer, Copy path and Copy file.

### Sprite frames

For each sprite, the first of these that applies tells its frames and their timing:

1. **Your correction**, see below.
2. **GIF and APNG** files hold their own frames and times. Times of 10 ms or less count as 100 ms, as in browsers.
3. **A JSON file** in the sprite folder, or directly in one of the two folders above it:
   - Aseprite exports, with their tags as clips.
   - TexturePacker exports (also for Phaser 3), including trimmed and rotated frames. Pictures named with the same start and a number (`run_1`, `run_2`) are a clip. An atlas without such names is a still.
   - Lists that asset packs bring along, whatever their format: anything that names an image next to a frame size, columns and rows, number of frames, speed (`ms` or `fps`), `loop` or `animations`. It only counts if the cells fill the real image exactly. A list can also give the speed of numbered files.
4. **The file name:** `Sun_strip4.png` is a row of 4 frames.
5. **Numbered files**, one frame each.

Everything else is a still image. If it looks like a sheet, the correction form starts with a guess, but nothing plays until you confirm it: tilesets and icon sheets look the same.

Without a time of its own, an animation plays at 12 frames a second. A clip that is not meant to repeat holds its last frame for half a second and starts over.

**To correct a sprite**, select it and click **Correct frames** (**Set frames** on a still image), then set the columns and rows of the sheet. The preview shows the whole sheet with lines between the frames and unused cells dimmed. For numbered files, GIF and APNG only the speed can be changed.
- Set the number of frames if not every cell is one. Without it, empty cells at the end of the last row are left out.
- 1 column and 1 row means: not an animation. The **Not an animation** button does the same.
- **Reset** goes back to what was detected.
- A new grid replaces the clips by one. A new speed alone keeps them.
- If the image gets another size later, the correction stays, the details panel says so, and the sprite gets the tag `check-frames`. Saving again removes it.

### Dragging sprites

What you get depends on the window you drop a sprite on:

- **Resonite** gets a `.resonitepackage`: the sprite is there as an object, playing. No mod is needed.
- **Every other app** (Explorer, a chat, Blender...) gets a GIF, or the image file if the sprite doesn't move. A sprite that already is a GIF gives that file, unless you corrected its speed.

A thumbnail gives the whole sprite with all its clips, the row under **Drag out** in the details panel the clip that is chosen to play. For the original files, drag them from **Frames** or use **Copy file** in the menu. Models, textures and frames are always dragged as they are.

A GIF has at most 256 colours a frame and no half see-through pixels: fog, glows and soft edges become a pattern of dots. Frames shorter than 1/50 of a second are left out.

For Resonite packages:

- The object is a flat picture, half a metre on its longest side, with sharp pixels. It is visible from both sides and can be grabbed and scaled.
- Resonite plays the cells of one image at a steady speed. If frames show for different times, or the last one is held, some of them are in the image more than once. The timing can be rounded a little.
- The image is at most 4096 pixels wide and high and has at most 1024 cells. Longer animations are shrunk to no less than half their size, then leave out frames. The details panel and the status line say so.
- Packages and GIFs are made in the background. If a big one isn't ready when you drop it, the app waits for it.
- They are temporary files in `%TEMP%\assettray\resonite`, deleted a day later when AssetTray starts.
- Resonite doesn't officially support packages made by other programs, so an update of it could break this. GIFs and files are not affected.

### AI tags

- **Edit word list** in the Folders panel opens `vocab.txt`:
  - one label per line
  - `office chair: chair, furniture` tags `ai:office-chair`, `ai:chair` and `ai:furniture`
  - `handheld = a small handheld object` gives a short tag name with a longer description
  - sections are `[objects]` (up to 3 per model), `[material]` and `[form]`
- After editing, click **Tag again**.

### Where things are kept

Everything AssetTray makes lives in one library folder, `%LOCALAPPDATA%\assettray`, and never inside your model folders:
- `shelf.db`: folders, tags and the search index (SQLite)
- `thumbs\`: thumbnails
- `ai\`: the Python environment, the classifier script and `vocab.txt`

To use another place, set the `ASSETTRAY_HOME` environment variable or pass `--library DIR`. Deleting the folder resets AssetTray completely.

AssetTray was called modelshelf before. It takes that library along the first time it starts while no old window is open, and still reads `modelshelf-textures.json` and `MODELSHELF_HOME`.

### Command line

Everything the window does with folders also works from a terminal:

```powershell
assettray add D:\models\props              # add a folder and process it
assettray add D:\rips\somegame --unreal    # a folder whose models face -Z
assettray add D:\art\effects --sprites     # a folder with sprites (--both: models and sprites)
assettray kind D:\art\effects both         # change what a folder holds: models, sprites or both
assettray folders                          # list folders and how much is in them
assettray remove D:\models\props           # take a folder out (files are untouched)
assettray index                            # process new and changed files in all folders
assettray index --force                    # render everything again
assettray setup-ai                         # install the AI tagger (about 5 GB)
assettray classify                         # re-run AI tags after editing the word list
assettray search ai:chair format:fbx       # print matching paths
assettray textures D:\models\chair.glb     # print its original texture files
assettray frames D:\art\run.png            # print a sprite's frames, clips and timing
assettray frames D:\art\run.png --grid 8x3 --count 20 --fps 10   # correct them (1x1: not an animation)
assettray frames D:\art\run.png --reset    # back to what was detected
assettray resonite D:\art\run.png          # write run.resonitepackage into the current folder
assettray resonite D:\art\hero.png --clip walk --out D:\out   # one clip, into a file or folder
assettray gif D:\art\run.png               # the same as a GIF
```

`assettray index` options:

| Option | What it does |
|---|---|
| `--force` | Render everything again. |
| `--only TEXT` | Only models and sprites whose path contains TEXT. |
| `--limit N` | Stop after N models and sprites (for a quick test). |
| `--threads N` | Render threads (default 6). |
| `--filter point\|linear` | Texture filtering in thumbnails (default point). It is remembered, and changing it renders everything again. |
| `--no-ai` | Skip AI tagging. |

### Notes on formats

- **FBX and OBJ:** textures are found inside the file (embedded FBX textures), at the path the file gives, or by file name next to the model or in a `textures` folder beside it.
- **STL and PLY** have no materials, so they render grey. Both are turned from Z-up (how most tools write them) to Y-up.
- **PLY point clouds** (no faces) can't be rendered and are listed with an `error` tag.

### Item names (optional)

If your models come with in-game names, put `items.json` in the library folder as `{"<source asset path>": ["Name", ...]}` and run `assettray index --force`. The names become `item:` tags. The key is the `source_asset` value in a glTF file's `asset.extras`.

### Original textures (optional)

An exporter can tell AssetTray which image files belong to which model. Put an `assettray-textures.json` in the model folder (or any folder above the models):

```json
{
  "base": "../original/textures",
  "models": {
    "props/chair": [
      ["wood/chair.png", "used", "material Chair"],
      ["wood/chair_red.png", "swap", "blueprint BP_Chair"]
    ]
  }
}
```

- `base` is the texture folder, relative to the json file. Model names are paths from the json file, without the extension.
- Each texture has a file, a role and a note. Roles: `used` (embedded in the model), `material` (its material uses it too), `swap` (the game can put it on the model), `similar` (a guess by name).
- The file is read when you select a model, so no new indexing is needed after a change.

## Project layout

| Path | Contents |
|---|---|
| `src/main.rs` | command line |
| `src/index.rs` | library location, folder scanning, grouping same-named files, parallel rendering, progress events |
| `src/model.rs` | loading every format (glTF, ufbx for FBX/OBJ, STL, PLY), rest-pose skinning, textures, picking the richest file |
| `src/sprites.rs` | sprites: grouping numbered frames, thumbnails, tags, storing corrections |
| `src/anim.rs` | frames and clips of a sprite: GIF, APNG, strips, guesses, applying corrections, cutting frames out |
| `src/facts.rs` | what JSON files say about frames: Aseprite, TexturePacker, pack lists |
| `src/render.rs` | wgpu thumbnail renderer |
| `src/ai.rs` | AI tagger setup and runs (Python venv in the library) |
| `src/tags.rs` | automatic tags |
| `src/textures.rs` | original texture lists (`assettray-textures.json`) |
| `src/db.rs` | SQLite schema, full-text search and the query parser |
| `src/gui.rs` | the window |
| `src/dragout.rs` | dragging files out: finds the app under the pointer and gives it its file |
| `src/gifs.rs` | building a GIF from a sprite |
| `src/touch.rs` | touch screens: a finger scrolls where a mouse drags files out |
| `src/sprites_ui.rs` | the window's sprite parts: sharp pictures, play controls, correction form, folder chips, frames list, what is made ahead for dragging |
| `src/player.rs` | playing one sprite, under the pointer and in the details panel: timing, loading frames, textures |
| `src/playall.rs` | playing all sprites in view at once |
| `src/resonite.rs` | building a `.resonitepackage` from a sprite: timing, the sheet, the object, the file |
| `src/packer.rs` | making packages ahead of time on threads, temporary files |
| `src/window.rs` | the window's own title bar, buttons and edges |
| `src/theme.rs`, `src/widgets.rs` | Avipack TUI palettes, style and controls |
| `classify/` | the AI tagger script and default word list (built into the exe) |

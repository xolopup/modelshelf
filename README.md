# glbshelf

A searchable shelf for your `.glb` models. Point glbshelf at the folders that hold your models, and it renders a thumbnail of every model, tags each one, and gives you a fast window to search, filter, and get the file where you need it: drag it into Explorer, Blender or Resonite, copy it, or open it in a viewer.

Windows only. Built with Rust, wgpu and egui.

- **Input:** folders with `.glb` files, as many as you like.
- **Processing:** thumbnails, automatic tags and (optionally) AI tags, for new and changed files only.
- **What you get:** a file browser for 3D models with full-text search, tag filters and many ways to grab a file.

## Features

**Folders**
- Add folders with **Add folder…** or by dropping them on the window. They're checked for new, changed and deleted files every time glbshelf starts.
- Rendering runs in the background with a progress bar and Cancel, so you can keep browsing while it works.
- Each folder has a **faces -Z (Unreal)** switch for game exports whose models would otherwise be shown from behind.

**Thumbnails**
- Each model is rendered on the GPU from a 3/4 front view, about 30 files a second on a mid-range card.
- Thumbnails show textures, cut-outs, transparency and emissive parts. Rigged models are shown in their rest pose.
- Point (pixelated) texture filtering by default, or linear.

**Tags**
- **Automatic tags:**
  - `root:` (the folder you added) and `folder:` (its first subfolder)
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
- Exact tags (`ai:chair`), exclusions (`-cutout`), phrases (`"office chair"`) and numbers (`tris<5000`, `clips>10`, `height>2`, `mb>50`).
- A dropdown suggests tags while you type.
- Filter chips show the most common tags in the current results. Click one to keep only those, right-click to hide them, click again to undo.

**Getting the file**
- **Drag** a thumbnail out of the window to copy the `.glb` into Explorer, Blender, Resonite or any app that takes files.
- **Double-click** to open it in [F3D](https://f3d.app) if it's installed, otherwise in the default app.
- **Right-click** or use the buttons in the details panel: Open, Show in Explorer, Copy path, Copy file (then paste it anywhere).
- **Command-line search** (`glbshelf search …`) prints matching paths for scripts.

**Window**
- The details panel shows size, triangle count, bones, tags and animation names.
- Keys: ↑/↓ scroll a row, PgUp/PgDn a page, Home/End jump to the top or bottom.
- Middle-mouse autoscroll works like in a browser.
- The look is a terminal-style UI (the Avipack TUI design system): one monospace font, 1px line boxes, square corners and purple for what is selected. Light or dark follows Windows.

## Install

### What you need

- Windows 10 or 11 and a graphics card with DirectX 12 or Vulkan.
- [Rust](https://rustup.rs) (stable) to build it.
- Optional: [F3D](https://f3d.app) for quick 3D previews: `winget install f3d-app.f3d`.
- Optional, for AI tags: [Python](https://www.python.org/downloads/) 3.10 or newer. Tick "Add python.exe to PATH" when you install it. An NVIDIA card makes tagging fast; without one it runs on the CPU, slower.

### Build

```powershell
git clone https://github.com/higepup/glbshelf
cd glbshelf
cargo build --release
```

The program is `target\release\glbshelf.exe`. You can copy it anywhere; it needs no other files.

To find it from the Start menu, add a shortcut:

```powershell
$s = (New-Object -ComObject WScript.Shell).CreateShortcut("$([Environment]::GetFolderPath('Programs'))\glbshelf.lnk")
$s.TargetPath = "$PWD\target\release\glbshelf.exe"
$s.Save()
```

## Usage

### First start

1. Open glbshelf.
2. Click **Add folder…** (or drop a folder on the window). glbshelf finds every `.glb` in it and its subfolders and renders them, with a progress bar at the bottom. Thumbnails show up as they are done.
3. Add more folders the same way. They appear in the **Folders** panel on the left; the **Folders** button at the top shows or hides it.
4. Optional: in the Folders panel, click **Set up AI tags…**. It downloads about 5 GB (PyTorch and the image model) into the library, then tags every model.

Next time you open glbshelf, it checks all folders and processes only what is new or changed.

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
| `tag:cozy` `tag:pine*` | any tag, exact or by its start |
| `-cutout` `-root:old` | leave these out |
| `clips>10` `verts<5000` `tris>1e5` `bones>0` | number filters |
| `height>2` `width<1` `depth<1` `mb>50` | size in metres, file size in MB |

Everything combines, e.g. `ai:chair material:wood -rigged tris<5000`.

### Getting a model out

- Drag the thumbnail to Explorer, Blender, Resonite or another app (it's copied, never moved).
- Double-click to open it in F3D or the default app.
- Right-click for Open, Show in Explorer, Copy path and Copy file.

### AI tags

- **Edit word list** in the Folders panel opens `vocab.txt`:
  - one label per line
  - `office chair: chair, furniture` tags `ai:office-chair`, `ai:chair` and `ai:furniture`
  - `handheld = a small handheld object` gives a short tag name with a longer description
  - sections are `[objects]` (up to 3 per model), `[material]` and `[form]`
- After editing, click **Tag again**.

### Where things are kept

Everything glbshelf makes lives in one library folder, `%LOCALAPPDATA%\glbshelf`, and never inside your model folders:
- `shelf.db`: folders, tags and the search index (SQLite)
- `thumbs\`: thumbnails
- `ai\`: the Python environment, the classifier script and `vocab.txt`

To use another place, set the `GLBSHELF_HOME` environment variable or pass `--library DIR`. Deleting the folder resets glbshelf completely.

### Command line

Everything the window does with folders also works from a terminal:

```powershell
glbshelf add D:\models\props              # add a folder and process it
glbshelf add D:\rips\somegame --unreal    # a folder whose models face -Z
glbshelf folders                          # list folders and model counts
glbshelf remove D:\models\props           # take a folder out (files are untouched)
glbshelf index                            # process new and changed files in all folders
glbshelf index --force                    # render everything again
glbshelf setup-ai                         # install the AI tagger (about 5 GB)
glbshelf classify                         # re-run AI tags after editing the word list
glbshelf search ai:chair -rigged          # print matching paths
```

`glbshelf index` options:

| Option | What it does |
|---|---|
| `--force` | Render every model again. |
| `--only TEXT` | Only models whose path contains TEXT. |
| `--limit N` | Stop after N models (for a quick test). |
| `--threads N` | Render threads (default 6). |
| `--filter point\|linear` | Texture filtering in thumbnails (default point). It is remembered, and changing it renders everything again. |
| `--no-ai` | Skip AI tagging. |

### Item names (optional)

If your models come with in-game names, put `items.json` in the library folder as `{"<source asset path>": ["Name", ...]}` and run `glbshelf index --force`. The names become `item:` tags. The key is the `source_asset` value in the `.glb`'s `asset.extras`.

## Project layout

| Path | Contents |
|---|---|
| `src/main.rs` | command line |
| `src/index.rs` | library location, folder scanning, parallel rendering, progress events |
| `src/ai.rs` | AI tagger setup and runs (Python venv in the library) |
| `src/model.rs` | glTF loading, rest-pose skinning, textures |
| `src/render.rs` | wgpu thumbnail renderer |
| `src/tags.rs` | automatic tags |
| `src/db.rs` | SQLite schema, full-text search and the query parser |
| `src/gui.rs` | the window |
| `src/theme.rs`, `src/widgets.rs` | Avipack TUI palettes, style and controls |
| `classify/` | the AI tagger script and default word list (built into the exe) |

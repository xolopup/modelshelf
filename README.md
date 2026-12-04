# glbshelf

Browse, tag and search a big folder of `.glb` models. glbshelf renders a thumbnail of every model on the GPU, tags each one automatically (and optionally with an image classifier), and opens a fast window where you can search, filter and drag models straight into Explorer, Resonite or Blender.

Windows only. Built with Rust, wgpu and egui.

## Features

- **Thumbnails for every model.** Renders each `.glb` on the GPU (about 30 files/s on an RTX 4070) from a 3/4 view, with textures, alpha cut-outs, transparency and emissive. Rigged models are shown in their rest pose. Texture filtering is point (pixelated) by default, or linear.
- **Fast re-runs.** Only new or changed files are rendered again. Deleted files drop out of the index.
- **Automatic tags.** Every model gets tags from its file:
  - `game:` (top folder) and words from the folder path and file name (camelCase and `_` split)
  - `static` / `rigged` / `animated` / `animlib`
  - `size:tiny` … `size:huge`
  - `transparent`, `cutout`, `emissive`, `doublesided`, `untextured`
  - `color:` (the main colours of the thumbnail)
- **AI tags (optional).** A local image classifier (SigLIP 2) looks at each thumbnail and adds what it sees:
  - `ai:chair`, which also adds its parent group `ai:furniture`
  - `material:wood`, `material:metal` …
  - `form:handheld`, `form:creature`, `form:modular` …
  - The word list is a plain text file you can edit. Re-scoring after an edit takes seconds.
- **Your own tags.** Add tags to any model in the window. They are kept when you re-index.
- **Search.** Words match names, tags, material and animation names by prefix. Also:
  - exact tags (`game:votv`)
  - exclusions (`-cutout`)
  - phrases (`"office chair"`)
  - number filters (`clips>10`, `tris<5000`, `height>2`, `mb>50`)
  - A dropdown suggests tags as you type.
- **Filter chips.** The most common tags among the results. Click to keep only those, right-click to hide them, and click again to undo.
- **Drag and drop out.** Drag a thumbnail out of the window to copy the `.glb` into Explorer, Resonite, Blender or any app that takes files.
- **Quick actions.** Open in F3D (if installed) or the default app, Show in Explorer, Copy path, and Copy file (paste it in Explorer or Resonite).
- **Keyboard and mouse scrolling.**
  - ↑/↓ scroll a row, PgUp/PgDn a page, Home/End jump to the top or bottom (hold Ctrl while typing).
  - Middle-mouse autoscroll works like in a browser.
- **Terminal look.** The window follows the Avipack TUI design system: one monospace font, 1px line boxes, `[ bracketed ]` buttons and purple for what is selected. Dark or light follows Windows.
- **Command line too.** `glbshelf search …` prints matching paths for scripts.

## Install

### Requirements

- Windows 10 or 11, with a GPU that supports DirectX 12 or Vulkan.
- [Rust](https://rustup.rs) (stable) to build it.
- Optional: [F3D](https://f3d.app) for a quick 3D viewer (`winget install f3d-app.f3d`). glbshelf finds it on its own.
- Optional, for AI tags: Python 3.13 or newer and an NVIDIA GPU (it also runs on the CPU, much slower). The downloads are about 5 GB.

### Build

```powershell
git clone https://github.com/higepup/glbshelf
cd glbshelf
cargo build --release
```

The program is `target\release\glbshelf.exe`.

### Start menu shortcut (optional)

This adds **glbshelf** to Start search. Put the folder with your models as the working directory:

```powershell
$s = (New-Object -ComObject WScript.Shell).CreateShortcut("$([Environment]::GetFolderPath('Programs'))\glbshelf.lnk")
$s.TargetPath = "$PWD\target\release\glbshelf.exe"
$s.WorkingDirectory = 'D:\path\to\models'
$s.Save()
```

### AI tags (optional)

Run these from the `glbshelf` folder:

```powershell
py -3 -m venv classify\.venv
classify\.venv\Scripts\python -m pip install torch torchvision --index-url https://download.pytorch.org/whl/cu130
classify\.venv\Scripts\python -m pip install open_clip_torch transformers sentencepiece pillow numpy
```

The first run downloads the model (about 1.5 GB) from Hugging Face. Once the `classify\.venv` folder exists, `glbshelf index` runs the classifier by itself.

## Usage

### 1. Index a folder

```powershell
glbshelf index --root D:\path\to\models
```

This renders thumbnails, tags every `.glb` under the folder, then runs the AI tagger (if installed). Everything is stored in `<folder>\.glbshelf\`: `shelf.db` (SQLite) and `thumbs\`. Run it again after adding or changing models; only those are redone.

| Option | What it does |
|---|---|
| `--force` | Redo every model. |
| `--only TEXT` | Only models whose path contains TEXT. |
| `--limit N` | Stop after N models (for a quick test). |
| `--threads N` | Render threads (default 6). |
| `--filter point\|linear` | Texture filtering in thumbnails (default point). It is remembered, and changing it re-renders everything. |
| `--no-ai` | Skip the AI tagger. |

### 2. Browse

```powershell
glbshelf --root D:\path\to\models
```

If you start it inside a folder that has a `.glbshelf` folder, `--root` isn't needed.

- **Search:** type in the search box. ↑/↓ pick a suggestion, Tab or Enter insert it, Esc closes the list.
- **Select:** click a thumbnail to see it in the panel on the right: size, triangle count, bones, source, tags and animations.
- **Open:** double-click a thumbnail (F3D if installed, otherwise the default app).
- **More actions:** right-click a thumbnail for Open, Show in Explorer, Copy path and Copy file.
- **Copy the file somewhere:** drag the thumbnail out of the window.
- **Search by a tag:** click any tag in the right panel.
- **Add your own tags:** type in the field under the tags and press Enter. Separate several with commas. The × on a tag removes it.
- **Thumbnail size:** drag the size slider at the top right.

### 3. Search syntax

| You type | It finds |
|---|---|
| `chair wood` | names, tags, materials or animation names starting with both words |
| `"office chair"` | that exact phrase |
| `game:abiotic` `size:large` `color:red` `ai:furniture` | models with that exact tag |
| `tag:cozy` `tag:pine*` | any tag, exact or by prefix |
| `-cutout` `-game:votv` | leave these out |
| `clips>10` `verts<5000` `tris>1e5` `bones>0` | number filters |
| `height>2` `width<1` `depth<1` `mb>50` | size in metres, file size in MB |

Everything combines with AND, e.g. `ai:chair material:wood -rigged tris<5000`.

### 4. AI tags

- The word list is [`classify/vocab.txt`](classify/vocab.txt), one label per line:
  - `office chair: chair, furniture` tags `ai:office-chair` and its parents.
  - `handheld = a small handheld object` gives a short tag name with a longer description.
  - Sections are `[objects]` (up to 3 per model), `[material]` and `[form]`.
- After editing the list, this re-scores every model in seconds:

```powershell
glbshelf classify
```

- To redo the image part too (after re-rendering thumbnails), run `glbshelf index`. It updates only what changed.

### 5. Command-line search

```powershell
glbshelf search ai:dog -rigged          # prints matching paths, the count goes to stderr
glbshelf search game:votv animated | Measure-Object
```

### Item names (optional)

To tag models with in-game item names, put a `.glbshelf\items.json` file in the models folder as `{"<source asset path>": ["Name", ...]}` and run `glbshelf index --force`. The names become `item:` tags.

## Project layout

| Path | Contents |
|---|---|
| `src/main.rs` | command line |
| `src/index.rs` | finding files, rendering in parallel, running the AI tagger |
| `src/model.rs` | glTF loading, rest-pose skinning, textures |
| `src/render.rs` | wgpu thumbnail renderer |
| `src/tags.rs` | automatic tags |
| `src/db.rs` | SQLite schema, full-text search and the query parser |
| `src/gui.rs` | the window |
| `src/theme.rs`, `src/widgets.rs` | Avipack TUI palettes, style and controls |
| `classify/` | AI tagger (`classify.py`) and its word list (`vocab.txt`) |

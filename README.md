# glbshelf

Thumbnails, tags and search for a folder of `.glb` models (Windows, Rust + wgpu + egui).

```powershell
cargo build --release
.\target\release\glbshelf.exe index --root <folder>   # render thumbnails, tag, then AI-tag new models
.\target\release\glbshelf.exe --root <folder>         # browser window
.\target\release\glbshelf.exe search kerfur animated  # CLI search
```

Data lives in `<folder>\.glbshelf\` (`shelf.db` SQLite + `thumbs\`). Run `glbshelf --help` for all options and the query syntax.

## AI tags (optional)

`classify\classify.py` tags each thumbnail with SigLIP 2 (open_clip) against `classify\vocab.txt`
(`ai:<object>`, `material:<x>`, `form:<x>`). Setup:

```powershell
py -3 -m venv classify\.venv
classify\.venv\Scripts\python -m pip install torch torchvision --index-url https://download.pytorch.org/whl/cu130
classify\.venv\Scripts\python -m pip install open_clip_torch transformers sentencepiece pillow numpy
```

`glbshelf index` runs it automatically when the venv exists; `glbshelf classify` re-scores after a vocab edit.

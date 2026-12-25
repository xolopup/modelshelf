"""modelshelf AI tags: zero-shot classify every model thumbnail with SigLIP 2 (open_clip).

Image embeddings are stored in shelf.db (ai_embed), so a changed vocab.txt only needs re-scoring.
Tags go to ai_tags (kept across `modelshelf index` runs) and are copied into tags with source 'ai'.

  python classify.py --db shelf.db --thumbs THUMBS_DIR --vocab vocab.txt [--sample N] [--show TEXT]

Prints "PROGRESS done total" lines while embedding (the app shows them as a progress bar).
"""
import argparse
import os
import re
import sqlite3
import sys
import time

import numpy as np
import torch
import open_clip
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
MODEL = ("ViT-SO400M-14-SigLIP2", "webli")
TEMPLATES = ["a 3D render of a {}.", "a 3D model of a {}, video game asset.", "a low poly {}."]

# selection rules per section: (namespace, max tags, min softmax share, min sigmoid prob)
RULES = {
    "objects": ("ai", 3, 0.20, 0.0005),
    "material": ("material", 2, 0.40, 0.0),
    "form": ("form", 1, 0.50, 0.0),
}


def slug(s):
    return re.sub(r"[^a-z0-9]+", "-", s.lower()).strip("-")


def load_vocab(path):
    """-> list of (section, tag, prompt, [parents])"""
    out, section = [], "objects"
    for raw in open(path, encoding="utf-8"):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        m = re.fullmatch(r"\[(\w+)\]", line)
        if m:
            section = m.group(1).lower()
            continue
        parents = []
        if ":" in line:
            line, p = line.split(":", 1)
            parents = [slug(x) for x in p.split(",") if x.strip()]
        if "=" in line:
            tag, prompt = (x.strip() for x in line.split("=", 1))
        else:
            tag = prompt = line.strip()
        out.append((section, slug(tag), prompt, parents))
    return out


def open_db(path):
    c = sqlite3.connect(path, timeout=30)
    c.executescript(
        """CREATE TABLE IF NOT EXISTS ai_embed(key TEXT PRIMARY KEY, stamp INTEGER, model TEXT, vec BLOB);
           CREATE TABLE IF NOT EXISTS ai_tags(key TEXT NOT NULL, tag TEXT NOT NULL, score REAL, PRIMARY KEY(key, tag));"""
    )
    # embeddings of files that left the index
    c.execute("DELETE FROM ai_embed WHERE key NOT IN (SELECT key FROM models)")
    c.commit()
    return c


def embed_missing(c, thumbs, model, preprocess, dev, batch):
    have = {r: (s, m) for r, s, m in c.execute("SELECT key, stamp, model FROM ai_embed")}
    todo = []
    for rel, thumb in c.execute("SELECT key, thumb FROM models WHERE thumb IS NOT NULL AND kind='model'"):
        p = os.path.join(thumbs, thumb + ".jpg")
        try:
            stamp = int(os.stat(p).st_mtime)
        except OSError:
            continue
        if have.get(rel) != (stamp, MODEL[0]):
            todo.append((rel, p, stamp))
    print(f"reading {len(todo)} new thumbnails ({len(have)} already known)", flush=True)
    if not todo:
        return

    def prep(item):
        return preprocess(Image.open(item[1]).convert("RGB"))

    t0 = time.time()
    # single-threaded decode: Pillow on Python 3.15 crashes (access violation) when opening from threads
    if True:
        for i in range(0, len(todo), batch):
            chunk = todo[i : i + batch]
            x = torch.stack([prep(t) for t in chunk]).to(dev, torch.float16)
            with torch.no_grad():
                f = model.encode_image(x)
                f = torch.nn.functional.normalize(f.float(), dim=-1).cpu().numpy().astype(np.float16)
            c.executemany(
                "INSERT OR REPLACE INTO ai_embed(key, stamp, model, vec) VALUES(?,?,?,?)",
                [(r, s, MODEL[0], v.tobytes()) for (r, _, s), v in zip(chunk, f)],
            )
            c.commit()
            n = i + len(chunk)
            print(f"PROGRESS {n} {len(todo)}", flush=True)


def text_features(model, tokenizer, prompts, dev):
    feats = []
    with torch.no_grad():
        for p in prompts:
            toks = tokenizer([t.format(p) for t in TEMPLATES]).to(dev)
            f = torch.nn.functional.normalize(model.encode_text(toks).float(), dim=-1).mean(0)
            feats.append(torch.nn.functional.normalize(f, dim=-1))
    return torch.stack(feats).cpu().numpy()


def score(c, vocab, txt, scale, bias, only=None):
    rows = c.execute("SELECT key, vec FROM ai_embed WHERE model=?", (MODEL[0],)).fetchall()
    if only:
        rows = [r for r in rows if only.lower() in r[0].lower()]
    rels = [r for r, _ in rows]
    img = np.stack([np.frombuffer(v, np.float16).astype(np.float32) for _, v in rows]) if rows else np.zeros((0, txt.shape[1]))
    logits = img @ txt.T * scale + bias
    sig = 1 / (1 + np.exp(-logits))
    result = {}
    for sec, (ns, k, share_min, sig_min) in RULES.items():
        idx = [i for i, v in enumerate(vocab) if v[0] == sec]
        if not idx:
            continue
        lg = logits[:, idx]
        sm = np.exp(lg - lg.max(1, keepdims=True))
        sm /= sm.sum(1, keepdims=True)
        order = np.argsort(-sm, 1)[:, :k]
        for r, rel in enumerate(rels):
            tags = result.setdefault(rel, {})
            for j in order[r]:
                vi = idx[j]
                if sm[r, j] < share_min or sig[r, vi] < sig_min:
                    break
                _, tag, _, parents = vocab[vi]
                tags[f"{ns}:{tag}"] = max(tags.get(f"{ns}:{tag}", 0), float(sm[r, j]))
                for p in parents:
                    tags.setdefault(f"{ns}:{p}", float(sm[r, j]))
    return result


def write(c, result):
    c.execute("DELETE FROM ai_tags")
    c.executemany(
        "INSERT INTO ai_tags(key, tag, score) VALUES(?,?,?)",
        [(rel, t, s) for rel, tags in result.items() for t, s in tags.items()],
    )
    c.execute("DELETE FROM tags WHERE source='ai'")
    c.execute(
        "INSERT OR IGNORE INTO tags(model_id, tag, source) SELECT m.id, a.tag, 'ai' FROM ai_tags a JOIN models m ON m.key=a.key"
    )
    c.execute("DELETE FROM fts")
    c.execute(
        """INSERT INTO fts(rowid, name, tags, text) SELECT m.id, m.name,
             (SELECT group_concat(replace(tag, ':', ' '), ' ') FROM tags WHERE model_id=m.id), m.text FROM models m"""
    )
    c.commit()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--db", required=True, help="the library's shelf.db")
    ap.add_argument("--thumbs", required=True, help="the library's thumbs folder")
    ap.add_argument("--vocab", default=os.path.join(HERE, "vocab.txt"))
    ap.add_argument("--batch", type=int, default=64)
    ap.add_argument("--show", help="only print tags for models whose path contains this (no DB write)")
    ap.add_argument("--sample", type=int, help="print tags for N random models (no DB write)")
    args = ap.parse_args()

    dev = "cuda" if torch.cuda.is_available() else "cpu"
    print(f"loading {MODEL[0]} on {dev}", flush=True)
    model, _, preprocess = open_clip.create_model_and_transforms(MODEL[0], pretrained=MODEL[1], device=dev, precision="fp16" if dev == "cuda" else "fp32")
    model.eval()
    tokenizer = open_clip.get_tokenizer(MODEL[0])
    c = open_db(args.db)

    embed_missing(c, args.thumbs, model, preprocess, dev, args.batch)
    vocab = load_vocab(args.vocab)
    txt = text_features(model, tokenizer, [v[2] for v in vocab], dev)
    scale = float(model.logit_scale.exp().item())
    bias = float(model.logit_bias.item()) if getattr(model, "logit_bias", None) is not None else 0.0

    if args.show or args.sample:
        res = score(c, vocab, txt, scale, bias, only=args.show)
        keys = sorted(res)
        if args.sample:
            rng = np.random.default_rng(1)
            keys = sorted(rng.choice(keys, min(args.sample, len(keys)), replace=False))
        for rel in keys:
            tags = sorted(res[rel].items(), key=lambda t: -t[1])
            print(f"{rel}\n    " + "  ".join(f"{t}({s:.2f})" for t, s in tags))
        return

    res = score(c, vocab, txt, scale, bias)
    write(c, res)
    n = sum(len(t) for t in res.values())
    print(f"{n} tags on {len(res)} models", flush=True)


if __name__ == "__main__":
    sys.exit(main())

//! SQLite storage: models, tags (auto + user), full-text search, and the query parser.
use anyhow::Result;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use std::path::Path;

pub fn open(path: &Path) -> Result<Connection> {
    let c = Connection::open(path)?;
    c.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS models(
            id INTEGER PRIMARY KEY, rel TEXT UNIQUE NOT NULL, game TEXT, name TEXT, bytes INTEGER, mtime INTEGER,
            verts INTEGER, tris INTEGER, bones INTEGER, clips INTEGER, rigged INTEGER,
            width REAL, height REAL, depth REAL, thumb TEXT, error TEXT, source TEXT, clip_names TEXT, text TEXT);
        CREATE TABLE IF NOT EXISTS tags(model_id INTEGER NOT NULL REFERENCES models(id) ON DELETE CASCADE,
            tag TEXT NOT NULL, source TEXT NOT NULL, PRIMARY KEY(model_id, tag));
        CREATE INDEX IF NOT EXISTS tags_tag ON tags(tag);
        CREATE TABLE IF NOT EXISTS user_tags(rel TEXT NOT NULL, tag TEXT NOT NULL, PRIMARY KEY(rel, tag));
        CREATE TABLE IF NOT EXISTS ai_tags(rel TEXT NOT NULL, tag TEXT NOT NULL, score REAL, PRIMARY KEY(rel, tag));
        CREATE VIRTUAL TABLE IF NOT EXISTS fts USING fts5(name, tags, text, tokenize=\"unicode61 remove_diacritics 2\");",
    )?;
    Ok(c)
}

pub struct Record<'a> {
    pub rel: &'a str,
    pub game: &'a str,
    pub name: &'a str,
    pub bytes: u64,
    pub mtime: i64,
    pub verts: usize,
    pub tris: usize,
    pub bones: usize,
    pub clips: &'a [String],
    pub rigged: bool,
    pub dims: [f32; 3],
    pub thumb: Option<&'a str>,
    pub error: Option<&'a str>,
    pub source: Option<&'a str>,
    pub tags: &'a [(String, &'static str)],
    pub text: &'a str,
}

pub fn upsert(c: &Connection, r: &Record) -> Result<()> {
    c.execute(
        "INSERT INTO models(rel,game,name,bytes,mtime,verts,tris,bones,clips,rigged,width,height,depth,thumb,error,source,clip_names,text)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)
         ON CONFLICT(rel) DO UPDATE SET game=excluded.game,name=excluded.name,bytes=excluded.bytes,mtime=excluded.mtime,
           verts=excluded.verts,tris=excluded.tris,bones=excluded.bones,clips=excluded.clips,rigged=excluded.rigged,
           width=excluded.width,height=excluded.height,depth=excluded.depth,thumb=excluded.thumb,error=excluded.error,
           source=excluded.source,clip_names=excluded.clip_names,text=excluded.text",
        params![
            r.rel, r.game, r.name, r.bytes as i64, r.mtime, r.verts as i64, r.tris as i64, r.bones as i64,
            r.clips.len() as i64, r.rigged, r.dims[0], r.dims[1], r.dims[2], r.thumb, r.error, r.source,
            r.clips.join("\n"), r.text
        ],
    )?;
    let id: i64 = c.query_row("SELECT id FROM models WHERE rel=?1", [r.rel], |x| x.get(0))?;
    c.execute("DELETE FROM tags WHERE model_id=?1", [id])?;
    {
        let mut ins = c.prepare_cached("INSERT OR IGNORE INTO tags(model_id,tag,source) VALUES(?1,?2,?3)")?;
        for (t, s) in r.tags {
            ins.execute(params![id, t, s])?;
        }
    }
    c.execute(
        "INSERT OR IGNORE INTO tags(model_id,tag,source) SELECT ?1, tag, 'user' FROM user_tags WHERE rel=?2",
        params![id, r.rel],
    )?;
    // classifier tags (classify/classify.py) are keyed by path like user tags
    c.execute(
        "INSERT OR IGNORE INTO tags(model_id,tag,source) SELECT ?1, tag, 'ai' FROM ai_tags WHERE rel=?2",
        params![id, r.rel],
    )?;
    refresh_fts(c, id)?;
    Ok(())
}

pub fn refresh_fts(c: &Connection, id: i64) -> Result<()> {
    c.execute("DELETE FROM fts WHERE rowid=?1", [id])?;
    c.execute(
        "INSERT INTO fts(rowid,name,tags,text) SELECT m.id, m.name,
           (SELECT group_concat(replace(tag, ':', ' '), ' ') FROM tags WHERE model_id=m.id), m.text
         FROM models m WHERE m.id=?1",
        [id],
    )?;
    Ok(())
}

/// rel -> (bytes, mtime) of already indexed, error-free models with a thumbnail.
pub fn known(c: &Connection) -> Result<std::collections::HashMap<String, (i64, i64)>> {
    let mut st = c.prepare("SELECT rel, bytes, mtime FROM models WHERE thumb IS NOT NULL")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn remove_missing(c: &Connection, present: &std::collections::HashSet<String>) -> Result<usize> {
    let rels: Vec<(i64, String)> =
        c.prepare("SELECT id, rel FROM models")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    let mut n = 0;
    for (id, rel) in rels {
        if !present.contains(&rel) {
            c.execute("DELETE FROM fts WHERE rowid=?1", [id])?;
            c.execute("DELETE FROM models WHERE id=?1", [id])?;
            n += 1;
        }
    }
    Ok(n)
}

pub fn add_user_tag(c: &Connection, id: i64, tag: &str) -> Result<()> {
    let tag = tag.trim().to_lowercase();
    if tag.is_empty() {
        return Ok(());
    }
    let rel: String = c.query_row("SELECT rel FROM models WHERE id=?1", [id], |r| r.get(0))?;
    c.execute("INSERT OR IGNORE INTO user_tags(rel,tag) VALUES(?1,?2)", params![rel, tag])?;
    c.execute("INSERT OR REPLACE INTO tags(model_id,tag,source) VALUES(?1,?2,'user')", params![id, tag])?;
    refresh_fts(c, id)
}

pub fn remove_user_tag(c: &Connection, id: i64, tag: &str) -> Result<()> {
    let rel: String = c.query_row("SELECT rel FROM models WHERE id=?1", [id], |r| r.get(0))?;
    c.execute("DELETE FROM user_tags WHERE rel=?1 AND tag=?2", params![rel, tag])?;
    c.execute("DELETE FROM tags WHERE model_id=?1 AND tag=?2 AND source='user'", params![id, tag])?;
    refresh_fts(c, id)
}

#[derive(Clone)]
pub struct Hit {
    pub id: i64,
    pub rel: String,
    pub name: String,
    pub thumb: Option<String>,
}

pub struct Detail {
    pub rel: String,
    pub name: String,
    pub bytes: i64,
    pub verts: i64,
    pub tris: i64,
    pub bones: i64,
    pub dims: [f64; 3],
    pub thumb: Option<String>,
    pub error: Option<String>,
    pub source: Option<String>,
    pub clip_names: Vec<String>,
    pub tags: Vec<(String, String)>,
}

pub fn detail(c: &Connection, id: i64) -> Result<Option<Detail>> {
    let d = c
        .query_row(
            "SELECT rel,name,bytes,verts,tris,bones,width,height,depth,thumb,error,source,clip_names FROM models WHERE id=?1",
            [id],
            |r| {
                Ok(Detail {
                    rel: r.get(0)?,
                    name: r.get(1)?,
                    bytes: r.get(2)?,
                    verts: r.get(3)?,
                    tris: r.get(4)?,
                    bones: r.get(5)?,
                    dims: [r.get(6)?, r.get(7)?, r.get(8)?],
                    thumb: r.get(9)?,
                    error: r.get(10)?,
                    source: r.get(11)?,
                    clip_names: r.get::<_, Option<String>>(12)?.unwrap_or_default().lines().filter(|s| !s.is_empty()).map(String::from).collect(),
                    tags: vec![],
                })
            },
        )
        .optional()?;
    let Some(mut d) = d else { return Ok(None) };
    let mut st = c.prepare("SELECT tag, source FROM tags WHERE model_id=?1 ORDER BY CASE source WHEN 'user' THEN 0 WHEN 'item' THEN 1 WHEN 'ai' THEN 2 WHEN 'auto' THEN 3 ELSE 4 END, tag")?;
    d.tags = st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    Ok(Some(d))
}

/// Most used tags among a result set (for the filter chips).
pub fn top_tags(c: &Connection, ids: &[i64], n: usize) -> Result<Vec<(String, i64)>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    c.execute("CREATE TEMP TABLE IF NOT EXISTS sel(id INTEGER PRIMARY KEY)", [])?;
    c.execute("DELETE FROM sel", [])?;
    {
        let mut ins = c.prepare_cached("INSERT INTO sel(id) VALUES(?1)")?;
        for id in ids {
            ins.execute([id])?;
        }
    }
    let mut st = c.prepare(
        "SELECT tag, count(*) n FROM tags WHERE model_id IN (SELECT id FROM sel) AND source IN ('auto','color','user','item','ai')
         GROUP BY tag ORDER BY n DESC, tag LIMIT ?1",
    )?;
    let v = st.query_map([n as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
    Ok(v)
}

/// Query syntax:
///   word          prefix match on name, tags, materials, clip names, items
///   "two words"   phrase
///   key:value     exact tag (game:votv, size:large, color:red, item:..., tag:anything)
///   -term         exclude (works with all of the above)
///   clips>10  verts<5000  tris>=1e5  bones>0  height>2  width<1  depth<1  mb>50
pub fn search(c: &Connection, q: &str, limit: usize) -> Result<Vec<Hit>> {
    let mut wh: Vec<String> = Vec::new();
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    let mut fts_pos: Vec<String> = Vec::new();
    for tok in tokenize(q) {
        let (neg, t) = match tok.strip_prefix('-') {
            Some(rest) if !rest.is_empty() => (true, rest.to_string()),
            _ => (false, tok.clone()),
        };
        if let Some((field, op, val)) = numeric(&t) {
            let col = match field.as_str() {
                "clips" | "verts" | "tris" | "bones" | "width" | "height" | "depth" => field.clone(),
                "mb" => "bytes/1048576.0".into(),
                _ => unreachable!(),
            };
            wh.push(format!("{}({col} {op} ?)", if neg { "NOT " } else { "" }));
            args.push(val.into());
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            if !k.is_empty() && !v.is_empty() && !t.starts_with('"') {
                let tag = if k.eq_ignore_ascii_case("tag") { v.to_lowercase() } else { t.to_lowercase() };
                let (cmp, val) = if tag.ends_with('*') { ("LIKE", tag.trim_end_matches('*').to_string() + "%") } else { ("=", tag) };
                wh.push(format!("{}EXISTS(SELECT 1 FROM tags t WHERE t.model_id=m.id AND t.tag {cmp} ?)", if neg { "NOT " } else { "" }));
                args.push(val.into());
                continue;
            }
        }
        let term = fts_term(&t);
        if term.is_empty() {
            continue;
        }
        if neg {
            wh.push("m.id NOT IN (SELECT rowid FROM fts WHERE fts MATCH ?)".into());
            args.push(term.into());
        } else {
            fts_pos.push(term);
        }
    }
    if !fts_pos.is_empty() {
        wh.push("m.id IN (SELECT rowid FROM fts WHERE fts MATCH ?)".into());
        args.push(fts_pos.join(" AND ").into());
    }
    let sql = format!(
        "SELECT m.id, m.rel, m.name, m.thumb FROM models m {} ORDER BY m.rel LIMIT {limit}",
        if wh.is_empty() { String::new() } else { format!("WHERE {}", wh.join(" AND ")) }
    );
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(params_from_iter(args), |r| Ok(Hit { id: r.get(0)?, rel: r.get(1)?, name: r.get(2)?, thumb: r.get(3)? }))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn tokenize(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for ch in q.chars() {
        match ch {
            '"' => {
                cur.push(ch);
                quoted = !quoted;
            }
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn numeric(t: &str) -> Option<(String, &'static str, f64)> {
    for op in [">=", "<=", ">", "<", "="] {
        if let Some((f, v)) = t.split_once(op) {
            let f = f.to_lowercase();
            if ["clips", "verts", "tris", "bones", "width", "height", "depth", "mb"].contains(&f.as_str()) {
                return v.parse::<f64>().ok().map(|v| (f, op, v));
            }
        }
    }
    None
}

/// A safe FTS5 expression for one user token: a quoted phrase, or prefix match for single words.
fn fts_term(t: &str) -> String {
    if t.starts_with('"') {
        let inner: String = t.trim_matches('"').chars().filter(|c| *c != '"').collect();
        return if inner.trim().is_empty() { String::new() } else { format!("\"{inner}\"") };
    }
    let words: Vec<String> = t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(|w| format!("\"{w}\"*")).collect();
    words.join(" AND ")
}

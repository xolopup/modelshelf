//! Loads a 3D model file into world-space triangles (rigged meshes in rest pose) plus the facts used for tags.
//! Formats: glTF (.glb, .gltf, .vrm), FBX and OBJ (via ufbx), STL and PLY.
use anyhow::{anyhow, bail, Context, Result};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// File extensions modelshelf indexes (lower case).
pub const EXTENSIONS: [&str; 7] = ["glb", "gltf", "vrm", "fbx", "obj", "stl", "ply"];

/// How much a format can carry, used to break ties between same-named files (higher is richer).
pub fn format_rank(ext: &str) -> u32 {
    match ext {
        "glb" | "vrm" => 6,
        "gltf" => 5,
        "fbx" => 4,
        "obj" => 3,
        "ply" => 2,
        "stl" => 1,
        _ => 0,
    }
}

pub fn ext_of(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

pub struct Prim {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Alpha {
    Opaque,
    Mask(f32),
    Blend,
}

pub struct Material {
    pub name: String,
    pub base_factor: [f32; 4],
    pub base_image: Option<usize>,
    pub emissive_factor: [f32; 3],
    pub emissive_image: Option<usize>,
    pub alpha: Alpha,
    pub double_sided: bool,
    pub ue_material: Option<String>,
}

impl Material {
    fn plain(name: &str) -> Material {
        Material {
            name: name.into(),
            base_factor: [0.8, 0.8, 0.8, 1.0],
            base_image: None,
            emissive_factor: [0.0; 3],
            emissive_image: None,
            alpha: Alpha::Opaque,
            double_sided: true,
            ue_material: None,
        }
    }
}

/// Decoded RGBA8 image, downscaled to at most `max_tex` px.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Model {
    pub prims: Vec<Prim>,
    pub materials: Vec<Material>,
    pub images: Vec<Option<Image>>,
    pub bbox_min: Vec3,
    pub bbox_max: Vec3,
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub rigged: bool,
    pub bones: usize,
    pub clips: Vec<String>,
    pub source_asset: Option<String>,
    pub animation_library_for: Option<String>,
}

impl Model {
    pub fn textured(&self) -> bool {
        self.images.iter().any(|i| i.is_some())
    }

    /// How much this file tells about the model: animations > skeleton > textures > materials > triangles.
    /// (Triangles, not vertices: formats split vertices differently.)
    pub fn richness(&self) -> (u32, usize) {
        let mut s = 0;
        if !self.clips.is_empty() {
            s += 8;
        }
        if self.rigged {
            s += 4;
        }
        if self.textured() {
            s += 2;
        }
        if !self.materials.is_empty() {
            s += 1;
        }
        (s, self.triangle_count)
    }

    fn finish(prims: Vec<Prim>, materials: Vec<Material>, images: Vec<Option<Image>>) -> Model {
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for p in &prims {
            for v in &p.vertices {
                lo = lo.min(Vec3::from(v.pos));
                hi = hi.max(Vec3::from(v.pos));
            }
        }
        if prims.iter().all(|p| p.vertices.is_empty()) {
            lo = Vec3::ZERO;
            hi = Vec3::ZERO;
        }
        Model {
            vertex_count: prims.iter().map(|p| p.vertices.len()).sum(),
            triangle_count: prims.iter().map(|p| p.indices.len() / 3).sum(),
            prims,
            materials,
            images,
            bbox_min: lo,
            bbox_max: hi,
            rigged: false,
            bones: 0,
            clips: vec![],
            source_asset: None,
            animation_library_for: None,
        }
    }
}

pub fn load(path: &Path, max_tex: u32, point: bool) -> Result<Model> {
    match ext_of(path).as_str() {
        "glb" | "vrm" | "gltf" => load_gltf(path, max_tex, point),
        "fbx" | "obj" => load_ufbx(path, max_tex, point),
        "stl" => load_stl(path),
        "ply" => load_ply(path),
        other => bail!("unsupported file type .{other}"),
    }
}

// ---------------------------------------------------------------- images

fn decode_image(data: &[u8], max_tex: u32, point: bool) -> Option<Image> {
    let dynimg = image::load_from_memory(data).ok()?;
    let dynimg = if dynimg.width() > max_tex || dynimg.height() > max_tex {
        if point {
            // keep hard pixel edges: nearest-neighbour downscale
            let s = max_tex as f32 / dynimg.width().max(dynimg.height()) as f32;
            dynimg.resize(((dynimg.width() as f32 * s) as u32).max(1), ((dynimg.height() as f32 * s) as u32).max(1), image::imageops::FilterType::Nearest)
        } else {
            dynimg.thumbnail(max_tex, max_tex)
        }
    } else {
        dynimg
    };
    let rgba = dynimg.to_rgba8();
    Some(Image { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Find a texture file next to a model: as given, then by file name in common folders.
fn find_texture(model_dir: &Path, candidates: &[&str]) -> Option<PathBuf> {
    for c in candidates.iter().filter(|c| !c.is_empty()) {
        let p = Path::new(c);
        if p.is_absolute() && p.is_file() {
            return Some(p.to_path_buf());
        }
        let rel = model_dir.join(p);
        if rel.is_file() {
            return Some(rel);
        }
        if let Some(name) = Path::new(&c.replace('\\', "/")).file_name() {
            for dir in [model_dir.to_path_buf(), model_dir.join("textures"), model_dir.join("Textures"), model_dir.join("../textures"), model_dir.join("../Textures")] {
                let q = dir.join(name);
                if q.is_file() {
                    return Some(q);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------- glTF

fn node_globals(doc: &gltf::Document) -> Vec<Mat4> {
    let mut out = vec![Mat4::IDENTITY; doc.nodes().len()];
    fn walk(n: gltf::Node, parent: Mat4, out: &mut Vec<Mat4>) {
        let g = parent * Mat4::from_cols_array_2d(&n.transform().matrix());
        out[n.index()] = g;
        for c in n.children() {
            walk(c, g, out);
        }
    }
    // Roots = nodes that are nobody's child (covers nodes outside the default scene too).
    let mut is_child = vec![false; doc.nodes().len()];
    for n in doc.nodes() {
        for c in n.children() {
            is_child[c.index()] = true;
        }
    }
    for n in doc.nodes() {
        if !is_child[n.index()] {
            walk(n, Mat4::IDENTITY, &mut out);
        }
    }
    out
}

/// Nodes that are drawn: those reachable from the default scene (or all scenes / all roots).
fn drawn_nodes(doc: &gltf::Document) -> Vec<usize> {
    let mut out = Vec::new();
    fn walk(n: gltf::Node, out: &mut Vec<usize>) {
        out.push(n.index());
        for c in n.children() {
            walk(c, out);
        }
    }
    let scene = doc.default_scene().or_else(|| doc.scenes().next());
    match scene {
        Some(s) => s.nodes().for_each(|n| walk(n, &mut out)),
        None => doc.nodes().for_each(|n| out.push(n.index())),
    }
    out
}

fn load_gltf(path: &Path, max_tex: u32, point: bool) -> Result<Model> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    // Accessors without a bufferView (all-zero morph targets) are valid glTF but fail the crate's validation.
    let gltf = gltf::Gltf::from_slice(&bytes)
        .or_else(|_| gltf::Gltf::from_slice_without_validation(&bytes))
        .map_err(|e| anyhow!("parse: {e}"))?;
    let base = path.parent().unwrap_or(Path::new("."));
    let doc = &gltf.document;
    let buffers = gltf::import_buffers(doc, Some(base), gltf.blob.clone()).map_err(|e| anyhow!("buffers: {e}"))?;
    let buf = |b: gltf::Buffer| -> Option<&[u8]> { buffers.get(b.index()).map(|d| &d.0[..]) };

    let globals = node_globals(doc);
    let mut prims = Vec::new();

    for ni in drawn_nodes(doc) {
        let node = doc.nodes().nth(ni).unwrap();
        let Some(mesh) = node.mesh() else { continue };
        // Rest-pose skinning matrices (joint global * inverse bind); a skinned mesh ignores its own node transform.
        let skin_mats: Option<Vec<Mat4>> = node.skin().map(|skin| {
            let ibms: Vec<Mat4> = skin
                .reader(buf)
                .read_inverse_bind_matrices()
                .map(|it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect())
                .unwrap_or_default();
            skin.joints()
                .enumerate()
                .map(|(i, j)| globals[j.index()] * ibms.get(i).copied().unwrap_or(Mat4::IDENTITY))
                .collect()
        });
        let node_m = globals[ni];
        for p in mesh.primitives() {
            if p.mode() != gltf::mesh::Mode::Triangles {
                continue;
            }
            let r = p.reader(buf);
            let Some(pos) = r.read_positions() else { continue };
            let pos: Vec<Vec3> = pos.map(Vec3::from).collect();
            let normals: Option<Vec<Vec3>> = r.read_normals().map(|n| n.map(Vec3::from).collect());
            let tex = p.material().pbr_metallic_roughness().base_color_texture().map(|t| t.tex_coord()).unwrap_or(0);
            let uvs: Option<Vec<[f32; 2]>> = r.read_tex_coords(tex).map(|t| t.into_f32().collect());
            let joints: Option<Vec<[u16; 4]>> = r.read_joints(0).map(|j| j.into_u16().collect());
            let weights: Option<Vec<[f32; 4]>> = r.read_weights(0).map(|w| w.into_f32().collect());

            let mut verts = Vec::with_capacity(pos.len());
            for i in 0..pos.len() {
                let m = match (&skin_mats, &joints, &weights) {
                    (Some(sm), Some(js), Some(ws)) => {
                        let (j, w) = (js[i], ws[i]);
                        let mut acc = Mat4::ZERO;
                        let mut tot = 0.0;
                        for k in 0..4 {
                            if w[k] > 0.0 {
                                if let Some(mm) = sm.get(j[k] as usize) {
                                    acc += *mm * w[k];
                                    tot += w[k];
                                }
                            }
                        }
                        if tot > 0.0 { acc * (1.0 / tot) } else { node_m }
                    }
                    _ => node_m,
                };
                let wp = m.transform_point3(pos[i]);
                let wn = normals.as_ref().map(|n| m.transform_vector3(n[i]).normalize_or_zero()).unwrap_or(Vec3::ZERO);
                verts.push(Vertex { pos: wp.into(), normal: wn.into(), uv: uvs.as_ref().map(|u| u[i]).unwrap_or([0.0; 2]) });
            }
            let indices: Vec<u32> = match r.read_indices() {
                Some(ix) => ix.into_u32().collect(),
                None => (0..verts.len() as u32).collect(),
            };
            // Mirrored transforms flip winding; we draw without culling so only normals matter.
            if normals.is_none() {
                fill_flat_normals(&mut verts, &indices);
            }
            prims.push(Prim { vertices: verts, indices, material: p.material().index() });
        }
    }

    let materials: Vec<Material> = doc
        .materials()
        .map(|m| {
            let pbr = m.pbr_metallic_roughness();
            let ue = m.extras().as_ref().and_then(|x| serde_json::from_str::<serde_json::Value>(x.get()).ok());
            Material {
                name: m.name().unwrap_or("").to_string(),
                base_factor: pbr.base_color_factor(),
                base_image: pbr.base_color_texture().map(|t| t.texture().source().index()),
                emissive_factor: {
                    let s = m.emissive_strength().unwrap_or(1.0);
                    let e = m.emissive_factor();
                    [e[0] * s, e[1] * s, e[2] * s]
                },
                emissive_image: m.emissive_texture().map(|t| t.texture().source().index()),
                alpha: match m.alpha_mode() {
                    gltf::material::AlphaMode::Opaque => Alpha::Opaque,
                    gltf::material::AlphaMode::Mask => Alpha::Mask(m.alpha_cutoff().unwrap_or(0.5)),
                    gltf::material::AlphaMode::Blend => Alpha::Blend,
                },
                double_sided: m.double_sided(),
                ue_material: ue.and_then(|v| v.get("ue_material").and_then(|s| s.as_str()).map(String::from)),
            }
        })
        .collect();

    // Decode only images that a drawn material uses.
    let mut used = vec![false; doc.images().len()];
    for p in &prims {
        if let Some(m) = p.material.and_then(|i| materials.get(i)) {
            for i in [m.base_image, m.emissive_image].into_iter().flatten() {
                used[i] = true;
            }
        }
    }
    let images = doc
        .images()
        .map(|img| {
            if !used[img.index()] {
                return None;
            }
            match img.source() {
                gltf::image::Source::View { view, .. } => {
                    let b = buffers.get(view.buffer().index())?;
                    decode_image(b.0.get(view.offset()..view.offset() + view.length())?, max_tex, point)
                }
                gltf::image::Source::Uri { uri, .. } => {
                    if let Some(data) = uri.strip_prefix("data:") {
                        let b64 = data.split_once(";base64,")?.1;
                        use base64::Engine;
                        let raw = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
                        decode_image(&raw, max_tex, point)
                    } else {
                        let p = find_texture(base, &[&percent_decode(uri)])?;
                        decode_image(&std::fs::read(p).ok()?, max_tex, point)
                    }
                }
            }
        })
        .collect();

    let extras = doc_asset_extras(&bytes);
    let mut m = Model::finish(prims, materials, images);
    m.rigged = doc.skins().len() > 0;
    m.bones = doc.skins().map(|s| s.joints().len()).max().unwrap_or(0);
    m.clips = doc.animations().map(|a| a.name().unwrap_or("clip").to_string()).collect();
    m.source_asset = extras.as_ref().and_then(|e| e.get("source_asset")?.as_str().map(String::from));
    m.animation_library_for = extras.as_ref().and_then(|e| e.get("animation_library_for")?.as_str().map(String::from));
    Ok(m)
}

/// asset.extras straight from the JSON (the gltf crate doesn't expose asset extras). Works for .glb and .gltf.
fn doc_asset_extras(bytes: &[u8]) -> Option<serde_json::Value> {
    let json = if bytes.starts_with(b"glTF") {
        let n = u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?) as usize;
        bytes.get(20..20 + n)?
    } else {
        bytes
    };
    let j: serde_json::Value = serde_json::from_slice(json).ok()?;
    j.get("asset")?.get("extras").cloned()
}

// ---------------------------------------------------------------- FBX / OBJ (ufbx)

fn load_ufbx(path: &Path, max_tex: u32, point: bool) -> Result<Model> {
    let opts = ufbx::LoadOpts {
        target_axes: ufbx::CoordinateAxes::right_handed_y_up(),
        target_unit_meters: 1.0,
        space_conversion: ufbx::SpaceConversion::ModifyGeometry,
        generate_missing_normals: true,
        load_external_files: true,
        ignore_missing_external_files: true,
        obj_search_mtl_by_filename: true,
        ..Default::default()
    };
    let p = path.to_string_lossy();
    let scene = ufbx::load_file(&p, opts).map_err(|e| anyhow!("parse: {}", e.description))?;
    let dir = path.parent().unwrap_or(Path::new("."));

    // materials and their textures (images indexed like scene.textures)
    let mut materials: Vec<Material> = Vec::new();
    for m in &scene.materials {
        let pbr = &m.pbr;
        let fbx = &m.fbx;
        let col = if pbr.base_color.has_value { pbr.base_color.value_vec4 } else { fbx.diffuse_color.value_vec4 };
        let f = if pbr.base_factor.has_value { pbr.base_factor.value_vec4.x } else { 1.0 };
        let tex = pbr.base_color.texture.as_ref().or(fbx.diffuse_color.texture.as_ref());
        let opacity_tex = pbr.opacity.texture.is_some() || fbx.transparency_factor.texture.is_some() || fbx.transparency_color.texture.is_some();
        let opacity = if pbr.opacity.has_value { pbr.opacity.value_vec4.x } else { 1.0 };
        let em = if pbr.emission_color.has_value { pbr.emission_color.value_vec4 } else { fbx.emission_color.value_vec4 };
        let ef = if pbr.emission_factor.has_value { pbr.emission_factor.value_vec4.x } else { fbx.emission_factor.value_vec4.x };
        let em_tex = pbr.emission_color.texture.as_ref().or(fbx.emission_color.texture.as_ref());
        materials.push(Material {
            name: m.element.name.to_string(),
            base_factor: [(col.x * f) as f32, (col.y * f) as f32, (col.z * f) as f32, (opacity) as f32],
            base_image: tex.map(|t| t.element.typed_id as usize),
            emissive_factor: [(em.x * ef) as f32, (em.y * ef) as f32, (em.z * ef) as f32],
            emissive_image: em_tex.map(|t| t.element.typed_id as usize),
            alpha: if opacity_tex {
                Alpha::Mask(0.5)
            } else if opacity < 0.99 {
                Alpha::Blend
            } else {
                Alpha::Opaque
            },
            double_sided: true,
            ue_material: None,
        });
    }

    let mut prims = Vec::new();
    let mut tri = Vec::new();
    for node in &scene.nodes {
        let Some(mesh) = node.mesh.as_ref() else { continue };
        let g = &node.geometry_to_world;
        // per-instance materials override the mesh's
        let mats: Vec<Option<usize>> = if !node.materials.is_empty() {
            node.materials.iter().map(|m| Some(m.element.typed_id as usize)).collect()
        } else {
            mesh.materials.iter().map(|m| Some(m.element.typed_id as usize)).collect()
        };
        let mut parts: HashMap<Option<usize>, Prim> = HashMap::new();
        tri.resize(mesh.max_face_triangles * 3, 0u32);
        for (fi, face) in mesh.faces.iter().enumerate() {
            if face.num_indices < 3 {
                continue;
            }
            let mi = mesh.face_material.get(fi).and_then(|i| mats.get(*i as usize).copied()).flatten();
            let prim = parts.entry(mi).or_insert_with(|| Prim { vertices: vec![], indices: vec![], material: mi });
            let n = mesh.triangulate_face(&mut tri, *face) as usize;
            for &ix in &tri[..n * 3] {
                let ix = ix as usize;
                let p = ufbx::transform_position(g, mesh.vertex_position[ix]);
                let nrm = if mesh.vertex_normal.exists { ufbx::transform_direction(g, mesh.vertex_normal[ix]) } else { ufbx::Vec3::default() };
                let nv = Vec3::new(nrm.x as f32, nrm.y as f32, nrm.z as f32).normalize_or_zero();
                let uv = if mesh.vertex_uv.exists {
                    let u = mesh.vertex_uv[ix];
                    [u.x as f32, 1.0 - u.y as f32] // FBX/OBJ UVs start at the bottom, glTF's at the top
                } else {
                    [0.0; 2]
                };
                prim.indices.push(prim.vertices.len() as u32);
                prim.vertices.push(Vertex { pos: [p.x as f32, p.y as f32, p.z as f32], normal: nv.into(), uv });
            }
        }
        for (_, mut p) in parts {
            if !mesh.vertex_normal.exists {
                let idx = p.indices.clone();
                fill_flat_normals(&mut p.vertices, &idx);
            }
            prims.push(p);
        }
    }

    // decode the textures that a drawn material uses
    let mut used = vec![false; scene.textures.len()];
    for p in &prims {
        if let Some(m) = p.material.and_then(|i| materials.get(i)) {
            for i in [m.base_image, m.emissive_image].into_iter().flatten() {
                if let Some(u) = used.get_mut(i) {
                    *u = true;
                }
            }
        }
    }
    let images = scene
        .textures
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if !used[i] {
                return None;
            }
            if !t.content.is_empty() {
                return decode_image(&t.content, max_tex, point);
            }
            let f = find_texture(dir, &[t.absolute_filename.as_ref(), t.relative_filename.as_ref(), t.filename.as_ref()])?;
            decode_image(&std::fs::read(f).ok()?, max_tex, point)
        })
        .collect();

    let mut m = Model::finish(prims, materials, images);
    // the mesh's own vertex count, not the per-corner copies made above
    m.vertex_count = scene.nodes.iter().filter_map(|n| n.mesh.as_ref()).map(|mesh| mesh.num_vertices).sum();
    m.rigged = !scene.skin_deformers.is_empty();
    m.bones = scene.skin_deformers.iter().map(|s| s.clusters.len()).max().unwrap_or(0);
    m.clips = scene
        .anim_stacks
        .iter()
        .filter(|s| s.time_end > s.time_begin)
        .map(|s| if s.element.name.is_empty() { "clip".to_string() } else { s.element.name.to_string() })
        .collect();
    Ok(m)
}

// ---------------------------------------------------------------- STL / PLY

fn load_stl(path: &Path) -> Result<Model> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let mesh = stl_io::read_stl(&mut f).map_err(|e| anyhow!("parse: {e}"))?;
    // STL is usually Z-up: turn it to glTF's Y-up. Flat shading, one vertex per corner.
    let zup = |v: stl_io::Vector<f32>| [v[0], v[2], -v[1]];
    let mut verts = Vec::with_capacity(mesh.faces.len() * 3);
    for f in &mesh.faces {
        for &vi in &f.vertices {
            verts.push(Vertex { pos: zup(mesh.vertices[vi]), normal: [0.0; 3], uv: [0.0; 2] });
        }
    }
    let indices: Vec<u32> = (0..verts.len() as u32).collect();
    fill_flat_normals(&mut verts, &indices);
    let mut m = Model::finish(vec![Prim { vertices: verts, indices, material: Some(0) }], vec![Material::plain("stl")], vec![]);
    m.vertex_count = mesh.vertices.len();
    Ok(m)
}

fn load_ply(path: &Path) -> Result<Model> {
    use ply_rs::{parser::Parser, ply::Property};
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let ply = Parser::<ply_rs::ply::DefaultElement>::new().read_ply(&mut f).map_err(|e| anyhow!("parse: {e}"))?;
    let num = |p: Option<&Property>| -> Option<f32> {
        Some(match p? {
            Property::Float(v) => *v,
            Property::Double(v) => *v as f32,
            Property::Int(v) => *v as f32,
            Property::UInt(v) => *v as f32,
            Property::Short(v) => *v as f32,
            Property::UShort(v) => *v as f32,
            Property::Char(v) => *v as f32,
            Property::UChar(v) => *v as f32,
            _ => return None,
        })
    };
    let vs = ply.payload.get("vertex").ok_or_else(|| anyhow!("no vertices"))?;
    let mut verts: Vec<Vertex> = vs
        .iter()
        .map(|e| {
            let g = |k: &str| num(e.get(k)).unwrap_or(0.0);
            let uv = [num(e.get("s").or(e.get("u"))).unwrap_or(0.0), 1.0 - num(e.get("t").or(e.get("v"))).unwrap_or(0.0)];
            // PLY is usually Z-up (scanners, Blender): turn it to glTF's Y-up
            Vertex { pos: [g("x"), g("z"), -g("y")], normal: [g("nx"), g("nz"), -g("ny")], uv }
        })
        .collect();
    let mut indices = Vec::new();
    for e in ply.payload.get("face").into_iter().flatten() {
        let list: Vec<u32> = match e.get("vertex_indices").or(e.get("vertex_index")) {
            Some(Property::ListInt(v)) => v.iter().map(|x| *x as u32).collect(),
            Some(Property::ListUInt(v)) => v.clone(),
            Some(Property::ListUChar(v)) => v.iter().map(|x| *x as u32).collect(),
            Some(Property::ListShort(v)) => v.iter().map(|x| *x as u32).collect(),
            Some(Property::ListUShort(v)) => v.iter().map(|x| *x as u32).collect(),
            _ => continue,
        };
        for k in 1..list.len().saturating_sub(1) {
            indices.extend([list[0], list[k], list[k + 1]]);
        }
    }
    if indices.is_empty() {
        bail!("no faces (a point cloud)");
    }
    indices.retain(|i| (*i as usize) < verts.len());
    if verts.iter().all(|v| v.normal == [0.0; 3]) {
        fill_flat_normals(&mut verts, &indices);
    }
    Ok(Model::finish(vec![Prim { vertices: verts, indices, material: Some(0) }], vec![Material::plain("ply")], vec![]))
}

fn fill_flat_normals(v: &mut [Vertex], idx: &[u32]) {
    let mut acc = vec![Vec3::ZERO; v.len()];
    for t in idx.chunks_exact(3) {
        let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
        if a >= v.len() || b >= v.len() || c >= v.len() {
            continue;
        }
        let n = (Vec3::from(v[b].pos) - Vec3::from(v[a].pos)).cross(Vec3::from(v[c].pos) - Vec3::from(v[a].pos));
        for i in [a, b, c] {
            acc[i] += n;
        }
    }
    for (vv, n) in v.iter_mut().zip(acc) {
        vv.normal = n.normalize_or_zero().into();
    }
}

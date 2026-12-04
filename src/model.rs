//! Loads a .glb into world-space triangles (rigged meshes in rest pose) plus the facts used for tags.
use anyhow::{anyhow, Context, Result};
use glam::{Mat4, Vec3};
use std::path::Path;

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

pub fn load(path: &Path, max_tex: u32, point: bool) -> Result<Model> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    // Accessors without a bufferView (all-zero morph targets) are valid glTF but fail the crate's validation.
    let gltf = gltf::Gltf::from_slice(&bytes)
        .or_else(|_| gltf::Gltf::from_slice_without_validation(&bytes))
        .map_err(|e| anyhow!("parse: {e}"))?;
    let doc = &gltf.document;
    let blob: &[u8] = gltf.blob.as_deref().unwrap_or(&[]);
    let buf = |b: gltf::Buffer| -> Option<&[u8]> {
        match b.source() {
            gltf::buffer::Source::Bin => Some(blob),
            _ => None,
        }
    };

    let globals = node_globals(doc);
    let mut prims = Vec::new();
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    let mut tri_count = 0usize;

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
                let wn = normals
                    .as_ref()
                    .map(|n| m.transform_vector3(n[i]).normalize_or_zero())
                    .unwrap_or(Vec3::ZERO);
                lo = lo.min(wp);
                hi = hi.max(wp);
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
            tri_count += indices.len() / 3;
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
            let data = match img.source() {
                gltf::image::Source::View { view, .. } if view.buffer().index() == 0 => {
                    blob.get(view.offset()..view.offset() + view.length())?
                }
                _ => return None,
            };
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
        })
        .collect();

    let extras = doc_asset_extras(&bytes);
    let vertex_count = prims.iter().map(|p| p.vertices.len()).sum();
    if prims.is_empty() {
        lo = Vec3::ZERO;
        hi = Vec3::ZERO;
    }
    Ok(Model {
        prims,
        materials,
        images,
        bbox_min: lo,
        bbox_max: hi,
        vertex_count,
        triangle_count: tri_count,
        rigged: doc.skins().len() > 0,
        bones: doc.skins().map(|s| s.joints().len()).max().unwrap_or(0),
        clips: doc.animations().map(|a| a.name().unwrap_or("clip").to_string()).collect(),
        source_asset: extras.as_ref().and_then(|e| e.get("source_asset")?.as_str().map(String::from)),
        animation_library_for: extras.as_ref().and_then(|e| e.get("animation_library_for")?.as_str().map(String::from)),
    })
}

/// asset.extras straight from the JSON chunk (the gltf crate doesn't expose asset extras).
fn doc_asset_extras(bytes: &[u8]) -> Option<serde_json::Value> {
    let n = u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?) as usize;
    let j: serde_json::Value = serde_json::from_slice(bytes.get(20..20 + n)?).ok()?;
    j.get("asset")?.get("extras").cloned()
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

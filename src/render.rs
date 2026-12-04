//! Headless wgpu thumbnail renderer: one fitted 3/4 view per model, transparent background.
use crate::model::{Alpha, Model};
use anyhow::{anyhow, Result};
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

const MSAA: u32 = 4;
const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

const SHADER: &str = r#"
struct Frame { view_proj: mat4x4<f32>, light: vec4<f32>, view_dir: vec4<f32> };
struct Mat { base: vec4<f32>, emissive: vec4<f32>, params: vec4<f32> };
@group(0) @binding(0) var<uniform> frame: Frame;
@group(1) @binding(0) var<uniform> mat: Mat;
@group(1) @binding(1) var base_tex: texture_2d<f32>;
@group(1) @binding(2) var em_tex: texture_2d<f32>;
@group(1) @binding(3) var samp: sampler;

struct VOut { @builtin(position) clip: vec4<f32>, @location(0) n: vec3<f32>, @location(1) uv: vec2<f32> };

@vertex fn vs(@location(0) pos: vec3<f32>, @location(1) n: vec3<f32>, @location(2) uv: vec2<f32>) -> VOut {
    var o: VOut;
    o.clip = frame.view_proj * vec4<f32>(pos, 1.0);
    o.n = n; o.uv = uv;
    return o;
}

@fragment fn fs(v: VOut) -> @location(0) vec4<f32> {
    let c = mat.base * textureSample(base_tex, samp, v.uv);
    let mode = mat.params.y;
    if (mode > 0.5 && mode < 1.5 && c.a < mat.params.x) { discard; }
    var light = 1.0;
    if (length(v.n) > 0.001) {
        var n = normalize(v.n);
        // Thumbnails ignore winding: light the side facing the camera.
        if (dot(n, frame.view_dir.xyz) < 0.0) { n = -n; }
        let key = max(dot(n, frame.light.xyz), 0.0);
        let sky = 0.5 + 0.5 * n.y;
        light = 0.38 + 0.22 * sky + 0.62 * key;
    }
    let e = mat.emissive.rgb * textureSample(em_tex, samp, v.uv).rgb;
    var a = 1.0;
    if (mode > 1.5) { a = c.a; }
    return vec4<f32>(c.rgb * light + e, a);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameU {
    view_proj: [[f32; 4]; 4],
    light: [f32; 4],
    view_dir: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MatU {
    base: [f32; 4],
    emissive: [f32; 4],
    params: [f32; 4],
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    opaque: wgpu::RenderPipeline,
    blend: wgpu::RenderPipeline,
    frame_bgl: wgpu::BindGroupLayout,
    mat_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: wgpu::TextureView,
    pub size: u32,
    pub adapter_name: String,
}

/// Rendered image (RGBA8, sRGB, straight alpha) plus the camera direction used.
pub struct Shot {
    pub size: u32,
    pub rgba: Vec<u8>,
}

impl Renderer {
    pub fn new(size: u32, point: bool) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| anyhow!("no GPU adapter: {e}"))?;
        let adapter_name = adapter.get_info().name;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("modelshelf"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))?;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let uniform = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let tex = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &[uniform(0)] });
        let mat_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                uniform(0),
                tex(1),
                tex(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&frame_bgl), Some(&mat_bgl)],
            immediate_size: 0,
        });
        let pipeline = |blend: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<crate::model::Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2],
                    })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: COLOR,
                        blend: Some(if blend { wgpu::BlendState::ALPHA_BLENDING } else { wgpu::BlendState::REPLACE }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(!blend),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: MSAA, ..Default::default() },
                multiview_mask: None,
                cache: None,
            })
        };
        let opaque = pipeline(false);
        let blend = pipeline(true);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: if point { wgpu::FilterMode::Nearest } else { wgpu::FilterMode::Linear },
            min_filter: if point { wgpu::FilterMode::Nearest } else { wgpu::FilterMode::Linear },
            ..Default::default()
        });
        let white = Self::upload(&device, &queue, 1, 1, &[255, 255, 255, 255]);
        Ok(Self { device, queue, opaque, blend, frame_bgl, mat_bgl, sampler, white, size, adapter_name })
    }

    fn upload(device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, rgba: &[u8]) -> wgpu::TextureView {
        let t = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: COLOR,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            rgba,
        );
        t.create_view(&Default::default())
    }

    /// `flip`: the model faces -Z (Unreal exports) instead of glTF's +Z, so look at it from the other side.
    pub fn render(&self, m: &Model, flip: bool) -> Result<Shot> {
        let d = &self.device;
        let size = self.size;
        let (view_proj, view_dir, light) = fit_camera(m, flip);

        let frame_buf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&FrameU {
                view_proj: view_proj.to_cols_array_2d(),
                light: light.extend(0.0).into(),
                view_dir: view_dir.extend(0.0).into(),
            }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let frame_bg = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.frame_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: frame_buf.as_entire_binding() }],
        });

        let views: Vec<Option<wgpu::TextureView>> = m
            .images
            .iter()
            .map(|im| im.as_ref().map(|im| Self::upload(d, &self.queue, im.width, im.height, &im.rgba)))
            .collect();
        // Material bind groups; index materials.len() = default white material.
        let mut mat_bgs = Vec::with_capacity(m.materials.len() + 1);
        let mut mat_alpha = Vec::with_capacity(m.materials.len() + 1);
        for mi in 0..=m.materials.len() {
            let (u, base_v, em_v, alpha) = match m.materials.get(mi) {
                Some(mat) => {
                    let (mode, cut) = match mat.alpha {
                        Alpha::Opaque => (0.0, 0.0),
                        Alpha::Mask(c) => (1.0, c),
                        Alpha::Blend => (2.0, 0.0),
                    };
                    let tv = |i: Option<usize>| i.and_then(|i| views.get(i)?.as_ref()).unwrap_or(&self.white);
                    let em = if mat.emissive_image.is_some() || mat.emissive_factor.iter().any(|v| *v > 0.0) {
                        mat.emissive_factor
                    } else {
                        [0.0; 3]
                    };
                    (
                        MatU { base: mat.base_factor, emissive: [em[0], em[1], em[2], 0.0], params: [cut, mode, 0.0, 0.0] },
                        tv(mat.base_image),
                        tv(mat.emissive_image),
                        mat.alpha,
                    )
                }
                None => (
                    MatU { base: [0.8, 0.8, 0.8, 1.0], emissive: [0.0; 4], params: [0.0; 4] },
                    &self.white,
                    &self.white,
                    Alpha::Opaque,
                ),
            };
            let ub = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::bytes_of(&u),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            mat_bgs.push(d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.mat_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: ub.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(base_v) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(em_v) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            }));
            mat_alpha.push(alpha);
        }

        let meshes: Vec<(wgpu::Buffer, wgpu::Buffer, u32, usize)> = m
            .prims
            .iter()
            .filter(|p| !p.indices.is_empty())
            .map(|p| {
                let vb = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents: bytemuck::cast_slice(&p.vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                });
                let ib = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents: bytemuck::cast_slice(&p.indices),
                    usage: wgpu::BufferUsages::INDEX,
                });
                let mi = p.material.filter(|i| *i < m.materials.len()).unwrap_or(m.materials.len());
                (vb, ib, p.indices.len() as u32, mi)
            })
            .collect();

        let target = |samples, format, usage| {
            d.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let msaa = target(MSAA, COLOR, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let resolve = target(1, COLOR, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let depth = target(MSAA, DEPTH, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let (msaa_v, resolve_v, depth_v) =
            (msaa.create_view(&Default::default()), resolve.create_view(&Default::default()), depth.create_view(&Default::default()));

        let mut enc = d.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &msaa_v,
                    depth_slice: None,
                    resolve_target: Some(&resolve_v),
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Discard },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_v,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &frame_bg, &[]);
            for blend_pass in [false, true] {
                pass.set_pipeline(if blend_pass { &self.blend } else { &self.opaque });
                for (vb, ib, n, mi) in &meshes {
                    if (mat_alpha[*mi] == Alpha::Blend) != blend_pass {
                        continue;
                    }
                    pass.set_bind_group(1, &mat_bgs[*mi], &[]);
                    pass.set_vertex_buffer(0, vb.slice(..));
                    pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..*n, 0, 0..1);
                }
            }
        }
        let row = size * 4; // 512*4 and 256*4 are multiples of 256
        assert!(row % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT == 0, "thumbnail size must be a multiple of 64");
        let readback = d.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (row * size) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            resolve.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(size) },
            },
            wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
        );
        let idx = self.queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        d.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None })
            .map_err(|e| anyhow!("gpu poll: {e}"))?;
        rx.recv()?.map_err(|e| anyhow!("map: {e}"))?;
        let rgba = slice.get_mapped_range().map_err(|e| anyhow!("map range: {e:?}"))?.to_vec();
        readback.unmap();
        Ok(Shot { size, rgba })
    }
}

/// Orthographic 3/4 front view fitted tightly to the vertices. glTF models face +Z;
/// Unreal exports face -Z (UE +Y), which `flip` handles.
fn fit_camera(m: &Model, flip: bool) -> (Mat4, Vec3, Vec3) {
    let c = (m.bbox_min + m.bbox_max) * 0.5;
    let r = ((m.bbox_max - m.bbox_min).length() * 0.5).max(1e-4);
    // from target towards camera: front-left, a bit above
    let dir = if flip { Vec3::new(0.55, 0.42, -0.72) } else { Vec3::new(-0.55, 0.42, 0.72) }.normalize();
    let eye = c + dir * r * 3.0;
    let view = look_at_rh(eye, c, Vec3::Y);
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    let total: usize = m.prims.iter().map(|p| p.vertices.len()).sum();
    let stride = (total / 400_000).max(1);
    for p in &m.prims {
        for v in p.vertices.iter().step_by(stride) {
            let q = view.transform_point3(Vec3::from(v.pos));
            lo = lo.min(q);
            hi = hi.max(q);
        }
    }
    if total == 0 {
        lo = Vec3::splat(-1.0);
        hi = Vec3::splat(1.0);
    }
    let half = ((hi.x - lo.x).max(hi.y - lo.y) * 0.5 * 1.06).max(1e-4);
    let (cx, cy) = ((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5);
    let depth_pad = (hi.z - lo.z) * 0.02 + 1e-3;
    let proj = orthographic_rh(cx - half, cx + half, cy - half, cy + half, -hi.z - depth_pad, -lo.z + depth_pad);
    let right = dir.cross(Vec3::Y).normalize_or_zero();
    let light = (Vec3::Y * 0.8 - right * 0.35 + dir * 0.55).normalize();
    (proj * view, dir, light)
}

fn look_at_rh(eye: Vec3, target: Vec3, up: Vec3) -> Mat4 {
    let f = (target - eye).normalize();
    let s = f.cross(up).normalize();
    let u = s.cross(f);
    Mat4::from_cols(
        glam::Vec4::new(s.x, u.x, -f.x, 0.0),
        glam::Vec4::new(s.y, u.y, -f.y, 0.0),
        glam::Vec4::new(s.z, u.z, -f.z, 0.0),
        glam::Vec4::new(-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0),
    )
}

/// Right-handed orthographic projection with depth 0..1 (wgpu).
fn orthographic_rh(l: f32, r: f32, b: f32, t: f32, near: f32, far: f32) -> Mat4 {
    let (rw, rh, rd) = (1.0 / (r - l), 1.0 / (t - b), 1.0 / (near - far));
    Mat4::from_cols(
        glam::Vec4::new(2.0 * rw, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, 2.0 * rh, 0.0, 0.0),
        glam::Vec4::new(0.0, 0.0, rd, 0.0),
        glam::Vec4::new(-(l + r) * rw, -(t + b) * rh, rd * near, 1.0),
    )
}

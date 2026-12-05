//! Draws the world with wgpu, on WebGPU where the browser has it and WebGL 2
//! where it does not.

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use rve_voxel::{CHUNK_SIZE, mesh::QUAD_SIZE, mesh::VERTEX_SIZE};
use wgpu::util::DeviceExt;

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24Plus;
const SKY: [f32; 3] = [0.62, 0.78, 0.94];
const NIGHT_SKY: [f32; 3] = [0.03, 0.04, 0.09];
const FOV_Y: f32 = 70.0;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    view_proj: [[f32; 4]; 4],
    camera: [f32; 4],
    fog_color: [f32; 4],
    fog: [f32; 4],
    sun: [f32; 4],
}

/// One cube to draw: an entity.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Cube {
    pub center: [f32; 3],
    pub size: f32,
    /// RGB, and 255 in the fourth byte for a glowing cube.
    pub color: [u8; 4],
}

/// What changes from frame to frame.
pub struct Scene<'a> {
    pub eye: Vec3,
    pub forward: Vec3,
    /// How far the player can see, in blocks.
    pub view_distance: f32,
    pub cubes: &'a [Cube],
    /// Block to draw an outline around.
    pub outline: Option<[i32; 3]>,
    /// Brightness of the sky, from 0.0 at night to 1.0.
    pub daylight: f32,
}

#[derive(Clone, Copy, Default)]
pub struct FrameStats {
    pub chunks_drawn: u32,
    pub chunks_total: u32,
    pub quads_drawn: u32,
}

struct ChunkMesh {
    vertices: wgpu::Buffer,
    quads: u32,
    placement: wgpu::BindGroup,
}

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    depth: wgpu::TextureView,
    backend: &'static str,
    /// Exponent applied to colours on output; see the shader.
    gamma: f32,

    globals: wgpu::Buffer,
    globals_group: wgpu::BindGroup,
    placement_layout: wgpu::BindGroupLayout,

    chunk_pipeline: wgpu::RenderPipeline,
    chunks: HashMap<[i32; 3], ChunkMesh>,
    /// Indices for quads; every chunk mesh uses a prefix of it.
    quad_indices: wgpu::Buffer,
    quad_capacity: u32,

    entity_pipeline: wgpu::RenderPipeline,
    cube_vertices: wgpu::Buffer,
    cube_instances: wgpu::Buffer,
    cube_capacity: usize,

    outline_pipeline: wgpu::RenderPipeline,
    outline_vertices: wgpu::Buffer,
    outline_origin: wgpu::Buffer,
    outline_group: wgpu::BindGroup,
}

impl Renderer {
    pub async fn new(canvas: web_sys::HtmlCanvasElement) -> Result<Self, String> {
        let (width, height) = (canvas.width().max(1), canvas.height().max(1));
        let instance =
            wgpu::util::new_instance_with_webgpu_detection(wgpu::InstanceDescriptor::new_without_display_handle())
                .await;
        let surface = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
            .map_err(|e| format!("cannot draw to the canvas: {e}"))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(|e| format!("no usable graphics adapter: {e}"))?;
        let backend = match adapter.get_info().backend {
            wgpu::Backend::BrowserWebGpu => "WebGPU",
            wgpu::Backend::Gl => "WebGL 2",
            _ => "native",
        };
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("rve"),
                // Ask for no more than WebGL 2 offers, so both backends
                // exercise the same code paths.
                required_limits: wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
                ..Default::default()
            })
            .await
            .map_err(|e| format!("cannot open the graphics device: {e}"))?;

        let mut config = surface
            .get_default_config(&adapter, width, height)
            .ok_or("the canvas is not supported by the graphics adapter")?;
        let formats = surface.get_capabilities(&adapter).formats;
        if let Some(linear) = formats.iter().copied().find(|format| !format.has_srgb_suffix()) {
            config.format = linear;
        }
        let gamma = if config.format.has_srgb_suffix() { 2.2 } else { 1.0 };
        surface.configure(&device, &config);
        let depth = create_depth(&device, &config);

        let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let uniform_layout = |label: &str, visibility| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            })
        };
        let globals_layout = uniform_layout("globals", wgpu::ShaderStages::VERTEX_FRAGMENT);
        let placement_layout = uniform_layout("placement", wgpu::ShaderStages::VERTEX);

        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_group = uniform_group(&device, &globals_layout, &globals);

        let pipeline = |label: &str,
                        layouts: &[Option<&wgpu::BindGroupLayout>],
                        vertex: &str,
                        fragment: &str,
                        buffers: &[Option<wgpu::VertexBufferLayout>],
                        topology: wgpu::PrimitiveTopology| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: layouts,
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState { topology, cull_mode: Some(wgpu::Face::Back), ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(config.format.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

        let chunk_pipeline = pipeline(
            "chunks",
            &[Some(&globals_layout), Some(&placement_layout)],
            "chunk_vertex",
            "surface_fragment",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: VERTEX_SIZE as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Uint8x4, 1 => Unorm8x4],
            })],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let entity_pipeline = pipeline(
            "entities",
            &[Some(&globals_layout)],
            "entity_vertex",
            "surface_fragment",
            &[
                Some(wgpu::VertexBufferLayout {
                    array_stride: 24,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
                }),
                Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<Cube>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![2 => Float32x4, 3 => Unorm8x4],
                }),
            ],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let outline_pipeline = pipeline(
            "outline",
            &[Some(&globals_layout), Some(&placement_layout)],
            "outline_vertex",
            "outline_fragment",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3],
            })],
            wgpu::PrimitiveTopology::LineList,
        );

        let vertex_buffer = |label: &str, contents: &[u8]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents,
                usage: wgpu::BufferUsages::VERTEX,
            })
        };
        let cube_vertices = vertex_buffer("cube", bytemuck::cast_slice(&cube_triangles()));
        let outline_vertices = vertex_buffer("outline", bytemuck::cast_slice(&cube_edges()));
        let outline_origin = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("outline origin"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let outline_group = uniform_group(&device, &placement_layout, &outline_origin);

        let quad_capacity = 4096;
        let quad_indices = create_quad_indices(&device, &queue, quad_capacity);
        let cube_capacity = 1024;
        let cube_instances = create_cube_instances(&device, cube_capacity);

        Ok(Self {
            surface,
            device,
            queue,
            config,
            depth,
            backend,
            gamma,
            globals,
            globals_group,
            placement_layout,
            chunk_pipeline,
            chunks: HashMap::new(),
            quad_indices,
            quad_capacity,
            entity_pipeline,
            cube_vertices,
            cube_instances,
            cube_capacity,
            outline_pipeline,
            outline_vertices,
            outline_origin,
            outline_group,
        })
    }

    /// Which graphics API is in use, for display.
    pub fn backend(&self) -> &'static str {
        self.backend
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) != (self.config.width, self.config.height) {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
            self.depth = create_depth(&self.device, &self.config);
        }
    }

    /// Replaces the geometry of a chunk; empty `vertices` removes it.
    pub fn set_chunk(&mut self, pos: [i32; 3], vertices: &[u8]) {
        if vertices.is_empty() {
            self.chunks.remove(&pos);
            return;
        }
        let quads = (vertices.len() / QUAD_SIZE) as u32;
        if quads > self.quad_capacity {
            self.quad_capacity = quads.next_power_of_two();
            self.quad_indices = create_quad_indices(&self.device, &self.queue, self.quad_capacity);
        }
        let buffer = upload(
            &self.device,
            &self.queue,
            "chunk",
            &vertices[..quads as usize * QUAD_SIZE],
            wgpu::BufferUsages::VERTEX,
        );
        let origin = pos.map(|v| (v * CHUNK_SIZE) as f32);
        let uniform = upload(
            &self.device,
            &self.queue,
            "chunk origin",
            bytemuck::cast_slice(&[origin[0], origin[1], origin[2], 0.0]),
            wgpu::BufferUsages::UNIFORM,
        );
        let placement = uniform_group(&self.device, &self.placement_layout, &uniform);
        self.chunks.insert(pos, ChunkMesh { vertices: buffer, quads, placement });
    }

    pub fn remove_chunk(&mut self, pos: [i32; 3]) {
        self.chunks.remove(&pos);
    }

    pub fn render(&mut self, scene: &Scene) -> FrameStats {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return FrameStats::default();
            }
            _ => return FrameStats::default(),
        };
        let target = frame.texture.create_view(&Default::default());

        let aspect = self.config.width as f32 / self.config.height as f32;
        let far = (scene.view_distance * 1.5).max(64.0);
        let view_proj = perspective(FOV_Y.to_radians(), aspect, 0.1, far) * look_to(scene.eye, scene.forward);
        let daylight = scene.daylight.clamp(0.0, 1.0);
        let sky = [0, 1, 2].map(|i| NIGHT_SKY[i] + (SKY[i] - NIGHT_SKY[i]) * daylight);
        let globals = Globals {
            view_proj: view_proj.to_cols_array_2d(),
            camera: scene.eye.extend(1.0).to_array(),
            fog_color: [sky[0], sky[1], sky[2], 1.0],
            fog: [scene.view_distance * 0.55, scene.view_distance * 0.98, self.gamma, daylight],
            sun: Vec3::new(0.45, 0.8, 0.3).normalize().extend(0.0).to_array(),
        };
        self.queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));

        if scene.cubes.len() > self.cube_capacity {
            self.cube_capacity = scene.cubes.len().next_power_of_two();
            self.cube_instances = create_cube_instances(&self.device, self.cube_capacity);
        }
        self.queue.write_buffer(&self.cube_instances, 0, bytemuck::cast_slice(scene.cubes));
        if let Some(block) = scene.outline {
            let origin = block.map(|v| v as f32);
            self.queue.write_buffer(
                &self.outline_origin,
                0,
                bytemuck::cast_slice(&[origin[0], origin[1], origin[2], 0.0]),
            );
        }

        let frustum = Frustum::new(view_proj);
        let mut stats = FrameStats { chunks_total: self.chunks.len() as u32, ..Default::default() };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let sky = sky.map(|c| f64::from(c.powf(self.gamma)));
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("world"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: sky[0], g: sky[1], b: sky[2], a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.globals_group, &[]);

            pass.set_pipeline(&self.chunk_pipeline);
            pass.set_index_buffer(self.quad_indices.slice(..), wgpu::IndexFormat::Uint32);
            for (pos, chunk) in &self.chunks {
                let center = Vec3::from(pos.map(|v| ((v * CHUNK_SIZE) + CHUNK_SIZE / 2) as f32));
                if !frustum.sees_sphere(center, CHUNK_RADIUS) {
                    continue;
                }
                pass.set_bind_group(1, &chunk.placement, &[]);
                pass.set_vertex_buffer(0, chunk.vertices.slice(..));
                pass.draw_indexed(0..chunk.quads * 6, 0, 0..1);
                stats.chunks_drawn += 1;
                stats.quads_drawn += chunk.quads;
            }

            if !scene.cubes.is_empty() {
                pass.set_pipeline(&self.entity_pipeline);
                pass.set_vertex_buffer(0, self.cube_vertices.slice(..));
                pass.set_vertex_buffer(1, self.cube_instances.slice(..));
                pass.draw(0..36, 0..scene.cubes.len() as u32);
            }

            if scene.outline.is_some() {
                pass.set_pipeline(&self.outline_pipeline);
                pass.set_bind_group(1, &self.outline_group, &[]);
                pass.set_vertex_buffer(0, self.outline_vertices.slice(..));
                pass.draw(0..24, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        stats
    }
}

/// Radius of the sphere around a chunk: half its diagonal.
const CHUNK_RADIUS: f32 = CHUNK_SIZE as f32 * 0.866_025_4;

/// The six planes bounding what the camera sees.
struct Frustum([Vec4; 6]);

impl Frustum {
    fn new(view_proj: Mat4) -> Self {
        let (x, y, z, w) = (view_proj.row(0), view_proj.row(1), view_proj.row(2), view_proj.row(3));
        // Depth runs from 0 to 1, so the near plane is `z` alone.
        Self([w + x, w - x, w + y, w - y, z, w - z].map(|plane| plane / plane.truncate().length()))
    }

    fn sees_sphere(&self, center: Vec3, radius: f32) -> bool {
        self.0.iter().all(|plane| plane.dot(center.extend(1.0)) >= -radius)
    }
}

/// A right-handed perspective projection with depth from 0 (near) to 1 (far).
fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let focal = 1.0 / (fov_y * 0.5).tan();
    let range = far / (near - far);
    Mat4::from_cols(
        Vec4::new(focal / aspect, 0.0, 0.0, 0.0),
        Vec4::new(0.0, focal, 0.0, 0.0),
        Vec4::new(0.0, 0.0, range, -1.0),
        Vec4::new(0.0, 0.0, near * range, 0.0),
    )
}

/// A right-handed view matrix for a camera at `eye` facing along `forward`,
/// with +Y up.
fn look_to(eye: Vec3, forward: Vec3) -> Mat4 {
    let f = forward.normalize();
    let right = f.cross(Vec3::Y).normalize();
    let up = right.cross(f);
    Mat4::from_cols(
        Vec4::new(right.x, up.x, -f.x, 0.0),
        Vec4::new(right.y, up.y, -f.y, 0.0),
        Vec4::new(right.z, up.z, -f.z, 0.0),
        Vec4::new(-right.dot(eye), -up.dot(eye), f.dot(eye), 1.0),
    )
}

fn create_depth(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("depth"),
            size: wgpu::Extent3d { width: config.width, height: config.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&Default::default())
}

fn uniform_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, buffer: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
    })
}

/// Creates a buffer holding `contents`.
///
/// Chunk geometry arrives continuously while the player moves, so this
/// avoids `create_buffer_init`: mapping a buffer at creation makes the
/// browser set up a shared-memory region per buffer, which is slow and, in
/// some configurations, fails outright under load. `contents` must be a
/// multiple of four bytes long.
fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    contents: &[u8],
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: contents.len() as u64,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buffer, 0, contents);
    buffer
}

/// Two triangles per quad, over vertices `0 1 2` and `0 2 3`.
fn create_quad_indices(device: &wgpu::Device, queue: &wgpu::Queue, quads: u32) -> wgpu::Buffer {
    let indices: Vec<u32> = (0..quads).flat_map(|q| [0, 1, 2, 0, 2, 3].map(|i| q * 4 + i)).collect();
    upload(device, queue, "quad indices", bytemuck::cast_slice(&indices), wgpu::BufferUsages::INDEX)
}

fn create_cube_instances(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("cubes"),
        size: (capacity * size_of::<Cube>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// A unit cube centred on the origin: 36 vertices of position and normal.
fn cube_triangles() -> Vec<[f32; 6]> {
    let mut vertices = Vec::with_capacity(36);
    for normal in rve_voxel::mesh::NORMALS {
        let n = Vec3::from(normal.map(|v| v as f32));
        // Two axes spanning the face, ordered so that u × v = n.
        let u = Vec3::new(n.y, n.z, n.x);
        let v = n.cross(u);
        let corner = |a: f32, b: f32| (n + u * a + v * b) * 0.5;
        for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let p = corner(a, b);
            vertices.push([p.x, p.y, p.z, n.x, n.y, n.z]);
        }
    }
    vertices
}

/// The twelve edges of the cube from 0 to 1, as line endpoints.
fn cube_edges() -> Vec<[f32; 3]> {
    let mut lines = Vec::with_capacity(24);
    for axis in 0..3 {
        for (a, b) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
            for along in [0.0, 1.0] {
                let mut p = [0.0; 3];
                p[axis] = along;
                p[(axis + 1) % 3] = a;
                p[(axis + 2) % 3] = b;
                lines.push(p);
            }
        }
    }
    lines
}

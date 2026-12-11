use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;
use winit::window::Window;

use crate::atlas::{ATLAS_COLS, ATLAS_H, ATLAS_ROWS, ATLAS_W, Atlas, GLYPH_PX};
use crate::profile::{FitPolicy, FrameView, ProfileKind, ProfileView, Profiles};

/// One grid cell, already resolved to atlas slot + colors.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Cell {
    pub x: u32,
    pub y: u32,
    pub glyph: u32,
    pub fg: [f32; 4],
    pub bg: [f32; 4],
}

/// Per-pass uniforms: which grid, where its first cell sits on the surface,
/// how large a cell is, and the surface it is clipped against.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    grid: [u32; 2],
    origin: [f32; 2],
    cell_px: [f32; 2],
    screen: [f32; 2],
    atlas_cols: u32,
    atlas_rows: u32,
}

/// One profile's GPU state: its own uniform buffer and bind group (so the two
/// passes never share a transform) and its own instance buffer, sized to its
/// own grid area.
struct Layer {
    globals_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    inst_buf: wgpu::Buffer,
    inst_capacity: usize,
}

/// The passes a frame draws, in submission order, and their instance counts.
struct FramePlan {
    passes: [Option<ProfileKind>; 2],
    counts: [u32; 2],
}

impl FramePlan {
    /// World first, then UI, each only when it has instances. An empty plan
    /// still clears the surface.
    fn new(profiles: &Profiles, counts: [u32; 2]) -> Self {
        let mut passes = [None; 2];
        let mut n = 0;
        for &kind in profiles.pass_order() {
            if counts[kind.index()] > 0 {
                passes[n] = Some(kind);
                n += 1;
            }
        }
        Self { passes, counts }
    }

    fn kinds(&self) -> impl Iterator<Item = ProfileKind> + '_ {
        self.passes.iter().flatten().copied()
    }
}

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    layers: [Layer; 2],
    atlas_tex: wgpu::Texture,
    profiles: Profiles,
    policy: FitPolicy,
    frame: FrameView,
}

impl Renderer {
    /// Historical single-grid constructor: `grid` is the number of cells and
    /// `scale` is the integer pixel scale of each 8px glyph. The grid is
    /// fitted into the window exactly as before; this is the compatibility
    /// wrapper the app still uses until it migrates to [`Self::with_profiles`].
    pub fn new(
        event_loop: &winit::event_loop::ActiveEventLoop,
        window: Arc<Window>,
        grid: (u32, u32),
        scale: u32,
    ) -> anyhow_free::Result<Self> {
        let _ = scale; // the fit is recomputed from the window, as it always was
        Self::build(
            event_loop,
            window,
            Profiles::single(grid, GLYPH_PX),
            FitPolicy::LegacyFit,
        )
    }

    /// Two-profile constructor: a tile world and an independent UI grid, fitted
    /// as one frame with uniform letterboxing.
    pub fn with_profiles(
        event_loop: &winit::event_loop::ActiveEventLoop,
        window: Arc<Window>,
        profiles: Profiles,
    ) -> anyhow_free::Result<Self> {
        Self::build(event_loop, window, profiles, FitPolicy::Letterbox)
    }

    fn build(
        event_loop: &winit::event_loop::ActiveEventLoop,
        window: Arc<Window>,
        profiles: Profiles,
        policy: FitPolicy,
    ) -> anyhow_free::Result<Self> {
        let size = window.inner_size();
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle_from_env(
                Box::new(event_loop.owned_display_handle()),
            ));
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        tracing::info!(adapter = ?adapter.get_info().name, backend = ?adapter.get_info().backend, "gpu adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: Default::default(),
        };
        surface.configure(&device, &config);

        let atlas_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_W,
                height: ATLAS_H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_tex.create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        // One uniform buffer + bind group per profile: the passes differ in
        // grid, cell size and origin, and a shared buffer would make the second
        // pass inherit the first one's transform.
        let layer = |geometry: crate::profile::ProfileGeometry| {
            let globals_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("globals"),
                contents: bytemuck::bytes_of(&Globals::zeroed()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: globals_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&atlas_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                ],
            });
            // Capacity is the profile's own cell count; at least one cell is
            // always allocated because zero-sized buffers are invalid.
            let inst_capacity = geometry.area();
            let inst_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cells"),
                size: (inst_capacity.max(1) * std::mem::size_of::<Cell>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            Layer {
                globals_buf,
                bind_group,
                inst_buf,
                inst_capacity,
            }
        };
        let world_layer = layer(profiles.world);
        let ui_layer = layer(profiles.ui);

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let attrs =
            wgpu::vertex_attr_array![0 => Uint32x2, 1 => Uint32, 2 => Float32x4, 3 => Float32x4];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cells"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Cell>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attrs,
                })],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });

        let mut r = Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            layers: [world_layer, ui_layer],
            atlas_tex,
            profiles,
            policy,
            frame: FrameView::EMPTY,
        };
        r.write_globals();
        Ok(r)
    }

    /// Window size in physical pixels the world grid needs at the current fit.
    pub fn ideal_size(&self) -> (u32, u32) {
        self.profile_view(ProfileKind::World).pixel_size()
    }

    /// The wgpu device the renderer drives. Exposed so the devtools egui layer
    /// can share the same device/queue/surface instead of creating its own.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// The wgpu queue the renderer submits on.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// The surface color format the cells render into; egui must use the same
    /// format when it paints on top of the same frame.
    pub fn surface_format(&self) -> wgpu::TextureFormat {
        self.config.format
    }

    /// The profile geometries this renderer draws.
    pub fn profiles(&self) -> &Profiles {
        &self.profiles
    }

    /// The current whole-frame fit (uniform scale and letterbox origin).
    pub fn frame_view(&self) -> FrameView {
        self.frame
    }

    /// Cell-to-pixel mapping for one profile at the current window size.
    pub fn profile_view(&self, kind: ProfileKind) -> ProfileView {
        self.frame.profile(&self.geometry(kind))
    }

    /// The current surface size in physical pixels.
    pub fn surface_size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// The cell under a physical point in one profile's grid, using the same
    /// transform the shader draws with. `None` outside that profile, in the
    /// letterbox bars, or on a zero-sized surface.
    pub fn cell_at(&self, kind: ProfileKind, point: (f32, f32)) -> Option<(u32, u32)> {
        self.profile_view(kind).cell_at(point)
    }

    /// Which profile's cell a physical point lands on: the world grid first,
    /// then the UI grid (see [`Profiles::hit`]).
    pub fn hit(&self, point: (f32, f32)) -> Option<(ProfileKind, (u32, u32))> {
        self.profiles.hit(&self.frame, point)
    }

    /// Instance capacity of one profile's layer, in cells.
    pub fn capacity(&self, kind: ProfileKind) -> usize {
        self.layers[kind.index()].inst_capacity
    }

    fn geometry(&self, kind: ProfileKind) -> crate::profile::ProfileGeometry {
        match kind {
            ProfileKind::World => self.profiles.world,
            ProfileKind::Ui => self.profiles.ui,
        }
    }

    pub fn upload_atlas(&self, atlas: &Atlas) {
        self.queue.write_texture(
            self.atlas_tex.as_image_copy(),
            &atlas.pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_W),
                rows_per_image: Some(ATLAS_H),
            },
            wgpu::Extent3d {
                width: ATLAS_W,
                height: ATLAS_H,
                depth_or_array_layers: 1,
            },
        );
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.write_globals();
    }

    fn write_globals(&mut self) {
        self.frame = self
            .profiles
            .view((self.config.width, self.config.height), self.policy);
        let screen = [self.config.width as f32, self.config.height as f32];
        for kind in [ProfileKind::World, ProfileKind::Ui] {
            let view = self.frame.profile(&self.geometry(kind));
            let origin = view.origin();
            let globals = Globals {
                grid: [view.grid().0, view.grid().1],
                origin: [origin.0 as f32, origin.1 as f32],
                cell_px: [view.cell_px(), view.cell_px()],
                screen,
                atlas_cols: ATLAS_COLS,
                atlas_rows: ATLAS_ROWS,
            };
            self.queue.write_buffer(
                &self.layers[kind.index()].globals_buf,
                0,
                bytemuck::bytes_of(&globals),
            );
        }
    }

    pub fn render(&mut self, cells: &[Cell]) {
        self.render_layers_with(cells, &[], |_, _, _, _| Vec::new());
    }

    /// Render the cell grid, then let `overlay` draw into the same surface
    /// frame before it is presented. `overlay` receives the device, queue, the
    /// current frame's texture view, and the shared command encoder, and may
    /// append its own work (e.g. the egui devtools pass) to the encoder; any
    /// command buffers it returns (e.g. egui's per-frame user buffers) are
    /// submitted before the encoded frame. The cells always clear the frame
    /// first; an overlay that wants to composite on top must use
    /// `LoadOp::Load` for its own pass.
    pub fn render_with(
        &mut self,
        cells: &[Cell],
        overlay: impl FnOnce(
            &wgpu::Device,
            &wgpu::Queue,
            &wgpu::TextureView,
            &mut wgpu::CommandEncoder,
        ) -> Vec<wgpu::CommandBuffer>,
    ) {
        self.render_layers_with(cells, &[], overlay);
    }

    /// Render the world cells, then the UI cells on top of them in a second
    /// pass on the same surface.
    pub fn render_layers(&mut self, world: &[Cell], ui: &[Cell]) {
        self.render_layers_with(world, ui, |_, _, _, _| Vec::new());
    }

    /// The full frame: world pass (clears), UI pass (loads), then the overlay
    /// hook, all encoded into one command buffer and submitted in that order.
    pub fn render_layers_with(
        &mut self,
        world: &[Cell],
        ui: &[Cell],
        overlay: impl FnOnce(
            &wgpu::Device,
            &wgpu::Queue,
            &wgpu::TextureView,
            &mut wgpu::CommandEncoder,
        ) -> Vec<wgpu::CommandBuffer>,
    ) {
        let counts = [
            self.upload(ProfileKind::World, world),
            self.upload(ProfileKind::Ui, ui),
        ];

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = frame.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        let plan = FramePlan::new(&self.profiles, counts);
        let mut cleared = false;
        for kind in plan.kinds() {
            let load = if cleared {
                wgpu::LoadOp::Load
            } else {
                cleared = true;
                wgpu::LoadOp::Clear(CLEAR)
            };
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.layers[kind.index()].bind_group, &[]);
            pass.set_vertex_buffer(0, self.layers[kind.index()].inst_buf.slice(..));
            pass.draw(0..6, 0..plan.counts[kind.index()]);
        }
        if !cleared {
            // Nothing to draw: still clear the frame so the window never shows
            // the previous one.
            let _clear = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
        let extra = overlay(&self.device, &self.queue, &view, &mut enc);
        let encoded = enc.finish();
        self.queue.submit(extra.into_iter().chain([encoded]));
        self.queue.present(frame);
    }

    /// Upload one profile's cells, truncated to its own capacity, and return
    /// the instance count. An empty UI profile never receives a draw.
    fn upload(&self, kind: ProfileKind, cells: &[Cell]) -> u32 {
        if kind == ProfileKind::Ui && self.profiles.ui.is_empty() {
            return 0;
        }
        let layer = &self.layers[kind.index()];
        let cells = &cells[..cells.len().min(layer.inst_capacity)];
        if cells.is_empty() {
            return 0;
        }
        self.queue
            .write_buffer(&layer.inst_buf, 0, bytemuck::cast_slice(cells));
        cells.len() as u32
    }
}

const CLEAR: wgpu::Color = wgpu::Color {
    r: 0.02,
    g: 0.02,
    b: 0.03,
    a: 1.0,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Profiles, approved};

    fn plan(profiles: &Profiles, world: u32, ui: u32) -> Vec<ProfileKind> {
        FramePlan::new(profiles, [world, ui]).kinds().collect()
    }

    #[test]
    fn draws_the_world_pass_before_the_ui_pass() {
        let p = approved();
        assert_eq!(
            plan(&p, 4000, 25536),
            vec![ProfileKind::World, ProfileKind::Ui],
            "world clears the frame, UI loads on top of it"
        );
        assert_eq!(plan(&p, 4000, 0), vec![ProfileKind::World]);
        assert_eq!(plan(&p, 0, 0), Vec::new());
    }

    #[test]
    fn compatibility_profile_draws_a_single_pass() {
        let legacy = Profiles::single((114, 57), GLYPH_PX);
        assert_eq!(plan(&legacy, 6498, 0), vec![ProfileKind::World]);
        assert_eq!(legacy.capacities(), (114 * 57, 0));
    }

    #[test]
    fn each_profile_keeps_its_own_grid_and_capacity() {
        let p = approved();
        let (world, ui) = p.capacities();
        assert_eq!(world, 80 * 50);
        assert_eq!(ui, 228 * 112);
        assert_ne!(p.world.grid, p.ui.grid);
        assert_ne!(p.world.cell_px, p.ui.cell_px);
    }
}

/// Tiny local alias so this crate needs no error-handling dependency.
pub mod anyhow_free {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use glam::camera::rh::{proj::directx, view::look_at_mat4};
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, OwnedDisplayHandle};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

use crate::resources::AlphaMode;
use crate::scene::{BuiltScene, Vertex};

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SHADER: &str = include_str!("shader.wgsl");

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraUniform {
    view_proj: [[f32; 4]; 4],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    None,
    Orbit,
    Pan,
}

struct Camera {
    target: Vec3,
    yaw: f32,
    pitch: f32,
    distance: f32,
    far: f32,
}

impl Camera {
    fn new() -> Self {
        Self {
            target: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            distance: 32.0,
            far: 1000.0,
        }
    }

    fn direction(&self) -> Vec3 {
        Vec3::new(
            self.pitch.cos() * self.yaw.sin(),
            self.pitch.sin(),
            self.pitch.cos() * self.yaw.cos(),
        )
    }

    fn eye(&self) -> Vec3 {
        self.target + self.direction() * self.distance
    }

    fn view_proj(&self, aspect: f32) -> Mat4 {
        let view = look_at_mat4(self.eye(), self.target, Vec3::Y);
        let projection = directx::perspective(45.0_f32.to_radians(), aspect, 0.1, self.far);
        projection * view
    }

    fn fit(&mut self, width: usize, height: usize, length: usize, aspect: f32) {
        let vertical_half_fov = 22.5_f32.to_radians();
        let horizontal_half_fov = (vertical_half_fov.tan() * aspect.max(0.01)).atan();
        let look = Vec3::new(-1.2, -0.9, -1.3).normalize();
        let right = look.cross(Vec3::Y).normalize();
        let up = right.cross(look).normalize();
        let half_extents = Vec3::new(width as f32, height as f32, length as f32) * 0.5;
        let half_width = projected_half_extent(right, half_extents);
        let half_height = projected_half_extent(up, half_extents);
        let half_depth = projected_half_extent(look, half_extents);
        let distance_for_width = half_width / horizontal_half_fov.tan() + half_depth;
        let distance_for_height = half_height / vertical_half_fov.tan() + half_depth;
        self.distance = 8.0_f32.max(distance_for_width.max(distance_for_height) * 1.12);
        let position = -look * self.distance;
        let direction = position.normalize();
        self.yaw = direction.x.atan2(direction.z);
        self.pitch = direction.y.asin();
        self.target = Vec3::ZERO;
        self.far = (self.distance + half_depth + (10.0_f32).max(half_depth * 0.05)).max(100.0);
    }

    fn orbit(&mut self, delta_x: f32, delta_y: f32) {
        self.yaw -= delta_x * 0.008;
        self.pitch = (self.pitch + delta_y * 0.008).clamp(-1.45, 1.45);
    }

    fn pan(&mut self, delta_x: f32, delta_y: f32) {
        let look = (self.target - self.eye()).normalize();
        let right = look.cross(Vec3::Y).normalize();
        let up = right.cross(look).normalize();
        let scale = self.distance * 0.0015;
        self.target -= right * delta_x * scale;
        self.target += up * delta_y * scale;
    }

    fn zoom(&mut self, delta: f32) {
        self.distance = (self.distance * 1.15_f32.powf(-delta)).clamp(0.5, 10_000_000.0);
    }
}

fn projected_half_extent(axis: Vec3, half_extents: Vec3) -> f32 {
    axis.x.abs() * half_extents.x + axis.y.abs() * half_extents.y + axis.z.abs() * half_extents.z
}

struct Renderer {
    instance: wgpu::Instance,
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    size: winit::dpi::PhysicalSize<u32>,
    depth_view: wgpu::TextureView,
    camera: Camera,
    camera_buffer: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,
    texture_bind_group: wgpu::BindGroup,
    pipeline_opaque: wgpu::RenderPipeline,
    pipeline_cutout: wgpu::RenderPipeline,
    pipeline_translucent: wgpu::RenderPipeline,
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    draws: Vec<crate::scene::DrawBatch>,
    dimensions: [usize; 3],
    label: String,
    faces: usize,
    build_ms: f64,
    frames: u32,
    fps_started: Instant,
    last_title: String,
    started: Instant,
    first_frame_reported: bool,
}

impl Renderer {
    async fn new(
        display: OwnedDisplayHandle,
        window: Arc<Window>,
        scene: BuiltScene,
        dimensions: [usize; 3],
        label: String,
        started: Instant,
    ) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(
            Box::new(display),
        ));
        let size = window.inner_size();
        let surface = instance
            .create_surface(window.clone())
            .context("Cannot create a GPU surface for the window.")?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                ..Default::default()
            })
            .await
            .map_err(|error| anyhow!("No suitable GPU adapter: {error:?}"))?;
        let adapter_limits = adapter.limits();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("ShemBuild Rust spike"),
                required_features: wgpu::Features::empty(),
                required_limits: adapter_limits,
                ..Default::default()
            })
            .await
            .map_err(|error| anyhow!("Cannot create a GPU device: {error:?}"))?;

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|format| format.has_srgb_suffix())
            .unwrap_or_else(|| caps.formats[0]);
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::AutoVsync) {
            wgpu::PresentMode::AutoVsync
        } else {
            wgpu::PresentMode::Fifo
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            view_formats: vec![format],
            alpha_mode: caps.alpha_modes[0],
            width: size.width.max(1),
            height: size.height.max(1),
            desired_maximum_frame_latency: 2,
            present_mode,
        };
        surface.configure(&device, &config);

        let depth_view = create_depth_view(&device, config.width, config.height);

        let camera_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("camera uniform"),
            size: std::mem::size_of::<CameraUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let camera_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("camera layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let camera_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("camera bind group"),
            layout: &camera_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });

        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let texture = device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: Some("block texture array"),
                size: wgpu::Extent3d {
                    width: scene.texture_array.size,
                    height: scene.texture_array.size,
                    depth_or_array_layers: scene.texture_array.layers,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: Some(wgpu::TextureViewDimension::D2Array),
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &scene.texture_array.data,
        );
        let texture_view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("block sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let texture_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("texture bind group"),
            layout: &texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&texture_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let shader_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("block shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        if let Some(error) = pollster::block_on(shader_scope.pop()) {
            let info = pollster::block_on(shader.get_compilation_info());
            bail!("The block shader failed validation: {error}\n{info:?}");
        }
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("block pipeline layout"),
            bind_group_layouts: &[Some(&camera_layout), Some(&texture_layout)],
            immediate_size: 0,
        });

        let pipeline_opaque = create_pipeline(
            &device,
            &pipeline_layout,
            &shader,
            format,
            wgpu::BlendState::REPLACE,
            true,
            "fs_main",
        );
        let pipeline_cutout = create_pipeline(
            &device,
            &pipeline_layout,
            &shader,
            format,
            wgpu::BlendState::REPLACE,
            true,
            "fs_cutout",
        );
        let pipeline_translucent = create_pipeline(
            &device,
            &pipeline_layout,
            &shader,
            format,
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::SrcAlpha,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
            },
            false,
            "fs_main",
        );

        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("scene vertices"),
            contents: bytemuck::cast_slice(&scene.vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("scene indices"),
            contents: bytemuck::cast_slice(&scene.indices),
            usage: wgpu::BufferUsages::INDEX,
        });

        let mut camera = Camera::new();
        let aspect = config.width as f32 / config.height as f32;
        camera.fit(dimensions[0], dimensions[1], dimensions[2], aspect);

        let mut renderer = Self {
            instance,
            window,
            surface,
            device,
            queue,
            config,
            size,
            depth_view,
            camera,
            camera_buffer,
            camera_bind_group,
            texture_bind_group,
            pipeline_opaque,
            pipeline_cutout,
            pipeline_translucent,
            vertex_buffer,
            index_buffer,
            draws: scene.draws,
            dimensions,
            label,
            faces: scene.faces,
            build_ms: scene.build_ms,
            frames: 0,
            fps_started: Instant::now(),
            last_title: String::new(),
            started,
            first_frame_reported: false,
        };
        renderer.update_title(0.0);
        Ok(renderer)
    }

    fn resize(&mut self, size: winit::dpi::PhysicalSize<u32>) {
        self.size = size;
        self.config.width = size.width.max(1);
        self.config.height = size.height.max(1);
        self.surface.configure(&self.device, &self.config);
        self.depth_view = create_depth_view(&self.device, self.config.width, self.config.height);
    }

    fn update_title(&mut self, fps: f32) {
        let label = if self.label.chars().count() > 64 {
            let shortened: String = self.label.chars().take(61).collect();
            format!("{shortened}...")
        } else {
            self.label.clone()
        };
        let title = if fps > 0.0 {
            format!(
                "ShemBuild Rust | {label} | {}x{}x{} | {} faces | {:.0} ms build | {:.0} FPS",
                self.dimensions[0],
                self.dimensions[1],
                self.dimensions[2],
                self.faces,
                self.build_ms,
                fps
            )
        } else {
            format!(
                "ShemBuild Rust | {label} | {}x{}x{} | {} faces | {:.0} ms build",
                self.dimensions[0],
                self.dimensions[1],
                self.dimensions[2],
                self.faces,
                self.build_ms
            )
        };
        if title != self.last_title {
            self.window.set_title(&title);
            self.last_title = title;
        }
    }

    fn render(&mut self) {
        let surface_texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture) => texture,
            wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Timeout => {
                return;
            }
            wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
                drop(texture);
                self.surface.configure(&self.device, &self.config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                panic!("Unexpected surface validation result");
            }
            wgpu::CurrentSurfaceTexture::Lost => {
                self.surface = self
                    .instance
                    .create_surface(self.window.clone())
                    .expect("cannot recreate surface");
                self.surface.configure(&self.device, &self.config);
                return;
            }
        };

        let view = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let aspect = self.config.width as f32 / self.config.height as f32;
        let uniform = CameraUniform {
            view_proj: self.camera.view_proj(aspect).to_cols_array_2d(),
        };
        self.queue
            .write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&uniform));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene encoder"),
            });
        {
            let color_attachment = Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.06,
                        g: 0.08,
                        b: 0.11,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            });
            let depth_attachment = wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("scene pass"),
                color_attachments: &[color_attachment],
                depth_stencil_attachment: Some(depth_attachment),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.camera_bind_group, &[]);
            pass.set_bind_group(1, &self.texture_bind_group, &[]);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);

            self.draw_pass(&mut pass, AlphaMode::Opaque, &self.pipeline_opaque);
            self.draw_pass(&mut pass, AlphaMode::Cutout, &self.pipeline_cutout);
            self.draw_pass(
                &mut pass,
                AlphaMode::Translucent,
                &self.pipeline_translucent,
            );
        }

        self.queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        self.queue.present(surface_texture);

        if !self.first_frame_reported {
            self.first_frame_reported = true;
            use std::io::Write;
            println!(
                "first_frame_ms={:.1}",
                self.started.elapsed().as_secs_f64() * 1000.0
            );
            let _ = std::io::stdout().flush();
        }

        self.frames += 1;
        let elapsed = self.fps_started.elapsed();
        if elapsed >= Duration::from_millis(500) {
            let fps = self.frames as f32 / elapsed.as_secs_f32();
            self.frames = 0;
            self.fps_started = Instant::now();
            self.update_title(fps);
        }
    }

    fn draw_pass(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        alpha_mode: AlphaMode,
        pipeline: &wgpu::RenderPipeline,
    ) {
        let mut bound = false;
        for batch in &self.draws {
            if batch.alpha_mode != alpha_mode {
                continue;
            }
            if !bound {
                pass.set_pipeline(pipeline);
                bound = true;
            }
            let end = batch.index_start + batch.index_count;
            pass.draw_indexed(batch.index_start..end, 0, 0..1);
        }
    }

    fn fit(&mut self) {
        let aspect = self.config.width as f32 / self.config.height as f32;
        self.camera.fit(
            self.dimensions[0],
            self.dimensions[1],
            self.dimensions[2],
            aspect,
        );
    }
}

fn create_depth_view(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("depth"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

fn create_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
    depth_write: bool,
    fragment_entry: &str,
) -> wgpu::RenderPipeline {
    let attributes = wgpu::vertex_attr_array![
        0 => Float32x3,
        1 => Float32x2,
        2 => Uint32,
        3 => Float32x3,
        4 => Float32,
    ];
    let vertex_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &attributes,
    };
    let targets = [Some(wgpu::ColorTargetState {
        format,
        blend: Some(blend),
        write_mask: wgpu::ColorWrites::ALL,
    })];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("block pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(vertex_layout)],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment_entry),
            compilation_options: Default::default(),
            targets: &targets,
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub struct ViewerApp {
    scene: Option<BuiltScene>,
    dimensions: [usize; 3],
    label: String,
    started: Instant,
    renderer: Option<Renderer>,
    drag_mode: DragMode,
    last_cursor: (f32, f32),
}

impl ViewerApp {
    pub fn new(scene: BuiltScene, dimensions: [usize; 3], label: String, started: Instant) -> Self {
        Self {
            scene: Some(scene),
            dimensions,
            label,
            started,
            renderer: None,
            drag_mode: DragMode::None,
            last_cursor: (0.0, 0.0),
        }
    }

    pub fn run(mut self) -> Result<()> {
        let event_loop = EventLoop::new().context("Cannot create the event loop.")?;
        event_loop.set_control_flow(ControlFlow::Poll);
        event_loop
            .run_app(&mut self)
            .context("The window event loop failed.")?;
        Ok(())
    }
}

impl ApplicationHandler for ViewerApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let window = match event_loop.create_window(
            Window::default_attributes()
                .with_title("ShemBuild Rust spike")
                .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 800.0)),
        ) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                eprintln!("Cannot create the window: {error}");
                event_loop.exit();
                return;
            }
        };
        let Some(scene) = self.scene.take() else {
            eprintln!("Scene is already consumed.");
            event_loop.exit();
            return;
        };
        let display = event_loop.owned_display_handle();
        match pollster::block_on(Renderer::new(
            display,
            window.clone(),
            scene,
            self.dimensions,
            self.label.clone(),
            self.started,
        )) {
            Ok(renderer) => {
                self.renderer = Some(renderer);
                window.request_redraw();
            }
            Err(error) => {
                eprintln!("{error:#}");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => renderer.resize(size),
            WindowEvent::RedrawRequested => {
                renderer.render();
                renderer.window.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.drag_mode = if state == ElementState::Pressed {
                    match button {
                        MouseButton::Left => DragMode::Orbit,
                        MouseButton::Right | MouseButton::Middle => DragMode::Pan,
                        _ => DragMode::None,
                    }
                } else {
                    DragMode::None
                };
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (last_x, last_y) = self.last_cursor;
                let delta_x = position.x as f32 - last_x;
                let delta_y = position.y as f32 - last_y;
                self.last_cursor = (position.x as f32, position.y as f32);
                match self.drag_mode {
                    DragMode::Orbit => renderer.camera.orbit(delta_x, delta_y),
                    DragMode::Pan => renderer.camera.pan(delta_x, delta_y),
                    DragMode::None => {}
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let amount = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(position) => position.y as f32 / 50.0,
                };
                renderer.camera.zoom(amount);
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::Escape) => event_loop.exit(),
                    PhysicalKey::Code(KeyCode::KeyF) => renderer.fit(),
                    PhysicalKey::Code(KeyCode::KeyR) => renderer.fit(),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

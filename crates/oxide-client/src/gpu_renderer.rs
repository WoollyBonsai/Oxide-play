//! GPU-accelerated YUV/NV12->RGB renderer (`wgpu`) with aspect-ratio preserving viewport.

use crate::decoder::{DecodedFrame, DecodedPixels};
use bytemuck::{Pod, Zeroable};
use gpu_video::{
    parameters::VideoDeviceDescriptor, VideoAdapterExt,
};
use std::sync::Arc;
use tracing::{info, warn};
use wgpu::util::DeviceExt;
use wgpu::{
    BindGroup, BindGroupLayout, Buffer, Device, Extent3d, PipelineCompilationOptions, Queue,
    RenderPipeline, Sampler, Surface, SurfaceConfiguration, Texture, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TextureView, TextureViewDescriptor,
};
use winit::window::Window;

const YUV_SHADER_WGSL: &str = r#"
struct Params {
    scale_x: f32,
    scale_y: f32,
    mode: f32,    // 0.0 = I420, 1.0 = NV12
    is_srgb: f32, // 1.0 if render target performs linear->sRGB encode
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var video_sampler: sampler;
@group(0) @binding(2) var tex_y: texture_2d<f32>;
@group(0) @binding(3) var tex_u_or_uv: texture_2d<f32>;
@group(0) @binding(4) var tex_v: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
    );
    var uvs = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    let p = corners[idx];
    var out: VsOut;
    out.pos = vec4<f32>(p.x * params.scale_x, p.y * params.scale_y, 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let y_raw = textureSample(tex_y, video_sampler, in.uv).r;
    var u_raw: f32;
    var v_raw: f32;
    if (params.mode < 0.5) {
        u_raw = textureSample(tex_u_or_uv, video_sampler, in.uv).r;
        v_raw = textureSample(tex_v, video_sampler, in.uv).r;
    } else {
        let uv_rg = textureSample(tex_u_or_uv, video_sampler, in.uv).rg;
        u_raw = uv_rg.r;
        v_raw = uv_rg.g;
    }

    // BT.709 limited-range YUV -> R'G'B' conversion.
    let y = max(y_raw - 16.0 / 255.0, 0.0) * (255.0 / 219.0);
    let u = (u_raw - 128.0 / 255.0) * (255.0 / 224.0);
    let v = (v_raw - 128.0 / 255.0) * (255.0 / 224.0);

    var rgb = vec3<f32>(
        y + 1.5748 * v,
        y - 0.1873 * u - 0.4681 * v,
        y + 1.8556 * u,
    );
    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));

    if (params.is_srgb > 0.5) {
        rgb = pow(rgb, vec3<f32>(2.2));
    }
    return vec4<f32>(rgb, 1.0);
}
"#;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct ShaderParams {
    scale_x: f32,
    scale_y: f32,
    mode: f32,
    is_srgb: f32,
}

pub struct GpuRenderer {
    surface: Surface<'static>,
    device: Device,
    queue: Queue,
    config: SurfaceConfiguration,
    pipeline: RenderPipeline,
    bind_layout: BindGroupLayout,
    sampler: Sampler,
    uniform_buf: Buffer,
    tex_w: u32,
    tex_h: u32,
    y_tex: Texture,
    u_tex: Texture,
    v_tex: Texture,
    uv_tex: Texture,
    y_view: TextureView,
    u_view: TextureView,
    v_view: TextureView,
    uv_view: TextureView,
    cpu_bind_group: Option<BindGroup>,
    cpu_bind_is_nv12: bool,
    has_frame: bool,
    gpu_video_h264: bool,
}

impl GpuRenderer {
    pub fn new(window: Arc<Window>, initial_w: u32, initial_h: u32) -> anyhow::Result<Self> {
        let size = window.inner_size();
        let win_w = size.width.max(1);
        let win_h = size.height.max(1);

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(
            Box::new(window.clone()),
        ));
        let surface = instance.create_surface(window)?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))?;

        let adapter_info = adapter.get_info();
        let gpu_video_h264 = adapter
            .video_adapter_info()
            .is_some_and(|info| info.decode_capabilities.h264.is_some());
        info!(
            adapter = %adapter_info.name,
            backend = ?adapter_info.backend,
            gpu_video_h264,
            "initialized wgpu GPU adapter"
        );

        let (device, queue) = if gpu_video_h264 {
            match adapter.request_device_with_video_support(&VideoDeviceDescriptor::default()) {
                Ok(pair) => pair,
                Err(err) => {
                    warn!(error = %err, "request_device_with_video_support failed; using standard wgpu device");
                    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?
                }
            }
        } else {
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?
        };

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);

        let present_mode = [
            wgpu::PresentMode::Mailbox,
            wgpu::PresentMode::Immediate,
            wgpu::PresentMode::AutoNoVsync,
            wgpu::PresentMode::Fifo,
        ]
        .into_iter()
        .find(|m| caps.present_modes.contains(m))
        .unwrap_or(wgpu::PresentMode::Fifo);

        let alpha_mode = caps.alpha_modes[0];
        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: win_w,
            height: win_h,
            present_mode,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("oxide-yuv-shader"),
            source: wgpu::ShaderSource::Wgsl(YUV_SHADER_WGSL.into()),
        });

        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("oxide-yuv-bind-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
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
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("oxide-yuv-pipeline-layout"),
            bind_group_layouts: &[Some(&bind_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("oxide-yuv-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("oxide-yuv-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let init_params = ShaderParams {
            scale_x: 1.0,
            scale_y: 1.0,
            mode: 0.0,
            is_srgb: if format.is_srgb() { 1.0 } else { 0.0 },
        };
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("oxide-yuv-params"),
            contents: bytemuck::bytes_of(&init_params),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let tex_w = initial_w.max(2);
        let tex_h = initial_h.max(2);
        let (y_tex, u_tex, v_tex, uv_tex, y_view, u_view, v_view, uv_view) =
            create_yuv_textures(&device, tex_w, tex_h);

        Ok(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_layout,
            sampler,
            uniform_buf,
            tex_w,
            tex_h,
            y_tex,
            u_tex,
            v_tex,
            uv_tex,
            y_view,
            u_view,
            v_view,
            uv_view,
            cpu_bind_group: None,
            cpu_bind_is_nv12: false,
            has_frame: false,
            gpu_video_h264,
        })
    }

    pub fn video_context(&self) -> Option<(Device, Queue)> {
        if self.gpu_video_h264 {
            Some((self.device.clone(), self.queue.clone()))
        } else {
            None
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self.config.width != width || self.config.height != height {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn ensure_cpu_textures(&mut self, w: u32, h: u32) {
        let w = w.max(2);
        let h = h.max(2);
        if self.tex_w != w || self.tex_h != h {
            let (y_tex, u_tex, v_tex, uv_tex, y_view, u_view, v_view, uv_view) =
                create_yuv_textures(&self.device, w, h);
            self.tex_w = w;
            self.tex_h = h;
            self.y_tex = y_tex;
            self.u_tex = u_tex;
            self.v_tex = v_tex;
            self.uv_tex = uv_tex;
            self.y_view = y_view;
            self.u_view = u_view;
            self.v_view = v_view;
            self.uv_view = uv_view;
            self.cpu_bind_group = None;
        }
    }

    fn cpu_bind_group(&mut self, is_nv12: bool) -> &BindGroup {
        if self.cpu_bind_group.is_none() || self.cpu_bind_is_nv12 != is_nv12 {
            let second_view = if is_nv12 { &self.uv_view } else { &self.u_view };
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("oxide-cpu-yuv-bg"),
                layout: &self.bind_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&self.y_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(second_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&self.v_view),
                    },
                ],
            });
            self.cpu_bind_group = Some(bg);
            self.cpu_bind_is_nv12 = is_nv12;
        }
        self.cpu_bind_group.as_ref().unwrap()
    }

    pub fn render(&mut self, frame: Option<&DecodedFrame>) {
        let mut temp_gpu_bg: Option<BindGroup> = None;

        if let Some(frame) = frame {
            let w = frame.width as u32;
            let h = frame.height as u32;
            let (sx, sy) = compute_aspect_scale(
                self.config.width,
                self.config.height,
                w,
                h,
            );
            let is_srgb = if self.config.format.is_srgb() { 1.0 } else { 0.0 };

            match &frame.pixels {
                DecodedPixels::I420 {
                    y,
                    u,
                    v,
                    y_stride,
                    uv_stride,
                } => {
                    self.ensure_cpu_textures(w, h);
                    upload_plane(&self.queue, &self.y_tex, y, w, h, *y_stride as u32, 1);
                    let cw = w.div_ceil(2);
                    let ch = h.div_ceil(2);
                    upload_plane(&self.queue, &self.u_tex, u, cw, ch, *uv_stride as u32, 1);
                    upload_plane(&self.queue, &self.v_tex, v, cw, ch, *uv_stride as u32, 1);
                    let params = ShaderParams {
                        scale_x: sx,
                        scale_y: sy,
                        mode: 0.0,
                        is_srgb,
                    };
                    self.queue
                        .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&params));
                    let _ = self.cpu_bind_group(false);
                    self.has_frame = true;
                }
                DecodedPixels::Nv12 {
                    y,
                    uv,
                    y_stride,
                    uv_stride,
                } => {
                    self.ensure_cpu_textures(w, h);
                    upload_plane(&self.queue, &self.y_tex, y, w, h, *y_stride as u32, 1);
                    let cw = w.div_ceil(2);
                    let ch = h.div_ceil(2);
                    upload_plane(&self.queue, &self.uv_tex, uv, cw, ch, *uv_stride as u32, 2);
                    let params = ShaderParams {
                        scale_x: sx,
                        scale_y: sy,
                        mode: 1.0,
                        is_srgb,
                    };
                    self.queue
                        .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&params));
                    let _ = self.cpu_bind_group(true);
                    self.has_frame = true;
                }
                DecodedPixels::GpuNv12(video_tex) => {
                    let y_view = video_tex.y_plane().create_view(None);
                    let uv_view = video_tex.uv_plane().create_view(None);
                    let params = ShaderParams {
                        scale_x: sx,
                        scale_y: sy,
                        mode: 1.0,
                        is_srgb,
                    };
                    self.queue
                        .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&params));
                    let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("oxide-gpu-nv12-bg"),
                        layout: &self.bind_layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: self.uniform_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Sampler(&self.sampler),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::TextureView(&y_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: wgpu::BindingResource::TextureView(&uv_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: wgpu::BindingResource::TextureView(&self.v_view),
                            },
                        ],
                    });
                    temp_gpu_bg = Some(bg);
                    self.has_frame = true;
                }
            }
        }

        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = output.texture.create_view(&TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("oxide-render-encoder"),
            });

        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("oxide-yuv-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.03,
                            g: 0.03,
                            b: 0.04,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });

            if let Some(bg) = temp_gpu_bg.as_ref().or(self.cpu_bind_group.as_ref()) {
                if self.has_frame {
                    rpass.set_pipeline(&self.pipeline);
                    rpass.set_bind_group(0, bg, &[]);
                    rpass.draw(0..4, 0..1);
                }
            }
        }

        self.queue.submit(Some(encoder.finish()));
        self.queue.present(output);
    }
}

fn create_yuv_textures(
    device: &Device,
    w: u32,
    h: u32,
) -> (
    Texture,
    Texture,
    Texture,
    Texture,
    TextureView,
    TextureView,
    TextureView,
    TextureView,
) {
    let cw = w.div_ceil(2).max(1);
    let ch = h.div_ceil(2).max(1);
    let make_tex = |label: &str, width: u32, height: u32, format: TextureFormat| {
        device.create_texture(&TextureDescriptor {
            label: Some(label),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };

    let y_tex = make_tex("oxide-y", w, h, TextureFormat::R8Unorm);
    let u_tex = make_tex("oxide-u", cw, ch, TextureFormat::R8Unorm);
    let v_tex = make_tex("oxide-v", cw, ch, TextureFormat::R8Unorm);
    let uv_tex = make_tex("oxide-uv", cw, ch, TextureFormat::Rg8Unorm);

    let y_view = y_tex.create_view(&TextureViewDescriptor::default());
    let u_view = u_tex.create_view(&TextureViewDescriptor::default());
    let v_view = v_tex.create_view(&TextureViewDescriptor::default());
    let uv_view = uv_tex.create_view(&TextureViewDescriptor::default());
    (y_tex, u_tex, v_tex, uv_tex, y_view, u_view, v_view, uv_view)
}

fn upload_plane(
    queue: &Queue,
    tex: &Texture,
    data: &[u8],
    width: u32,
    height: u32,
    stride_bytes: u32,
    bytes_per_pixel: u32,
) {
    let row_bytes = width * bytes_per_pixel;
    let stride = stride_bytes.max(row_bytes);
    let needed = stride as usize * height as usize;
    if data.len() < needed {
        return;
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &data[..needed],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(stride),
            rows_per_image: Some(height),
        },
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

/// Compute aspect-ratio preserving NDC quad scale `(scale_x, scale_y)` inside the window.
pub fn compute_aspect_scale(win_w: u32, win_h: u32, stream_w: u32, stream_h: u32) -> (f32, f32) {
    if win_w == 0 || win_h == 0 || stream_w == 0 || stream_h == 0 {
        return (1.0, 1.0);
    }
    let win_ar = win_w as f64 / win_h as f64;
    let stream_ar = stream_w as f64 / stream_h as f64;
    if (win_ar - stream_ar).abs() < 1e-4 {
        (1.0, 1.0)
    } else if win_ar > stream_ar {
        ((stream_ar / win_ar) as f32, 1.0)
    } else {
        (1.0, (win_ar / stream_ar) as f32)
    }
}

/// Map window pixel `(x, y)` into `[0..65535]` stream coordinates accounting for letterboxing.
pub fn map_cursor_to_norm(
    x: f64,
    y: f64,
    win_w: u32,
    win_h: u32,
    stream_w: u32,
    stream_h: u32,
) -> (u16, u16) {
    if win_w == 0 || win_h == 0 {
        return (0, 0);
    }
    let (sx, sy) = compute_aspect_scale(win_w, win_h, stream_w, stream_h);
    let content_w = win_w as f64 * sx as f64;
    let content_h = win_h as f64 * sy as f64;
    let off_x = (win_w as f64 - content_w) * 0.5;
    let off_y = (win_h as f64 - content_h) * 0.5;
    let u = ((x - off_x) / content_w.max(1.0)).clamp(0.0, 1.0);
    let v = ((y - off_y) / content_h.max(1.0)).clamp(0.0, 1.0);
    ((u * 65535.0).round() as u16, (v * 65535.0).round() as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_cursor_mapping_hits_stream_edges() {
        // 16:9 stream (1920x1080) inside a 16:10 window (1920x1200) -> 60px top/bottom bars.
        let (x, y_top) = map_cursor_to_norm(960.0, 60.0, 1920, 1200, 1920, 1080);
        assert!((x as i32 - 32768).abs() <= 1);
        assert_eq!(y_top, 0);

        let (_, y_bot) = map_cursor_to_norm(960.0, 1140.0, 1920, 1200, 1920, 1080);
        assert_eq!(y_bot, 65535);
    }
}

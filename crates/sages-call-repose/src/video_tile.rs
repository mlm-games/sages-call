//! One video tile, drawn as raw wgpu inside a Repose layout rect.
//!
//! Repose's documented seam for this is `repose_render_wgpu::Callback`: a
//! `WgpuCallback` trait object placed by `repose_canvas::Embedded`. So there is no
//! new view type to add to Repose and no renderer to fork — the tile is a leaf
//! view with a payload, exactly like the showcase's rotating triangle.
//!
//! Three things this has to get right, and all three are invisible until they
//! are not:
//!
//! * **Upload only when the frame changed.** `FrameSlot` reports a generation;
//!   re-uploading 640x360 of YUV 30 times a second for a static tile is the
//!   single biggest waste available in a call UI.
//! * **Report the tile's size to the engine.** The callback's `info.viewport` is
//!   the painted rect in physical pixels, which is exactly the constraint the
//!   engine wants for simulcast layer selection and for pausing off-screen
//!   streams.
//! * **Survive a frame that changes size.** Resolution changes mid-call are
//!   routine — a simulcast switch, a device rotation — so the textures are
//!   recreated on a dimension change rather than assumed stable.

use std::sync::{Arc, Mutex};

use repose_core::{Color, PaintCallbackInfo, Rect};
use repose_render_wgpu::{
    Callback, CallbackRenderPass, CallbackResources, ScreenDescriptor, WgpuCallback,
};
use sages_call::frame::{FrameSlot, PixelFormat, Rotation, VideoFrame};

/// I420 -> RGB. Limited-range BT.709; see the shader for why that is a choice.
const SHADER: &str = include_str!("shaders/i420_to_rgb.wgsl");

/// The tile's GPU state. Recreated when the frame resolution changes.
struct Planes {
    y: wgpu::Texture,
    u: wgpu::Texture,
    v: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    uniform: wgpu::Buffer,
}

/// The payload for one tile. `Send + Sync` because `WgpuCallback` requires it,
/// which is why the shared state is behind a `Mutex` — the same pattern the
/// sibling GPU viewports use.
pub struct VideoTileCallback {
    slot: FrameSlot,
    shared: Arc<Mutex<Shared>>,
    /// Stable identity, so Repose reuses the resource scope across frames. A
    /// fresh payload every frame would discard it and re-create the pipelines.
    resource_key: String,
    report: Option<Report>,
}

/// How a tile tells the media engine how big it is being drawn.
///
/// `paint` is the only place that has both the layout result and the DPI scale:
/// `on_size_changed` reports dp, and the engine wants physical pixels. So the
/// hint is sent from here rather than from the layout callback, which would have
/// to guess the scale.
#[derive(Clone)]
pub struct Report {
    handle: sages_call::CallHandle,
    tile: sages_call::TileId,
    low_bandwidth: bool,
    /// The last hint sent, so a tile that has not been resized does not spam the
    /// channel once per frame.
    last: Arc<Mutex<Option<sages_call::RenderHint>>>,
}

impl Report {
    pub fn new(
        handle: sages_call::CallHandle,
        tile: sages_call::TileId,
        low_bandwidth: bool,
    ) -> Self {
        Self {
            handle,
            tile,
            low_bandwidth,
            last: Arc::new(Mutex::new(None)),
        }
    }

    fn send(&self, info: &PaintCallbackInfo) {
        let hint = render_hint(info.viewport, self.low_bandwidth);
        let mut last = self.last.lock().expect("render hint");
        if last.as_ref() == Some(&hint) {
            return;
        }
        *last = Some(hint);
        self.handle.set_render_hint(self.tile.clone(), hint);
    }
}

#[derive(Default)]
struct Shared {
    planes: Option<Planes>,
    pipeline: Option<wgpu::RenderPipeline>,
    pipeline_target: Option<(wgpu::TextureFormat, u32)>,
    layout: Option<wgpu::BindGroupLayout>,
    sampler: Option<wgpu::Sampler>,
    last_generation: u64,
    uploaded_size: (u32, u32),
    last_rotation: Rotation,
}

impl VideoTileCallback {
    pub fn new(slot: FrameSlot, member_id: &str, report: Option<Report>) -> Self {
        Self {
            slot,
            shared: Arc::new(Mutex::new(Shared::default())),
            resource_key: format!("sages-call.tile.{member_id}"),
            report,
        }
    }
}

impl WgpuCallback for VideoTileCallback {
    fn resource_key(&self) -> Option<&str> {
        // Without this, Repose keys the resource scope by payload identity and a
        // new `Callback` each frame means new pipelines each frame.
        Some(&self.resource_key)
    }

    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _encoder: &mut wgpu::CommandEncoder,
        screen: &ScreenDescriptor,
        _resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let mut shared = self.shared.lock().expect("tile");
        if shared.layout.is_none() {
            shared.layout = Some(device.create_bind_group_layout(
                &wgpu::BindGroupLayoutDescriptor {
                    label: Some("sages-call.tile.layout"),
                    entries: &[
                        binding(
                            0,
                            wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                        ),
                        binding(
                            1,
                            wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                        ),
                        binding(
                            2,
                            wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                        ),
                        wgpu::BindGroupLayoutEntry {
                            binding: 3,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 4,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        },
                    ],
                },
            ));
        }
        if shared.sampler.is_none() {
            shared.sampler = Some(device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("sages-call.tile.sampler"),
                // Linear, because a video tile is almost always displayed at a
                // different size than it was captured, and nearest-neighbour on a
                // downscaled 720p tile looks like a mosaic.
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            }));
        }
        let target = (screen.target_format, screen.sample_count);
        if shared.pipeline.is_none() || shared.pipeline_target != Some(target) {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("sages-call.tile.shader"),
                source: wgpu::ShaderSource::Wgsl(SHADER.into()),
            });
            shared.pipeline = Some(device.create_render_pipeline(
                &wgpu::RenderPipelineDescriptor {
                    label: Some("sages-call.tile.pipeline"),
                    layout: Some(
                        &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                            label: Some("sages-call.tile.pipeline-layout"),
                            bind_group_layouts: &[Some(
                                shared.layout.as_ref().expect("created above"),
                            )],
                            immediate_size: 0,
                        }),
                    ),
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some("vs_main"),
                        compilation_options: Default::default(),
                        buffers: &[],
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &module,
                        entry_point: Some("fs_main"),
                        compilation_options: Default::default(),
                        // The target format and sample count come from the screen, not
                        // from us: Repose may render into an MSAA target.
                        targets: &[Some(screen.target_format.into())],
                    }),
                    primitive: wgpu::PrimitiveState::default(),
                    // Repose's callback pass uses Depth24PlusStencil8. The pipeline
                    // must declare a compatible attachment even though the video
                    // quad neither writes depth nor tests stencil.
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: wgpu::TextureFormat::Depth24PlusStencil8,
                        depth_write_enabled: Some(false),
                        depth_compare: Some(wgpu::CompareFunction::Always),
                        stencil: wgpu::StencilState {
                            front: wgpu::StencilFaceState {
                                compare: wgpu::CompareFunction::Always,
                                fail_op: wgpu::StencilOperation::Keep,
                                depth_fail_op: wgpu::StencilOperation::Keep,
                                pass_op: wgpu::StencilOperation::Keep,
                            },
                            back: wgpu::StencilFaceState {
                                compare: wgpu::CompareFunction::Always,
                                fail_op: wgpu::StencilOperation::Keep,
                                depth_fail_op: wgpu::StencilOperation::Keep,
                                pass_op: wgpu::StencilOperation::Keep,
                            },
                            read_mask: 0,
                            write_mask: 0,
                        },
                        bias: wgpu::DepthBiasState::default(),
                    }),
                    multisample: wgpu::MultisampleState {
                        count: screen.sample_count,
                        mask: !0,
                        alpha_to_coverage_enabled: false,
                    },
                    multiview_mask: None,
                    cache: None,
                },
            ));
            shared.pipeline_target = Some(target);
        }

        // Upload only on a new generation, and only when the resolution changed.
        let Some((frame, generation)) = self.slot.latest() else {
            return Vec::new();
        };
        if generation == shared.last_generation {
            return Vec::new();
        }
        if frame.validate().is_err() {
            // A malformed frame is dropped rather than uploaded: a bad stride
            // writes out of bounds, and wgpu will not tell us that is what
            // happened.
            tracing::warn!("dropping a malformed frame for {}", self.resource_key);
            shared.last_generation = generation;
            return Vec::new();
        }
        if frame.format != PixelFormat::I420 {
            tracing::warn!(
                "unsupported pixel format {:?} for {}",
                frame.format,
                self.resource_key
            );
            shared.last_generation = generation;
            return Vec::new();
        }

        if shared.planes.is_none() || shared.uploaded_size != (frame.width, frame.height) {
            shared.planes = Some(create_planes(
                device,
                &frame,
                shared.layout.as_ref().expect("created above"),
                shared.sampler.as_ref().expect("created above"),
            ));
            shared.uploaded_size = (frame.width, frame.height);
        }
        upload_planes(queue, shared.planes.as_ref().expect("just created"), &frame);
        shared.last_rotation = frame.rotation;
        shared.last_generation = generation;

        let planes = shared.planes.as_ref().expect("just created");
        queue.write_buffer(
            &planes.uniform,
            0,
            bytemuck::cast_slice(&[f32::from(frame.rotation.degrees()), 0.0, 0.0, 0.0]),
        );
        Vec::new()
    }

    fn paint(
        &self,
        info: PaintCallbackInfo,
        render_pass: &mut CallbackRenderPass<'_, '_>,
        _resources: &CallbackResources,
    ) {
        if let Some(report) = self.report.as_ref() {
            report.send(&info);
        }
        let shared = self.shared.lock().expect("tile");
        let (Some(pipeline), Some(planes)) = (shared.pipeline.as_ref(), shared.planes.as_ref())
        else {
            // Nothing to draw yet. Returning leaves the tile's background visible,
            // which is what an avatar placeholder should look like.
            return;
        };
        let (width, height) = shared.uploaded_size;
        let (width, height) = if shared.last_rotation.is_transposed() {
            (height, width)
        } else {
            (width, height)
        };
        let video = Rect {
            x: 0.0,
            y: 0.0,
            w: width as f32,
            h: height as f32,
        };
        let fitted = fit_rect(video, info.viewport, false);
        let [screen_w, screen_h] = info.screen_size_px;
        if fitted.x < 0.0
            || fitted.y < 0.0
            || fitted.x + fitted.w > screen_w as f32
            || fitted.y + fitted.h > screen_h as f32
            || fitted.w <= 0.0
            || fitted.h <= 0.0
        {
            return;
        }
        render_pass.set_viewport(fitted.x, fitted.y, fitted.w, fitted.h, 0.0, 1.0);
        render_pass.set_pipeline(pipeline);
        render_pass.set_bind_group(0, &planes.bind_group, &[]);
        render_pass.draw(0..3, 0..1);
    }
}

fn binding(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty,
        count: None,
    }
}

fn create_planes(
    device: &wgpu::Device,
    frame: &VideoFrame,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
) -> Planes {
    let cw = PixelFormat::chroma_width(frame.width).max(1);
    let ch = PixelFormat::chroma_height(frame.height).max(1);
    let make = |label: &str, width: u32, height: u32| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let y = make("sages-call.tile.y", frame.width, frame.height);
    let u = make("sages-call.tile.u", cw, ch);
    let v = make("sages-call.tile.v", cw, ch);
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sages-call.tile.uniform"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let view = |texture: &wgpu::Texture| texture.create_view(&Default::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sages-call.tile.bind-group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view(&y)),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&view(&u)),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&view(&v)),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform,
                    offset: 0,
                    size: std::num::NonZero::new(16),
                }),
            },
        ],
    });
    Planes {
        y,
        u,
        v,
        bind_group,
        uniform,
    }
}

fn upload_planes(queue: &wgpu::Queue, planes: &Planes, frame: &VideoFrame) {
    let chroma_w = PixelFormat::chroma_width(frame.width);
    let chroma_h = PixelFormat::chroma_height(frame.height);
    // Plane order is fixed: I420 is `[Y, U, V]`.
    let targets = [
        (&planes.y, &frame.planes[0], frame.width, frame.height),
        (&planes.u, &frame.planes[1], chroma_w, chroma_h),
        (&planes.v, &frame.planes[2], chroma_w, chroma_h),
    ];
    for (texture, plane, width, height) in targets {
        // `bytes_per_row` is the plane's stride, not the width: a decoder that pads
        // its rows must have that padding honoured or every row after the first
        // samples the wrong pixels.
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &plane.data[..],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(plane.stride),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
}

/// The rect a tile's video occupies inside its layout, aspect-fitted.
///
/// `fill` false is "contain": the whole frame is visible, with bars on the short
/// axis. That is right for a camera, where cropping the top of somebody's head off
/// is worse than a border.
///
/// `fill` true is "cover": the tile is filled, and the overflow is clipped.
/// That is right for a screen share, which is already the shape it is being shown
/// at and where bars waste most of the tile.
pub fn fit_rect(video: Rect, tile: Rect, fill: bool) -> Rect {
    if video.w <= 0.0 || video.h <= 0.0 || tile.w <= 0.0 || tile.h <= 0.0 {
        return tile;
    }
    let scale_x = tile.w / video.w;
    let scale_y = tile.h / video.h;
    let scale = if fill {
        scale_x.max(scale_y)
    } else {
        scale_x.min(scale_y)
    };
    let width = video.w * scale;
    let height = video.h * scale;
    Rect {
        // Centre on both axes, so a "cover" overflows equally on both sides and
        // clips symmetrically rather than lopping off the top of the image.
        x: tile.x + (tile.w - width) / 2.0,
        y: tile.y + (tile.h - height) / 2.0,
        w: width,
        h: height,
    }
}

/// Build the Repose payload for one tile.
pub fn payload(
    slot: FrameSlot,
    member_id: &str,
    report: Report,
) -> repose_core::PaintCallbackPayload {
    Callback::new(VideoTileCallback::new(slot, member_id, Some(report)))
}

pub(crate) fn preview_payload(slot: FrameSlot, label: &str) -> repose_core::PaintCallbackPayload {
    Callback::new(VideoTileCallback::new(slot, label, None))
}

/// A standalone video view for a local capture slot, with no render-hint report.
pub fn preview_tile(
    slot: FrameSlot,
    label: &str,
    width: repose_core::Dp,
    height: repose_core::Dp,
) -> repose_core::View {
    use repose_core::Modifier;
    use repose_ui::Embedded;
    Embedded(
        Modifier::new()
            .required_size(width, height)
            .background(Color::from_rgb(0x1D, 0x1F, 0x24))
            .clip_rounded(repose_core::Dp(12.0)),
        preview_payload(slot, label),
    )
}

/// Where a member's video is going, as the media engine wants it: physical pixels,
/// never dp.
pub fn render_hint(viewport: Rect, low_bandwidth: bool) -> sages_call::RenderHint {
    if viewport.w <= 0.0 || viewport.h <= 0.0 {
        // A tile that has not been measured yet. Ask for nothing rather than a
        // zero-sized layer.
        return sages_call::RenderHint::HIDDEN;
    }
    sages_call::RenderHint {
        visible: true,
        width_px: viewport.w as u32,
        height_px: viewport.h as u32,
        low_bandwidth,
    }
}

/// A tile's background, so a tile with no video is visibly a placeholder.
pub fn placeholder_colour(seed: &str) -> Color {
    let mut hash: u32 = 2166136261;
    for byte in seed.as_bytes() {
        hash ^= *byte as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let hue = (hash % 360) as f32;
    Color::from_rgb(
        (40.0 + 20.0 * (hue / 360.0)) as u8,
        (44.0 + 16.0 * ((hue + 120.0) % 360.0 / 360.0)) as u8,
        (52.0 + 24.0 * ((hue + 240.0) % 360.0 / 360.0)) as u8,
    )
}

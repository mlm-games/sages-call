// I420 to RGB, on the GPU.
//
// Never convert YUV on the CPU: this runs once per visible tile per frame, and a
// 640x360 conversion is ~350k multiply-adds per tile, per frame, on the thread
// that also has to lay out the rest of the screen. The planes go up as R8Unorm
// and are converted by three texture samples.
//
// The colour transform is **limited range BT.709**, stated explicitly because it
// is a choice and not a fact: the range and matrix of a MatrixRTC stream come
// from the sender's capture path and are not negotiated. Callers that need
// something else change the coefficients here, in one place, rather than per
// tile.
//
//   Y = 16..235 (limited), U/V = 16..240
//   R = 1.1644 Y + 1.7927 V
//   G = 1.1644 Y - 0.2132 U - 0.5329 V
//   B = 1.1644 Y + 2.1124 U

struct Params {
    // 1.0 for 0 and 180 degrees, 0.0 for 90 and 270. Swapping the uv axes is
    // cheaper than a rotation matrix and exact at every angle in this set.
    transpose: f32,
    // 0.0 while no frame has arrived. A tile with no frame draws the placeholder
    // rather than sampling textures left over from the last call.
    has_frame: f32,
    placeholder: vec2<f32>,
};

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    // A fullscreen triangle: no vertex buffer, one primitive, and no diagonal seam
    // where two triangles meet.
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    var out: VsOut;
    let p = positions[index];
    out.position = vec4<f32>(p, 0.0, 1.0);
    // The framebuffer's origin is top-left, uv's is bottom-left. Getting this
    // wrong flips the image vertically, which is what an upside-down camera looks
    // like.
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

@group(0) @binding(0) var tex_y: texture_2d<f32>;
@group(0) @binding(1) var tex_u: texture_2d<f32>;
@group(0) @binding(2) var tex_v: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;
@group(0) @binding(4) var<uniform> params: Params;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if params.has_frame < 0.5 {
        return vec4<f32>(params.placeholder, 0.0, 1.0);
    }

    var uv = in.uv;
    if params.transpose > 0.5 {
        // Rotate 90 degrees about the centre. The frame is stored portrait while
        // the sender meant landscape, and a shader that ignores this shows
        // side-lying video.
        uv = vec2<f32>(1.0 - uv.y, uv.x);
    }

    // Limited range: bring the 16..235 window down to 0..1 first, or the image
    // arrives washed out with crushed blacks.
    let Y_SCALE: f32 = 255.0 / 219.0;
    let C_SCALE: f32 = 255.0 / 224.0;
    let C_OFFSET: f32 = 128.0 / 255.0;

    let y = (textureSampleLevel(tex_y, samp, uv, 0.0).r - 16.0 / 255.0) * Y_SCALE;
    let u = (textureSampleLevel(tex_u, samp, uv, 0.0).r - C_OFFSET) * C_SCALE;
    let v = (textureSampleLevel(tex_v, samp, uv, 0.0).r - C_OFFSET) * C_SCALE;

    let rgb = vec3<f32>(
        1.1644 * y + 1.7927 * v,
        1.1644 * y - 0.2132 * u - 0.5329 * v,
        1.1644 * y + 2.1124 * u,
    );

    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

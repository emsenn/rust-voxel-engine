// Shading for chunks, entities and the block outline.
//
// Lighting is done directly on display-space colours, which is cheap and
// gives the flat, saturated look that suits blocks. `globals.fog.z` is the
// exponent that undoes the conversion an sRGB surface would apply on output.

struct Globals {
    view_proj: mat4x4<f32>,
    camera: vec4<f32>,
    fog_color: vec4<f32>,
    // x: distance where fog starts, y: where it is total, z: output gamma,
    // w: daylight
    fog: vec4<f32>,
    // direction towards the sun
    sun: vec4<f32>,
};

@group(0) @binding(0) var<uniform> globals: Globals;

// Where a chunk (or the outline) sits in the world.
struct Placement {
    origin: vec4<f32>,
};

@group(1) @binding(0) var<uniform> placement: Placement;

struct Surface {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec3<f32>,
    @location(1) world: vec3<f32>,
    @location(2) normal: vec3<f32>,
    // x: openness from ambient occlusion, 0..1; y: 1 for glowing surfaces
    @location(3) light: vec2<f32>,
};

fn face_normal(index: u32) -> vec3<f32> {
    var normals = array<vec3<f32>, 6>(
        vec3<f32>(1.0, 0.0, 0.0),
        vec3<f32>(-1.0, 0.0, 0.0),
        vec3<f32>(0.0, 1.0, 0.0),
        vec3<f32>(0.0, -1.0, 0.0),
        vec3<f32>(0.0, 0.0, 1.0),
        vec3<f32>(0.0, 0.0, -1.0),
    );
    return normals[min(index, 5u)];
}

// See `rve_voxel::mesh` for the vertex layout.
@vertex
fn chunk_vertex(@location(0) packed: vec4<u32>, @location(1) color: vec4<f32>) -> Surface {
    let world = placement.origin.xyz + vec3<f32>(packed.xyz);
    var out: Surface;
    out.clip = globals.view_proj * vec4<f32>(world, 1.0);
    out.color = color.rgb;
    out.world = world;
    out.normal = face_normal(packed.w & 7u);
    out.light = vec2<f32>(f32((packed.w >> 3u) & 3u) / 3.0, f32((packed.w >> 5u) & 1u));
    return out;
}

@vertex
fn entity_vertex(
    @location(0) corner: vec3<f32>,
    @location(1) normal: vec3<f32>,
    // xyz: centre, w: edge length
    @location(2) body: vec4<f32>,
    // a: 1 for glowing entities
    @location(3) color: vec4<f32>,
) -> Surface {
    let world = body.xyz + corner * body.w;
    var out: Surface;
    out.clip = globals.view_proj * vec4<f32>(world, 1.0);
    out.color = color.rgb;
    out.world = world;
    out.normal = normal;
    out.light = vec2<f32>(1.0, color.a);
    return out;
}

@fragment
fn surface_fragment(in: Surface) -> @location(0) vec4<f32> {
    let sun = max(dot(in.normal, globals.sun.xyz), 0.0);
    let sky = 0.5 + 0.5 * in.normal.y;
    var light = 0.36 + 0.22 * sky + 0.5 * sun;
    light *= mix(0.42, 1.0, in.light.x);
    // Night: globals.fog.w is the daylight, from 0 to 1.
    light *= mix(0.22, 1.0, globals.fog.w);

    // A little per-block variation hides the flatness of merged faces.
    let cell = floor(in.world - in.normal * 0.5);
    let grain = fract(sin(dot(cell, vec3<f32>(12.9898, 78.233, 37.719))) * 43758.5453);
    light *= 0.95 + 0.1 * grain;

    var rgb = in.color * mix(light, 1.12, in.light.y);
    // Glowing things stay visible through fog for longer.
    let haze = smoothstep(globals.fog.x, globals.fog.y, distance(in.world, globals.camera.xyz));
    rgb = mix(rgb, globals.fog_color.rgb, haze * mix(1.0, 0.5, in.light.y));
    return vec4<f32>(pow(rgb, vec3<f32>(globals.fog.z)), 1.0);
}

@vertex
fn outline_vertex(@location(0) corner: vec3<f32>) -> @builtin(position) vec4<f32> {
    // Slightly larger than the block, so the lines do not fight its faces.
    let world = placement.origin.xyz + 0.5 + (corner - 0.5) * 1.006;
    return globals.view_proj * vec4<f32>(world, 1.0);
}

@fragment
fn outline_fragment() -> @location(0) vec4<f32> {
    return vec4<f32>(0.02, 0.02, 0.02, 1.0);
}

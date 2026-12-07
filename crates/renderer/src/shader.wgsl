// STANBEYOND Spark — renderer shader (v0.1).
//
// One vertex/fragment shader serves 2D quads, imported 3D meshes and
// cube placeholders. Automatic lighting: the fragment shader
// evaluates every scene light (up to 8) against the fragment's
// material — the (light type x material kind) dispatch from
// lighting.rs selects the branch per fragment.
//
// Light kinds: 0 = directional, 1 = point, 2 = spot, 3 = ambient,
// 4 = hemisphere. Material kinds: 0 = PBR, 1 = Unlit, 2 = Emissive.
//
// PBR here is Cook-Torrance: GGX normal distribution + Schlick
// Fresnel + Smith (Schlick-GGX) geometry, with an
// energy-conserving Lambert diffuse term scaled by
// `(1 - metallic) * (1 - F)`. The scalar reference functions in
// lighting.rs pin the same math.
// Shadows (tier 1, real): a directional light with `shadows` on gets
// a shadow map rendered from the light (see lighting.rs); the
// fragment shader compares the fragment's light-space depth against
// it. A point or spot light with `shadows` on (the first such light
// in the scene) gets a cube shadow map: the fragment shader
// compares the fragment's face-forward perspective depth against
// the cube depth. The omni caster is identified by matching the
// light's position against `shadow_uniforms.omni_position`, so
// other shadowed point/spot lights are not wrongly shadowed by
// a map that is not theirs.

struct LightData {
    kind: u32,
    intensity: f32,
    colour: vec3<f32>,
    position: vec3<f32>,
    direction: vec3<f32>,
    range: f32,
    angle_cos: f32,
    shadows: u32,
}

struct Uniforms {
    view_proj: mat4x4<f32>,
    camera_pos: vec3<f32>,
    light_count: u32,
    lights: array<LightData, 8>,
}
@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

// Tier-1 shadow maps. binding 1 is the light-space
// view-projection + active flag + the omni (point/spot cube)
// caster's position, range and active flag; binding 2 the
// directional depth texture, binding 3 a comparison sampler,
// binding 4 the omni cube depth texture, binding 5 its
// comparison sampler. Must match lighting::ShadowUniforms.
struct ShadowUniforms {
    view_proj: mat4x4<f32>,
    shadow_active: u32,
    omni_position: vec3<f32>,
    omni_range: f32,
    omni_active: u32,
}
@group(0) @binding(1)
var<uniform> shadow_uniforms: ShadowUniforms;

// Frame-generation uniforms (binding 6): the previous frame's
// (jittered) view-projection, the render resolution, the explicit
// exposure uniform, and this frame's jitter. Must match
// frame_gen::FrameGenUniforms field for field (96 bytes).
struct FrameGenUniforms {
    prev_view_proj: mat4x4<f32>,
    resolution: vec2<f32>,
    exposure: f32,
    _pad0: f32,
    jitter: vec2<f32>,
    _pad1: vec2<f32>,
}
@group(0) @binding(6)
var<uniform> frame_gen: FrameGenUniforms;
@group(0) @binding(2)
var shadow_map: texture_depth_2d;
@group(0) @binding(3)
var shadow_sampler: sampler_comparison;
@group(0) @binding(4)
var point_shadow_map: texture_depth_cube;
@group(0) @binding(5)
var point_shadow_sampler: sampler_comparison;
@group(1) @binding(0)
var base_color_texture: texture_2d<f32>;
@group(1) @binding(1)
var base_color_sampler: sampler;
@group(1) @binding(2)
var metallic_roughness_texture: texture_2d<f32>;
@group(1) @binding(3)
var metallic_roughness_sampler: sampler;
@group(1) @binding(4)
var normal_texture: texture_2d<f32>;
@group(1) @binding(5)
var normal_sampler: sampler;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) shade: f32,
    @location(3) material_tex_coords: vec4<f32>,
    @location(4) normal_tex_coords: vec2<f32>,
    @location(5) tangent: vec4<f32>,
}

struct InstanceInput {
    @location(6) m0: vec4<f32>,
    @location(7) m1: vec4<f32>,
    @location(8) m2: vec4<f32>,
    @location(9) m3: vec4<f32>,
    @location(10) n0: vec4<f32>,
    @location(11) n1: vec4<f32>,
    @location(12) n2: vec4<f32>,
    @location(13) colour: vec4<f32>,
    // x = metallic, y = roughness, z = emissive strength, w = material kind
    @location(14) material: vec4<f32>,
    // x = alpha mode, y = alpha cutoff, z = normal scale, w = use normal map
    @location(15) render_params: vec4<f32>,
}

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) albedo: vec3<f32>,
    @location(3) shade: f32,
    @location(4) material: vec4<f32>,
    @location(5) tex_coords: vec2<f32>,
    @location(6) render_params: vec4<f32>,
    @location(7) albedo_alpha: f32,
    @location(8) metallic_roughness_tex_coords: vec2<f32>,
    @location(9) normal_tex_coords: vec2<f32>,
    @location(10) world_tangent: vec4<f32>,
}

@vertex
fn vs_main(v: VertexInput, i: InstanceInput) -> VertexOutput {
    let model = mat4x4<f32>(i.m0, i.m1, i.m2, i.m3);
    let world = model * vec4<f32>(v.position, 1.0);
    // Normals use the inverse-transpose of the model matrix so
    // non-uniform object scale preserves perpendicularity to surfaces.
    let normal_matrix = mat3x3<f32>(i.n0.xyz, i.n1.xyz, i.n2.xyz);
    let n = normalize(normal_matrix * v.normal);
    let model_linear = mat3x3<f32>(i.m0.xyz, i.m1.xyz, i.m2.xyz);
    let tangent = normalize(model_linear * v.tangent.xyz);
    let orientation = select(1.0, -1.0, dot(i.m0.xyz, cross(i.m1.xyz, i.m2.xyz)) < 0.0);
    var out: VertexOutput;
    out.position = uniforms.view_proj * world;
    out.world_pos = world.xyz;
    out.world_normal = n;
    out.albedo = i.colour.rgb;
    out.shade = v.shade;
    out.material = i.material;
    out.tex_coords = v.material_tex_coords.xy;
    out.render_params = i.render_params;
    out.albedo_alpha = i.colour.a;
    out.metallic_roughness_tex_coords = v.material_tex_coords.zw;
    out.normal_tex_coords = v.normal_tex_coords;
    out.world_tangent = vec4<f32>(tangent, v.tangent.w * orientation);
    return out;
}

// The shaded colour for a fragment (lighting, shadows, material):
// shared by the colour entry points so they can never drift apart.
fn shade(in: VertexOutput) -> vec4<f32> {
    let texel = textureSample(base_color_texture, base_color_sampler, in.tex_coords);
    let albedo = in.albedo * in.shade * texel.rgb;
    let alpha = in.albedo_alpha * texel.a;
    if (in.render_params.x > 0.5 && in.render_params.x < 1.5 && alpha < in.render_params.y) {
        discard;
    }
    let output_alpha = select(1.0, alpha, in.render_params.x > 1.5);
    let metallic_roughness = textureSample(
        metallic_roughness_texture,
        metallic_roughness_sampler,
        in.metallic_roughness_tex_coords,
    );
    let metallic = in.material.x * metallic_roughness.b;
    let roughness = clamp(in.material.y * metallic_roughness.g, 0.05, 1.0);
    let emissive_strength = in.material.z;
    let mat_kind = in.material.w;

    // Unlit: albedo only, lights ignored.
    if (mat_kind > 0.5 && mat_kind < 1.5) {
        return vec4<f32>(albedo, output_alpha);
    }
    // Emissive: glows from its own strength, lights ignored.
    if (mat_kind > 1.5) {
        return vec4<f32>(albedo * (1.0 + emissive_strength), output_alpha);
    }

    // PBR path.
    var n = normalize(in.world_normal);
    if (in.render_params.w > 0.5) {
        let tangent = normalize(in.world_tangent.xyz - n * dot(n, in.world_tangent.xyz));
        let bitangent = normalize(cross(n, tangent)) * in.world_tangent.w;
        let sampled_normal = textureSample(normal_texture, normal_sampler, in.normal_tex_coords).xyz
            * 2.0 - vec3<f32>(1.0);
        let tangent_normal = normalize(vec3<f32>(
            sampled_normal.xy * in.render_params.z,
            sampled_normal.z,
        ));
        n = normalize(
            tangent * tangent_normal.x
                + bitangent * tangent_normal.y
                + n * tangent_normal.z,
        );
    }
    let v = normalize(uniforms.camera_pos - in.world_pos);
    // Small baseline so PBR objects are never pitch black.
    var colour = albedo * 0.03;
    // TEMP DEBUG: last light's shadow factor, for visualization.
    var shadow_factor = 1.0;

    for (var i = 0u; i < uniforms.light_count; i = i + 1u) {
        let light = uniforms.lights[i];
        var light_colour = light.colour * light.intensity;
        var l_dir = vec3<f32>(0.0);
        var attenuation = 1.0;
        // Tier-1 shadow factor: 1.0 = lit, 0.0 = in shadow. Only a
        // directional light with shadows on can be shadowed in v0.1.
        shadow_factor = 1.0;

        if (light.kind == 0u) {
            // Directional: direction is where the light travels.
            l_dir = -normalize(light.direction);
            if (light.shadows == 1u && shadow_uniforms.shadow_active == 1u) {
                let sc = shadow_uniforms.view_proj * vec4<f32>(in.world_pos, 1.0);
                let uv = sc.xy / sc.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5, 0.5);
                if (uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0) {
                    let depth = sc.z / sc.w;
                    shadow_factor = textureSampleCompare(shadow_map, shadow_sampler, uv, depth - 0.005);
                }
            }
        } else if (light.kind == 1u) {
            // Point: distance falloff inside range.
            let to_light = light.position - in.world_pos;
            let dist = length(to_light);
            l_dir = to_light / max(dist, 0.001);
            if (light.range > 0.0) {
                if (dist > light.range) {
                    continue;
                }
                let t = clamp(1.0 - dist / light.range, 0.0, 1.0);
                attenuation = t * t;
            } else {
                attenuation = 1.0 / (1.0 + 0.05 * dist * dist);
            }
            // Omni cube shadow: only when this light IS the cube
            // caster (positions match exactly — both come from the
            // same scene light) and its map is active.
            if (light.shadows == 1u && shadow_uniforms.omni_active == 1u
                && all(light.position == shadow_uniforms.omni_position)) {
                let omni_dir = in.world_pos - shadow_uniforms.omni_position;
                // Cube face-forward distance is the dominant absolute
                // direction component. Compare using the same nonlinear
                // perspective depth mapping used to render the cube map.
                let face_distance = max(abs(omni_dir.x), max(abs(omni_dir.y), abs(omni_dir.z)));
                let near = 0.1;
                let far = shadow_uniforms.omni_range;
                let omni_depth = far / (far - near)
                    - (far * near) / ((far - near) * max(face_distance, 0.001));
                shadow_factor = textureSampleCompare(
                    point_shadow_map, point_shadow_sampler, omni_dir, omni_depth - 0.005);
            }
        } else if (light.kind == 2u) {
            // Spot: point falloff + cone test.
            let to_light = light.position - in.world_pos;
            let dist = length(to_light);
            let to_frag = -to_light / max(dist, 0.001);
            let cos_angle = dot(to_frag, normalize(light.direction));
            if (cos_angle < light.angle_cos) {
                continue;
            }
            l_dir = to_light / max(dist, 0.001);
            let cone = smoothstep(light.angle_cos, light.angle_cos + 0.05, cos_angle);
            if (light.range > 0.0) {
                if (dist > light.range) {
                    continue;
                }
                let t = clamp(1.0 - dist / light.range, 0.0, 1.0);
                attenuation = cone * t * t;
            } else {
                attenuation = cone / (1.0 + 0.05 * dist * dist);
            }
            // Spot lights share the omni cube shadow map when they
            // are the caster (same position-match guard as point).
            if (light.shadows == 1u && shadow_uniforms.omni_active == 1u
                && all(light.position == shadow_uniforms.omni_position)) {
                let omni_dir = in.world_pos - shadow_uniforms.omni_position;
                // Cube face-forward distance is the dominant absolute
                // direction component. Compare using the same nonlinear
                // perspective depth mapping used to render the cube map.
                let face_distance = max(abs(omni_dir.x), max(abs(omni_dir.y), abs(omni_dir.z)));
                let near = 0.1;
                let far = shadow_uniforms.omni_range;
                let omni_depth = far / (far - near)
                    - (far * near) / ((far - near) * max(face_distance, 0.001));
                shadow_factor = textureSampleCompare(
                    point_shadow_map, point_shadow_sampler, omni_dir, omni_depth - 0.005);
            }
        } else if (light.kind == 3u) {
            // Ambient: directionless wash.
            colour = colour + albedo * light_colour;
            continue;
        } else {
            // Hemisphere: sky from above, dimmer ground from below.
            let up = n.y * 0.5 + 0.5;
            let hemi = mix(light_colour * 0.25, light_colour, up);
            colour = colour + albedo * hemi;
            continue;
        }

        // Cook-Torrance: GGX distribution + Schlick Fresnel +
        // Smith (Schlick-GGX) geometry, energy-conserving diffuse.
        let n_dot_l = max(dot(n, l_dir), 0.0);
        let n_dot_v = max(dot(n, v), 0.0);
        let h = normalize(l_dir + v);
        let n_dot_h = max(dot(n, h), 0.0);
        let v_dot_h = max(dot(v, h), 0.0);
        let f0 = mix(vec3<f32>(0.04), albedo, metallic);
        let alpha = roughness * roughness;
        let alpha2 = alpha * alpha;
        let ggx_denom = n_dot_h * n_dot_h * (alpha2 - 1.0) + 1.0;
        let d = alpha2 / (3.14159265 * ggx_denom * ggx_denom);
        let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
        let g1_v = n_dot_v / (n_dot_v * (1.0 - k) + k);
        let g1_l = n_dot_l / (n_dot_l * (1.0 - k) + k);
        let g = g1_v * g1_l;
        let f = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - v_dot_h, 5.0);
        let spec = d * g * f / max(4.0 * n_dot_l * n_dot_v, 0.001);
        let k_d = (vec3<f32>(1.0) - f) * (1.0 - metallic);
        colour = colour + (k_d * albedo / 3.14159265 + spec)
            * light_colour * n_dot_l * attenuation * shadow_factor;
    }

    return vec4<f32>(clamp(colour, vec3<f32>(0.0), vec3<f32>(1.0)), output_alpha);
}

// Colour-only entry point: the UI overlay pass (one colour
// target, no velocity — HUD pixels have no motion vector).
@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return shade(in);
}

// Motion-vector pass (separate from the colour pass — see
// below): the per-instance input is just the current model
// matrix and the previous frame's, read from the SAME
// interleaved instance buffer as the colour pass (model at
// byte offset 0, previous model at 160). Keeping the previous
// model out of the colour pass's vertex attributes is what
// keeps the colour pipelines under the 16-location vertex
// attribute limit (locations 0..15 are already full).
struct VelocityInstanceInput {
    @location(1) m0: vec4<f32>,
    @location(2) m1: vec4<f32>,
    @location(3) m2: vec4<f32>,
    @location(4) m3: vec4<f32>,
    // Previous frame's model matrix (same layout as m0..m3).
    // First frame / new object: identical to the current model,
    // so the velocity is exactly zero.
    @location(5) pm0: vec4<f32>,
    @location(6) pm1: vec4<f32>,
    @location(7) pm2: vec4<f32>,
    @location(8) pm3: vec4<f32>,
}

struct VelocityOutput {
    @builtin(position) position: vec4<f32>,
    // Previous frame's clip-space position (jittered previous
    // view-projection x previous model matrix): the fragment
    // shader turns the current/previous NDC pair into a motion
    // vector.
    @location(0) prev_clip: vec4<f32>,
}

struct VelocityVertexInput {
    @location(0) position: vec3<f32>,
}

@vertex
fn vs_velocity(v: VelocityVertexInput, i: VelocityInstanceInput) -> VelocityOutput {
    let model = mat4x4<f32>(i.m0, i.m1, i.m2, i.m3);
    let world = model * vec4<f32>(v.position, 1.0);
    let prev_model = mat4x4<f32>(i.pm0, i.pm1, i.pm2, i.pm3);
    let prev_clip = frame_gen.prev_view_proj * (prev_model * vec4<f32>(v.position, 1.0));
    var out: VelocityOutput;
    out.position = uniforms.view_proj * world;
    out.prev_clip = prev_clip;
    return out;
}

// Motion vector in pixels, FSR 3 / DLSS convention: current
// pixel position + this vector = the surface point's position
// in the previous frame (previous - current). Pixel x is
// right and pixel y is DOWN, while NDC y is up — hence the
// flipped sign on y. Both clip positions already include
// their frame's camera jitter, so the vector includes jitter
// (pass the jitter offset to the consumer alongside). A
// previous clip w <= 0 means the point was behind the previous
// camera: velocity (0, 0). Clamped to +-4096 px so a
// degenerate reprojection can never emit inf/NaN.
//
// The velocity pass replays the scene geometry after the
// colour pass, depth-testing against the scene depth the
// colour pass just wrote (depth write off), so only the
// front-most visible surface writes a velocity — exactly the
// surface FSR/DLSS needs at each pixel. It has no colour
// target and no lighting cost.
@fragment
fn fs_velocity(in: VelocityOutput) -> @location(0) vec2<f32> {
    var mv = vec2<f32>(0.0);
    if (in.prev_clip.w > 0.0001) {
        // In a fragment stage, builtin position is in framebuffer
        // coordinates (not the vertex's clip-space position).
        let curr_ndc = vec2<f32>(
            2.0 * in.position.x / frame_gen.resolution.x - 1.0,
            1.0 - 2.0 * in.position.y / frame_gen.resolution.y,
        );
        let prev_ndc = in.prev_clip.xy / in.prev_clip.w;
        mv = vec2<f32>(
            (prev_ndc.x - curr_ndc.x) * frame_gen.resolution.x * 0.5,
            (curr_ndc.y - prev_ndc.y) * frame_gen.resolution.y * 0.5,
        );
        mv = clamp(mv, vec2<f32>(-4096.0), vec2<f32>(4096.0));
    }
    return mv;
}

@fragment
fn fs_shadow(in: VertexOutput) {
    if (in.render_params.x > 0.5 && in.render_params.x < 1.5) {
        let alpha = in.albedo_alpha * textureSample(base_color_texture, base_color_sampler, in.tex_coords).a;
        if (alpha < in.render_params.y) {
            discard;
        }
    }
}

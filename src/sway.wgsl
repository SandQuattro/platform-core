struct SwayUniform {
    // x: width, y: height, z: aside in world pixels, w: mode (0 = bend, 1 = turn)
    params: vec4<f32>,
};

@group(2) @binding(0) var<uniform> sway: SwayUniform;
@group(2) @binding(1) var sheet: texture_2d<f32>;

@fragment
fn fragment(@location(2) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let size = sway.params.xy;
    let aside = sway.params.z;
    let turns = sway.params.w > 0.5;
    let p = uv * size;

    // Static occlusion mask stored in the bottom half of `sheet`, kept on the exact
    // original pixel grid of whatever lies in front.
    let mask_coord = vec2<i32>(
        clamp(i32(floor(p.x)), 0, i32(size.x) - 1),
        clamp(i32(floor(p.y)), 0, i32(size.y) - 1) + i32(size.y),
    );
    if textureLoad(sheet, mask_coord, 0).a > 0.5 {
        discard;
    }

    // Smooth inverse warp evaluated at window resolution.
    var src: vec2<f32>;
    if turns {
        let pivot = vec2<f32>(size.x * 0.5, 0.0);
        let d = p - pivot;
        let angle = atan2(aside, size.y);
        let c = cos(angle);
        let s = sin(angle);
        src = pivot + vec2<f32>(d.x * c - d.y * s, d.x * s + d.y * c);
    } else {
        let along = clamp(p.y / size.y, 0.0, 1.0);
        let shift = aside * pow(along, 1.5);
        src = vec2<f32>(p.x - shift, p.y);
    }

    if src.x < 0.0 || src.x >= size.x || src.y < 0.0 || src.y >= size.y {
        discard;
    }

    let color = textureLoad(sheet, vec2<i32>(floor(src)), 0);
    if color.a < 0.5 {
        discard;
    }
    return color;
}

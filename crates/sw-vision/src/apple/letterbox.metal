#include <metal_stdlib>
using namespace metal;

// Letterbox an NV12 picture (video range, BT.601) into the square BGRA input of a detector.
//
// One thread per output pixel. A pixel whose centre lies inside the active area samples the picture there with the
// four-tap filter that the models were measured with: four bilinear samples a quarter of an
// output pixel either side of the centre, averaged, on the luma and chroma planes alike. The taps spread only along an
// axis the picture is shrunk on; along an axis kept at its size (D-FINE's 640 input on a 640-wide picture) they meet at
// the centre, so the pixels are copied rather than blurred. Every other pixel is black. The active area is given in
// output pixels and need not fall on whole pixels.

struct Letterbox {
    float2 origin;      // top-left corner of the active area in output pixels
    float2 size;        // width and height of the active area in output pixels
    float2 crop_origin; // top-left corner of the crop in source luma pixels
    float2 crop_size;   // width and height of the crop in source luma pixels
};

kernel void letterbox_nv12_to_bgra(texture2d<float, access::sample> luma [[texture(0)]],
                                   texture2d<float, access::sample> chroma [[texture(1)]],
                                   texture2d<float, access::write> dest [[texture(2)]],
                                   constant Letterbox &box [[buffer(0)]],
                                   uint2 xy [[thread_position_in_grid]]) {
    if (xy.x >= dest.get_width() || xy.y >= dest.get_height()) {
        return;
    }
    float2 at = (float2(xy) + 0.5f - box.origin) / box.size;
    if (any(at < 0.0f) || any(at > 1.0f)) {
        dest.write(float4(0.0f, 0.0f, 0.0f, 1.0f), xy);
        return;
    }
    constexpr sampler linear(coord::normalized, address::clamp_to_edge, filter::linear);
    float2 full_luma = float2(luma.get_width(), luma.get_height());
    bool uncropped = all(box.crop_origin == 0.0f) && all(box.crop_size == full_luma);
    float2 source = uncropped ? full_luma : box.crop_size;
    // Half a pixel of slack: an axis kept at its size can come out a rounding step short (640 / (640 / 172) is
    // 171.99998 in f32), and must still count as kept.
    float2 step = select(float2(0.0f), 0.25f / box.size, box.size < source - 0.5f);
    float2 taps[4] = {at + step, at - step, at + float2(step.x, -step.y), at + float2(-step.x, step.y)};
    float y = 0.0f;
    float2 cbcr = float2(0.0f);
    if (uncropped) {
        for (int i = 0; i < 4; i++) {
            y += luma.sample(linear, taps[i]).r;
            cbcr += chroma.sample(linear, taps[i]).rg;
        }
    } else {
        float2 full_chroma = float2(chroma.get_width(), chroma.get_height());
        float2 crop_chroma_origin = box.crop_origin * 0.5f;
        float2 crop_chroma_size = box.crop_size * 0.5f;
        for (int i = 0; i < 4; i++) {
            float2 luma_uv = (box.crop_origin + clamp(taps[i] * box.crop_size, float2(0.5f), box.crop_size - 0.5f)) / full_luma;
            float2 chroma_uv = (crop_chroma_origin + clamp(taps[i] * crop_chroma_size, float2(0.5f), crop_chroma_size - 0.5f)) / full_chroma;
            y += luma.sample(linear, luma_uv).r;
            cbcr += chroma.sample(linear, chroma_uv).rg;
        }
    }
    // Video range: luma 16 to 235, chroma 16 to 240 around 128, in 8-bit levels.
    y = (y * 0.25f - 16.0f / 255.0f) * (255.0f / 219.0f);
    cbcr = (cbcr * 0.25f - 128.0f / 255.0f) * (255.0f / 224.0f);
    // BT.601.
    float3 rgb = float3(y + 1.402f * cbcr.y,
                        y - 0.344136f * cbcr.x - 0.714136f * cbcr.y,
                        y + 1.772f * cbcr.x);
    // A BGRA texture takes RGBA in the shader and stores it in BGRA order.
    dest.write(float4(saturate(rgb), 1.0f), xy);
}

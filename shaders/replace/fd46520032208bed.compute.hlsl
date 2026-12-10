// fd46520032208bed.compute — 64x64 Tile Auto-Exposure 32-Bin Luminance Histogram.
// Reconstructed 1:1 from translated console DXIL.
//
// Interface matches the translation's exact bindings:
//   - cbuffer UserData : register(b0, space0) (8 dwords = 32 bytes; ud[1].x = table0, ud[1].y = table1)
//   - SamplerState s0 : register(s0)
//   - ByteAddressBuffer t252, t253 : space1
//   - NumThreads = (64, 1, 1), WaveSize = 32 (no wave ops; native RDNA Wave32)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

SamplerState s0 : register(s0);
ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

// Padded stride 33 (32 bins + 1 pad) eliminates 32-way LDS bank conflicts
// during per-thread zeroing, accumulation, and bin reduction.
static const uint LDS_STRIDE = 33u;
groupshared uint g_lds[64u * LDS_STRIDE];

uint table_word(uint table_base, uint offset)
{
    return g_tables.Load(min(((table_base + offset) >> 5) << 2, 2147483584u));
}

void open_cbv(uint word, out ByteAddressBuffer buf, out uint base_off)
{
    bool is_inline = (word >> 31) != 0u;
    uint slot = min(is_inline ? 606783u : word, 999999u);
    buf = ResourceDescriptorHeap[slot];
    base_off = is_inline ? (word << 4) : 0u;
}

void open_raw_buf(uint word, out ByteAddressBuffer buf, out uint base_off)
{
    bool is_inline = (word >> 31) != 0u;
    uint slot = min(is_inline ? 606783u : word, 999999u);
    buf = ResourceDescriptorHeap[slot];
    base_off = is_inline ? (word << 4) : g_shifts.Load(min(min(word, 2097151u) << 2, 2147483584u));
}

float4 load_cbv4(ByteAddressBuffer buf, uint base_off, uint byte_off)
{
    return asfloat(buf.Load4(min(base_off + byte_off, 2147483584u)));
}

Texture2D<float4> open_tex2d(uint word)
{
    return ResourceDescriptorHeap[min(word, 999999u)];
}

RWTexture3D<float4> open_rwtex3d(uint word)
{
    return ResourceDescriptorHeap[min(word, 999999u)];
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 gid : SV_GroupID, uint tid : SV_GroupIndex)
{
    const uint tx = tid & 7u;
    const uint ty = (tid >> 3) & 7u;
    const uint lds_slot = ty + (tx << 3);
    const uint lds_base = lds_slot * LDS_STRIDE;

    [unroll]
    for (uint i = 0u; i < 32u; ++i)
    {
        g_lds[lds_base + i] = 0u;
    }

    const uint table0 = ud[1].x;
    const uint table1 = ud[1].y;

    // Hoisted exposure metadata texture loads (constant across all 64 pixels).
    Texture2D<float4> tex_exp = open_tex2d(table_word(table1, 0u));
    const float4 exp4 = tex_exp.Load(int3(4, 0, 0));
    const float3 tex2 = tex_exp.Load(int3(2, 0, 0)).xyz;
    const float3 tex3 = tex_exp.Load(int3(3, 0, 0)).xyz;
    const float min_lum = exp4.y;
    const float max_lum = exp4.z;
    const float eps = asfloat(0x322BCC77u); // 1e-8f
    const float log_min = log2(min_lum + eps);
    const float log_max = log2(max_lum + eps);
    const float log_range = max(eps, log_max - log_min);
    const float inv_log_range = rcp(log_range);

    // Hoisted CBV parameters (16 float4s at table1 + 128).
    ByteAddressBuffer cb;
    uint cb_base;
    open_cbv(table_word(table1, 128u), cb, cb_base);
    const float4 c0  = load_cbv4(cb, cb_base, 0u);
    const float4 c1  = load_cbv4(cb, cb_base, 16u);
    const float4 c2  = load_cbv4(cb, cb_base, 32u);
    const float4 c3  = load_cbv4(cb, cb_base, 48u);
    const float4 c4  = load_cbv4(cb, cb_base, 64u);
    const float4 c5  = load_cbv4(cb, cb_base, 80u);
    const float4 c6  = load_cbv4(cb, cb_base, 96u);
    const float4 c7  = load_cbv4(cb, cb_base, 112u);
    const float4 c8  = load_cbv4(cb, cb_base, 128u);
    const float4 c9  = load_cbv4(cb, cb_base, 144u);
    const float4 c10 = load_cbv4(cb, cb_base, 160u);
    const float4 c11 = load_cbv4(cb, cb_base, 176u);
    const float4 c12 = load_cbv4(cb, cb_base, 192u);
    const float4 c13 = load_cbv4(cb, cb_base, 208u);
    const float4 c14 = load_cbv4(cb, cb_base, 224u);
    const float4 c15 = load_cbv4(cb, cb_base, 240u);

    const float inv_w = c15.x;
    const float inv_h = c15.y;
    const uint width  = asuint(c15.z);
    const uint height = asuint(c15.w);
    const bool do_blend = asuint(c0.x) != 0u;
    const bool do_vignette = asuint(c2.w) != 0u;

    // Hoisted exposure scale raw buffer load (was inside the 64-iter loop!).
    ByteAddressBuffer raw_scale;
    uint raw_scale_base;
    open_raw_buf(table_word(table0, 128u), raw_scale, raw_scale_base);
    const float exposure_scale = asfloat(raw_scale.Load(min(raw_scale_base, 2147483584u)));

    // Hoisted scene & optional blend textures.
    Texture2D<float4> tex_scene = open_tex2d(table_word(table1, 32u));
    Texture2D<float4> tex_blend = open_tex2d(table_word(table1, 64u));

    // Hoisted color-gradient control points (all loop-invariant!).
    const float floor_v = c14.x;
    const float3 vy_lo  = max(floor_v, c8.z * tex2.x + c5.xyz);
    const float3 vy_hi  = max(floor_v, c9.x * tex2.z + c7.xyz);
    const float3 vy_m0  = max(floor_v, c8.w * tex2.y + c6.xyz);
    const float3 vy_mid = mad(c13.z, mad(vy_hi + vy_lo, 0.5f, -vy_m0), vy_m0);
    const float3 vy_d0  = vy_mid - vy_lo;
    const float3 vy_d1  = vy_hi - vy_mid;

    const float3 vx_lo  = max(floor_v, c12.w * tex3.x + c9.yzw);
    const float3 vx_hi  = max(floor_v, c13.y * tex3.z + c11.yzw);
    const float3 vx_m0  = max(floor_v, c13.x * tex3.y + c10.yzw);
    const float3 vx_mid = mad(c13.w, mad(vx_hi + vx_lo, 0.5f, -vx_m0), vx_m0);
    const float3 vx_d0  = vx_mid - vx_lo;
    const float3 vx_d1  = vx_hi - vx_mid;

    const uint tile_x = (gid.x << 6) + tx;
    const uint tile_y = (gid.y << 6) + ty;

    const float3 lum_w = float3(0.2125f, 0.7154f, 0.0721f);
    const float vig_k = asfloat(0x3F7F8034u); // 0.99805f

    for (uint dy = 0u; dy < 64u; dy += 8u)
    {
        const uint py = tile_y + dy;
        if (py >= height)
        {
            continue;
        }
        const float fy = float(py) + 0.5f;
        const float v = inv_h * fy;
        const float v_hi = saturate(mad(inv_h, fy, -c6.w));
        const float v_dy = mad(inv_h, fy, -c1.y);
        const float t_y0 = saturate(c5.w + saturate(c8.y * v));
        const float t_y1 = saturate(saturate(c8.x * v_hi) - c7.w);
        const float3 vy_a = mad(vy_d0, t_y0, vy_lo);
        const float3 vy_b = mad(vy_d1, t_y1, vy_mid);
        const float3 grad_y = mad(vy_b - vy_a, v, vy_a);

        for (uint dx = 0u; dx < 64u; dx += 8u)
        {
            const uint px = tile_x + dx;
            if (px >= width)
            {
                continue;
            }
            const float fx = float(px) + 0.5f;
            const float u = inv_w * fx;
            const float u_hi = saturate(mad(inv_w, fx, -c11.x));
            const float t_x0 = saturate(c10.x + saturate(c12.z * u));
            const float t_x1 = saturate(saturate(c12.y * u_hi) - c12.x);
            const float3 vx_a = mad(vx_d0, t_x0, vx_lo);
            const float3 vx_b = mad(vx_d1, t_x1, vx_mid);
            const float3 grad_x = mad(vx_b - vx_a, u, vx_a);

            float3 rgb = tex_scene.SampleLevel(s0, float2(u, v), 0.0f).rgb * grad_y * grad_x;

            if (do_blend)
            {
                float vig = 0.0f;
                if (do_vignette)
                {
                    const float du = u - c1.x;
                    const float sy = c1.w * mad(c3.w, v_dy, c3.z * du);
                    const float sx = c1.z * mad(c3.y, v_dy, c3.x * du);
                    const float d2 = mad(sx, sx, mad(sy, sy, -c4.x));
                    const float t = max(0.0f, c4.w * d2);
                    float f;
                    if (t < 1.0f)
                    {
                        f = 1.0f - exp2(-10.0f * t);
                    }
                    else
                    {
                        const float tail = (t > 1.0f) ? exp2(10.0f * (t - 2.0f)) : 0.0f;
                        f = vig_k + tail;
                    }
                    vig = c2.w * f;
                }
                const float blend_w = saturate(mad(saturate(vig), c0.y, c0.x));
                const float3 blend_rgb = tex_blend.SampleLevel(s0, float2(u, v), 0.0f).rgb;
                rgb = lerp(rgb, blend_rgb, blend_w);
            }

            rgb *= exposure_scale;
            const float lum = dot(rgb, lum_w);
            const float lum_c = clamp(lum, min_lum, max_lum);
            const float norm_log = (log2(lum_c + eps) - log_min) * inv_log_range;
            const float bin_f = 31.0f * saturate(norm_log);
            const float frac_b = frac(bin_f);
            const uint bin0 = min(31u, (uint)bin_f);
            const uint bin1 = min(31u, bin0 + 1u);
            const float w0 = 1.0f - frac_b;
            const float w1 = frac_b;
            const float val_512 = 512.0f * norm_log;

            const uint pack0 = ((uint)(val_512 * w0) << 16) | ((uint)(512.0f * w0) & 0xFFFFu);
            const uint pack1 = ((uint)(val_512 * w1) << 16) | ((uint)(512.0f * w1) & 0xFFFFu);
            g_lds[lds_base + bin0] += pack0;
            g_lds[lds_base + bin1] += pack1;
        }
    }

    GroupMemoryBarrierWithGroupSync();

    const uint bin = (ty << 3) + tx;
    if (bin < 32u)
    {
        uint sum_lo_u = 0u;
        uint sum_hi_u = 0u;
        [unroll]
        for (uint s = 0u; s < 64u; ++s)
        {
            const uint packed = g_lds[s * LDS_STRIDE + bin];
            sum_lo_u += packed & 0xFFFFu;
            sum_hi_u += packed >> 16;
        }
        const float sum_weight = float(sum_lo_u) * (1.0f / 512.0f);
        const float sum_hi = float(sum_hi_u) * (1.0f / 512.0f);
        const float sum_log = mad(sum_weight, log_min, sum_hi * log_range);

        RWTexture3D<float4> out_hist = open_rwtex3d(table_word(table1, 96u));
        out_hist[uint3(gid.x, gid.y, bin)] = float4(sum_log, sum_weight, sum_log, sum_log);
    }
}

// 456f02b52910aabc.pixel — Fullscreen Depth-of-Field CoC + 4-tap B-Spline Bicubic Upsample.
// Reconstructed 1:1 from translated console DXIL.
//
// Interface matches the translation's exact bindings and signatures:
//   - cbuffer UserData : register(b0, space0) (12 dwords = 48 bytes; ud[2].x = table0, ud[2].y = table1)
//   - ByteAddressBuffer t252, t253 : space1
//   - SamplerState s0, s1, s2 : space0
//   - Input:  SV_Position (row 0, xyzw, noperspective), TEXCOORD0 (row 1, xy, linear)
//   - Output: SV_Target0 (row 0, xyzw)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

SamplerState s0 : register(s0);
SamplerState s1 : register(s1);
SamplerState s2 : register(s2);

struct PSInput
{
    noperspective float4 pos : SV_Position;
    linear float2 uv : TEXCOORD0;
};

uint table_word(uint table_base, uint offset)
{
    return g_tables.Load(((table_base + offset) >> 5) << 2);
}

void open_raw_buf(uint word, out ByteAddressBuffer buf, out uint base_off)
{
    bool is_inline = (word >> 31) != 0u;
    uint slot = min(is_inline ? 606783u : word, 999999u);
    buf = ResourceDescriptorHeap[slot];
    base_off = is_inline ? (word << 4) : g_shifts.Load(min(word, 2097151u) << 2);
}

uint raw_addr(uint base_off, uint byte_off)
{
    uint sum = byte_off + base_off;
    return min(sum < base_off ? byte_off : sum, 2147483584u);
}

void open_cbv(uint word, out ByteAddressBuffer buf, out uint base_off)
{
    bool is_inline = (word >> 31) != 0u;
    uint slot = min(is_inline ? 606783u : word, 999999u);
    buf = ResourceDescriptorHeap[slot];
    base_off = is_inline ? (word << 4) : 0u;
}

Texture2D<float4> open_tex2d(uint word)
{
    return ResourceDescriptorHeap[min(word, 999999u)];
}

Buffer<float4> open_typed_buf(uint word)
{
    return ResourceDescriptorHeap[min(word, 999999u)];
}

float4 main(PSInput input) : SV_Target0
{
    const uint table0 = ud[2].x;
    const uint table1 = ud[2].y;
    const float2 uv = input.uv;

    Texture2D<float4> tex_coc = open_tex2d(table_word(table1, 96u));
    float coc_minus_1 = tex_coc.SampleLevel(s0, uv, 0.0f).x - 1.0f;

    ByteAddressBuffer raw_cam;
    uint raw_cam_base;
    open_raw_buf(table_word(table1, 0u), raw_cam, raw_cam_base);
    float3 cam_params = asfloat(raw_cam.Load3(raw_addr(raw_cam_base, 4u)));
    float focal_len  = cam_params.x; // offset 4
    float aperture   = cam_params.y; // offset 8
    float focus_dist = cam_params.z; // offset 12

    ByteAddressBuffer cb_dof;
    uint cb_dof_base;
    open_cbv(table_word(table1, 192u), cb_dof, cb_dof_base);
    float dof_scale = asfloat(cb_dof.Load(min(cb_dof_base + 160u, 2147483584u) + 8u));

    bool has_focus = focal_len < focus_dist;
    float coc_depth = 0.0f;

    // Cached across CoC and far-CoC blocks to avoid duplicate CBV loads.
    uint dof_mode = 0u;
    float2 artistic_scales = 0.0f;
    float phys_scale_w = 0.0f;
    float phys_scale_y = 0.0f;

    if (has_focus)
    {
        Texture2D<float4> tex_depth = open_tex2d(table_word(table1, 160u));
        float depth = tex_depth.SampleLevel(s1, uv, 0.0f).x;

        float2 proj_zw = asfloat(cb_dof.Load2(min(cb_dof_base, 2147483584u) + 8u));
        dof_mode = cb_dof.Load(min(cb_dof_base + 224u, 2147483584u) + 8u);

        float lin_depth = proj_zw.x / (proj_zw.y + (1.0f - depth));
        float coc_raw = 0.0f;

        if (dof_mode != 0u)
        {
            float4 planes = asfloat(cb_dof.Load4(min(cb_dof_base + 80u, 2147483584u)));
            artistic_scales = asfloat(cb_dof.Load2(min(cb_dof_base + 144u, 2147483584u)));

            if (lin_depth < planes.y)
            {
                float t = saturate((lin_depth - planes.x) / (planes.y - planes.x));
                coc_raw = artistic_scales.x * ((t * t) * (3.0f - 2.0f * t) - 1.0f);
            }
            else if (lin_depth > planes.z)
            {
                float t = saturate((lin_depth - planes.z) / (planes.w - planes.z));
                coc_raw = (artistic_scales.y * (t * t)) * (3.0f - 2.0f * t);
            }
        }
        else
        {
            float d_mm = 1000.0f * lin_depth;
            phys_scale_w = asfloat(cb_dof.Load(min(cb_dof_base + 208u, 2147483584u) + 12u));
            artistic_scales = asfloat(cb_dof.Load2(min(cb_dof_base + 144u, 2147483584u)));
            phys_scale_y = asfloat(cb_dof.Load(min(cb_dof_base + 176u, 2147483584u) + 4u));

            float coc_norm = ((aperture * dof_scale) * ((d_mm - focus_dist) / d_mm))
                           * (focal_len / (focus_dist - focal_len));
            coc_raw = phys_scale_y * (0.5f * (phys_scale_w * clamp(coc_norm, -1.0f, 1.0f)));

            if (artistic_scales.x > 0.0f || artistic_scales.y > 0.0f)
            {
                float4 planes = asfloat(cb_dof.Load4(min(cb_dof_base + 80u, 2147483584u)));
                if (lin_depth < planes.y)
                {
                    float t = saturate((lin_depth - planes.x) / (planes.y - planes.x));
                    float near_coc = artistic_scales.x * ((t * t) * (3.0f - 2.0f * t) - 1.0f);
                    coc_raw = min(coc_raw, near_coc);
                }
                else if (lin_depth > planes.z)
                {
                    float t = saturate((lin_depth - planes.z) / (planes.w - planes.z));
                    float far_coc_override = (artistic_scales.y * (t * t)) * (3.0f - 2.0f * t);
                    coc_raw = max(coc_raw, far_coc_override);
                }
            }
        }

        coc_depth = clamp(coc_raw, -23.0f, 23.0f);
    }

    float min_coc = min(coc_minus_1, abs(coc_depth));
    float alpha = saturate(2.0f * saturate(abs(min_coc) - 0.5f));
    if (alpha <= 0.0f)
    {
        return float4(0.0f, 0.0f, 0.0f, alpha);
    }

    float far_coc = 0.0f;
    if (has_focus)
    {
        float far_raw;
        if (dof_mode != 0u)
        {
            far_raw = artistic_scales.y;
        }
        else
        {
            float coc_inf = dof_scale * ((focal_len * aperture) / (focus_dist - focal_len));
            far_raw = phys_scale_y * (0.5f * (phys_scale_w * clamp(coc_inf, -1.0f, 1.0f)));
        }
        far_coc = clamp(far_raw, -23.0f, 23.0f);
    }

    ByteAddressBuffer cb_tex;
    uint cb_tex_base;
    open_cbv(table_word(table1, 224u), cb_tex, cb_tex_base);
    float4 tex_info = asfloat(cb_tex.Load4(min(cb_tex_base, 2147483584u)));
    float2 inv_tex_size = tex_info.xy;
    float2 tex_size     = tex_info.zw;
    float2 jitter_scale = asfloat(cb_tex.Load2(min(cb_tex_base + 16u, 2147483584u) + 8u));
    uint2  screen_dims  = cb_tex.Load2(min(cb_tex_base + 32u, 2147483584u) + 8u);

    float jitter_weight = saturate((abs(far_coc) - 8.0f) * asfloat(0x3d888889u));

    ByteAddressBuffer frame_buf;
    uint frame_base;
    open_raw_buf(table_word(table0, 192u), frame_buf, frame_base);
    uint frame_idx = frame_buf.Load(raw_addr(frame_base, 1520u));

    int px = (int)(uv.x * (float)screen_dims.x);
    int py = (int)(uv.y * (float)screen_dims.y);
    uint noise_idx = ((uint)px & 127u) | (((uint)py & 127u) << 7) | ((frame_idx & 7u) << 14);

    Buffer<float4> noise_buf = open_typed_buf(table_word(table0, 256u));
    uint noise_packed = asuint(noise_buf.Load(min(noise_idx, 134217727u)).x);
    float2 noise_signed = (float2((float)(noise_packed & 255u), (float)((noise_packed >> 8) & 255u)) + 0.5f)
                        * 3.906250e-03f - 0.5f;

    float jitter_amp = asfloat(cb_dof.Load(min(cb_dof_base + 240u, 2147483584u) + 12u)) * jitter_weight;
    float2 jitter_uv = uv + (jitter_scale * jitter_amp) * noise_signed;

    // 4-tap B-spline bicubic filter
    float2 tc       = jitter_uv * tex_size - 0.5f;
    float2 tc_floor = floor(tc);
    float2 f        = tc - tc_floor;
    float2 omf      = 1.0f - f;
    float2 f2       = f * f;
    float2 omf2     = omf * omf;
    float2 f3       = f2 * f;
    float2 omf3     = omf2 * omf;

    const float ONE_SIXTH = asfloat(0x3e2aaaabu);
    float2 b1  = 3.0f * f3 + (-6.0f * f2 + 4.0f);
    float2 w1  = ONE_SIXTH * b1;
    float2 w3  = ONE_SIXTH * f3;
    float2 w01 = ONE_SIXTH * (omf3 + b1);
    float2 w23 = (-ONE_SIXTH) * b1 + ((-ONE_SIXTH) * omf3 + 1.0f);

    float2 s0_uv = ((tc_floor - 0.5f) + w1 / w01) * inv_tex_size;
    float2 s1_uv = ((tc_floor + 1.5f) + w3 / w23) * inv_tex_size;

    Texture2D<float4> tex_blur = open_tex2d(table_word(table1, 64u));
    float3 c00 = tex_blur.SampleLevel(s2, float2(s0_uv.x, s0_uv.y), 0.0f).rgb;
    float3 c01 = tex_blur.SampleLevel(s2, float2(s0_uv.x, s1_uv.y), 0.0f).rgb;
    float3 c10 = tex_blur.SampleLevel(s2, float2(s1_uv.x, s0_uv.y), 0.0f).rgb;
    float3 c11 = tex_blur.SampleLevel(s2, float2(s1_uv.x, s1_uv.y), 0.0f).rgb;

    float3 row_top = c00 * w01.x + c10 * w23.x;
    float3 row_bot = c01 * w01.x + c11 * w23.x;
    float3 rgb     = row_top * w01.y + row_bot * w23.y;

    return float4(rgb, alpha);
}

// 43fc2af1f70920f1.pixel — Foliage / Vegetation G-Buffer Pixel Shader (with early alpha-cutout).
// Reconstructed 1:1 from translated console DXIL.
//
// Key optimization (100% 1:1 visuals):
//   - Precomputes ddx(uv)/ddy(uv) and CalculateLevelOfDetail before alpha-cutout discard,
//     then moves tex_normal, tex_mask, cb_cam, TBN, normal-map decode, Fresnel roughness,
//     tinting, and motion-vector math AFTER the alpha discard using SampleGrad.
//   - Eliminates 7 pointless f32->f16->f32 software round-trips on TBN/normal inputs.

cbuffer UserData : register(b0, space0)
{
    uint4 ud[4];
};

ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

struct PSInput
{
    linear float        clip0      : SV_ClipDistance0;
    noperspective float4 pos       : SV_Position;
    nointerpolation uint4 tc0      : TEXCOORD0;
    linear float4       tc1        : TEXCOORD1;
    linear float4       tc2        : TEXCOORD2;
    linear float2       tc4        : TEXCOORD4;
    linear float2       tc5        : TEXCOORD5;
    linear float3       tc6        : TEXCOORD6;
    linear float        tc7        : TEXCOORD7;
    nointerpolation uint frontFace : SV_IsFrontFace;
};

struct PSOutput
{
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float2 rt2 : SV_Target2;
};

uint table_word(uint table_base, uint offset)
{
    return g_tables.Load(min(((table_base + offset) >> 5) << 2, 2147483584u));
}

void open_raw_buf(uint word, out ByteAddressBuffer buf, out uint base_off)
{
    bool is_inline = (word >> 31) != 0u;
    uint slot = min(is_inline ? 606783u : word, 999999u);
    buf = ResourceDescriptorHeap[slot];
    base_off = is_inline ? (word << 4) : g_shifts.Load(min(min(word, 2097151u) << 2, 2147483584u));
}

void open_cbv(uint word, out ByteAddressBuffer buf, out uint base_off)
{
    bool is_inline = (word >> 31) != 0u;
    uint slot = min(is_inline ? 606783u : word, 999999u);
    buf = ResourceDescriptorHeap[slot];
    base_off = is_inline ? (word << 4) : 0u;
}

uint raw_addr(uint base_off, uint byte_off)
{
    uint sum = byte_off + base_off;
    return min(sum < base_off ? byte_off : sum, 2147483584u);
}

PSOutput main(PSInput input)
{
    const uint table0 = ud[2].x;
    const uint table1 = ud[2].y;
    const uint table2 = ud[2].z;
    const uint mat_tex_off = ud[3].z;

    // Precompute UV derivatives before any conditional discard so SampleGrad is 1:1.
    const float2 uv = input.tc5;
    const float2 uv_dx = ddx(uv);
    const float2 uv_dy = ddy(uv);

    // 1. Interleaved gradient noise + LOD dither discard.
    ByteAddressBuffer raw_frame;
    uint raw_frame_base;
    open_raw_buf(table_word(table0, 1760u), raw_frame, raw_frame_base);
    const uint frame_idx = raw_frame.Load(raw_addr(raw_frame_base, 1520u));
    const float fi = float((frame_idx + 9u) & 63u);
    const float2 ign_p = mad(5.588238f, fi, input.pos.xy);
    const float ign0 = frac(mad(0.06711056f, ign_p.x, 0.00583715f * ign_p.y));
    const float ign = frac(52.9829178f * ign0);

    const float fade_h = f16tof32(input.tc0.y >> 16);
    if (ign > fade_h * fade_h)
    {
        discard;
    }

    // 2. Material CBV & distance fade discard.
    ByteAddressBuffer cb_mat;
    uint cb_mat_base;
    open_cbv(table_word(table2, 0u), cb_mat, cb_mat_base);
    const uint mat_192_z = cb_mat.Load4(min(cb_mat_base + 192u, 2147483584u)).z;
    if (mat_192_z != 0u)
    {
        const float d_start = asfloat(raw_frame.Load(raw_addr(raw_frame_base, 1512u)));
        const float d_scale = asfloat(raw_frame.Load(raw_addr(raw_frame_base, 1516u)));
        const float dist_alpha = saturate((input.pos.w - d_start) * d_scale);
        if (ign > dist_alpha)
        {
            discard;
        }
    }

    // 3. Early alpha-cutout discard (before tex_normal, tex_mask, TBN, Fresnel, motion).
    ByteAddressBuffer raw_mat_tex;
    uint raw_mat_tex_base;
    open_raw_buf(table_word(table0, 2752u), raw_mat_tex, raw_mat_tex_base);
    const uint tex_albedo_id = raw_mat_tex.Load(raw_addr(raw_mat_tex_base, mat_tex_off));

    Texture2D<float4> tex_albedo = ResourceDescriptorHeap[min(tex_albedo_id, 606782u)];
    SamplerState s82 = SamplerDescriptorHeap[82];
    const float lod = tex_albedo.CalculateLevelOfDetail(s82, uv);
    const float4 albedo = tex_albedo.SampleGrad(s82, uv, uv_dx, uv_dy);

    const float4 mat_176 = asfloat(cb_mat.Load4(min(cb_mat_base + 176u, 2147483584u)));
    ByteAddressBuffer raw_glob;
    uint raw_glob_base;
    open_raw_buf(table_word(table0, 1600u), raw_glob, raw_glob_base);
    const float glob_alpha = asfloat(raw_glob.Load(raw_addr(raw_glob_base, 628u)));
    const float alpha = saturate(mat_176.z * albedo.a * glob_alpha);

    if (lod <= 0.0f)
    {
        if (ign > alpha * 2.0f)
        {
            discard;
        }
    }
    else
    {
        const float alpha_ref = asfloat(raw_glob.Load(raw_addr(raw_glob_base, 12u)));
        if (alpha_ref > alpha)
        {
            discard;
        }
    }

    // 4. Surviving foliage pixels only: mask + normal textures & shading.
    const uint tex_mask_id   = raw_mat_tex.Load(raw_addr(raw_mat_tex_base, mat_tex_off + 4u));
    const uint tex_normal_id = raw_mat_tex.Load(raw_addr(raw_mat_tex_base, mat_tex_off + 8u));
    SamplerState s67 = SamplerDescriptorHeap[67];
    Texture2D<float4> tex_mask   = ResourceDescriptorHeap[min(tex_mask_id, 606782u)];
    Texture2D<float4> tex_normal = ResourceDescriptorHeap[min(tex_normal_id, 606782u)];

    const float3 mask_rgb = tex_mask.SampleGrad(s67, uv, uv_dx, uv_dy).rgb;
    const float2 n_rg     = tex_normal.SampleGrad(s67, uv, uv_dx, uv_dy).rg;

    // Normal map decode (xy in [-1, 1], z via fast sqrt matching original).
    const float2 n_xy = mad(n_rg, 2.0f, -1.0f);
    const float nz_sq = max(0.0001f, 1.0f - dot(n_xy, n_xy));
    const float n_z = asfloat(0x1FBD1DF5 + (asint(nz_sq) >> 1));

    // Reconstruct vertex TBN (tc1.xyz = N, tc2.xyz = T, tc0.w high16 = handedness).
    const float3 vN = input.tc1.xyz;
    const float3 vT = input.tc2.xyz;
    const float handed = f16tof32(input.tc0.w >> 16);
    const float3 vB = cross(vT, vN) * handed;
    const float normal_scale = asfloat(cb_mat.Load4(min(cb_mat_base + 32u, 2147483584u)).w);
    const float3 sT = vT * normal_scale;
    const float3 sB = vB * normal_scale;
    const float3 fN = (input.frontFace != 0u) ? vN : -vN;
    const float3 mapped_N = fN * n_z + sT * n_xy.x + sB * n_xy.y;

    // Octahedral vertex normal decode from tc0.z for foliage normal bending.
    const float2 oct_v = mad(float2(f16tof32(input.tc0.z & 0xFFFFu), f16tof32(input.tc0.z >> 16)), 2.0f, -1.0f);
    const float oct_z = 1.0f - abs(oct_v.x) - abs(oct_v.y);
    const float oct_t = saturate(-oct_z);
    float3 bend_N = float3(
        oct_v.x + ((oct_v.x >= 0.0f) ? -oct_t : oct_t),
        oct_v.y + ((oct_v.y >= 0.0f) ? -oct_t : oct_t),
        oct_z);
    bend_N = normalize(bend_N);

    ByteAddressBuffer raw_inst;
    uint raw_inst_base;
    open_raw_buf(table_word(table0, 2528u), raw_inst, raw_inst_base);
    const float inst_bend = asfloat(raw_inst.Load(raw_addr(raw_inst_base, 24u)));
    const uint  inst_flags = raw_inst.Load(raw_addr(raw_inst_base, 0u));
    const float bend_base = (inst_bend >= 0.0f) ? inst_bend : mat_176.x;
    const float bend_w = saturate(input.tc1.w + bend_base);

    const float3 world_N = normalize(lerp(mapped_N, bend_N, bend_w));

    // View vector & Fresnel roughness modulation.
    ByteAddressBuffer cb_cam;
    uint cb_cam_base;
    open_cbv(table_word(table1, 288u), cb_cam, cb_cam_base);
    const float3 cam_off = asfloat(cb_cam.Load4(min(cb_cam_base + 192u, 2147483584u)).xyz);
    const float3 view_dir = normalize(input.tc6 + cam_off);
    const float ndotv = -dot(world_N, view_dir);
    const float fres_scale = asfloat(cb_mat.Load4(min(cb_mat_base + 256u, 2147483584u)).x);
    const float rough_base = saturate(input.tc2.w + mask_rgb.g);
    const float om_nv = saturate(1.0f - ndotv);
    const float om2 = om_nv * om_nv;
    const float om4 = om2 * om2;
    const float om10 = (om4 * om4) * om2;
    const float rough_fres = mad(om10, rough_base * fres_scale, rough_base);

    // Foliage vertex tinting (tc0.x = RG f16, tc0.y low16 = B f16).
    const float3 tint = float3(
        f16tof32(input.tc0.x & 0xFFFFu),
        f16tof32(input.tc0.x >> 16),
        f16tof32(input.tc0.y & 0xFFFFu));
    const uint mat_176_w_u = asuint(mat_176.w);
    const bool inst_tint_bit = (inst_flags & 1u) != 0u;
    const float tint_w = (inst_tint_bit && mat_176_w_u != 0u)
        ? (inst_tint_bit ? mask_rgb.b : asfloat(1056767229u))
        : mat_176.w;

    float3 out_rgb;
    if (inst_tint_bit && mat_176_w_u != 0u)
    {
        const float lum = dot(albedo.rgb, float3(0.2125f, 0.7154f, 0.0721f));
        const float t_mask = saturate(16.0f * mat_176.w * lum);
        out_rgb = lerp(albedo.rgb, tint * t_mask, tint_w);
    }
    else
    {
        out_rgb = albedo.rgb * lerp(1.0f, tint, tint_w);
    }

    // Specular AA (Toksvig-style normal variance via quad derivatives).
    const float3 n0 = float3(QuadReadLaneAt(world_N.x, 0), QuadReadLaneAt(world_N.y, 0), QuadReadLaneAt(world_N.z, 0));
    const float3 n1 = float3(QuadReadLaneAt(world_N.x, 1), QuadReadLaneAt(world_N.y, 1), QuadReadLaneAt(world_N.z, 1));
    const float3 n2 = float3(QuadReadLaneAt(world_N.x, 2), QuadReadLaneAt(world_N.y, 2), QuadReadLaneAt(world_N.z, 2));
    const float3 dn_dx = n1 - n0;
    const float3 dn_dy = n2 - n0;
    const float spec_aa_boost = asfloat(raw_frame.Load(raw_addr(raw_frame_base, 1568u)));
    const float variance = min(0.18f, (dot(dn_dx, dn_dx) + dot(dn_dy, dn_dy)) * 0.159154937f * (spec_aa_boost + 1.0f));
    const float smoothness = saturate(1.0f - (rough_fres + sqrt(variance)));

    // Octahedral world normal encoding.
    const float inv_l1 = rcp(abs(world_N.x) + abs(world_N.y) + abs(world_N.z));
    const float2 oct_xy = world_N.xy * inv_l1;
    const float oct_wrap = saturate(-world_N.z * inv_l1);
    const float2 oct_enc = mad(float2(
        oct_xy.x + ((oct_xy.x >= 0.0f) ? oct_wrap : -oct_wrap),
        oct_xy.y + ((oct_xy.y >= 0.0f) ? oct_wrap : -oct_wrap)), 0.5f, 0.5f);

    // Motion vector (previous clip pos in tc4 / tc7 + jitter delta from raw_view).
    ByteAddressBuffer raw_view;
    uint raw_view_base;
    open_raw_buf(table_word(table1, 128u), raw_view, raw_view_base);
    const float2 jitter_half = float2(
        asfloat(raw_view.Load(raw_addr(raw_view_base, 68u))),
        asfloat(raw_view.Load(raw_addr(raw_view_base, 72u)))) * 0.5f;
    const float2 mv = input.tc4 * rcp(input.tc7) - input.pos.xy + jitter_half;

    PSOutput o;
    o.rt0 = float4(out_rgb, smoothness);
    o.rt1 = float4(oct_enc.x, oct_enc.y, 1.0f - mask_rgb.r, 0.0f);
    o.rt2 = mv;
    return o;
}

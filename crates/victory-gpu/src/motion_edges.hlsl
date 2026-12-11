// One entry per output pixel on the Series S 720p-to-1080p path.
// Retain the unwarped current color to identify what used to occupy this
// screen position. The title's reprojected color and history stay intact.
Texture2D<float4> current : register(t0);
SamplerState linearClamp : register(s0);
RWTexture2D<float4> destination : register(u0);
RWStructuredBuffer<uint2> previous : register(u1);
cbuffer Frame : register(b0) { uint frame; uint successive; }
// Log encoding preserves changes in sunlit HDR colors in the 8-bit history.
float3 perceptual(float3 c) { return saturate(log2(1.+8.*max(c,0.))/12.); }
float magnitude(float3 v) { return sqrt(dot(v*v,float3(.25,.5,.25))); }
float localLuma(float2 uv,float2 inverseSize,float3 center) {
    const float3 Y=float3(.2126,.7152,.0722);
    float result=0.;
    [unroll] for (int y=-1;y<=1;y++) {
        [unroll] for (int x=-1;x<=1;x++) {
            float2 sampleUV=uv+float2(x,y)*2.35*inverseSize;
            float3 value=(x==0 && y==0)?center:perceptual(current.SampleLevel(linearClamp,sampleUV,0).rgb);
            result+=dot(value,Y)*((x==0?2.:1.)*(y==0?2.:1.)/16.);
        }
    }
    return result;
}
[RootSignature("DescriptorTable(SRV(t0)),DescriptorTable(UAV(u0)),UAV(u1),RootConstants(num32BitConstants=2,b0),StaticSampler(s0,filter=FILTER_MIN_MAG_MIP_LINEAR,addressU=TEXTURE_ADDRESS_CLAMP,addressV=TEXTURE_ADDRESS_CLAMP,addressW=TEXTURE_ADDRESS_CLAMP)")]
[numthreads(8,8,1)]
void guardColor(uint3 id:SV_DispatchThreadID) {
    uint w,h,sw,sh;
    destination.GetDimensions(w,h); current.GetDimensions(sw,sh);
    if (id.x>=w || id.y>=h) return;
    float2 uv=(float2(id.xy)+.5)*float2(sw,sh)/float2(w,h)-.5;
    int2 pos=int2(floor(uv)), last=int2(sw,sh)-1;
    float3 a=current.Load(int3(clamp(pos,0,last),0)).rgb;
    float3 b=current.Load(int3(clamp(pos+int2(1,0),0,last),0)).rgb;
    float3 c=current.Load(int3(clamp(pos+int2(0,1),0,last),0)).rgb;
    float3 d=current.Load(int3(clamp(pos+1,0,last),0)).rgb;
    float2 f=frac(uv);
    float3 now=lerp(lerp(a,b,f.x),lerp(c,d,f.x),f.y);
    float3 n=perceptual(now);
    uint i=id.y*w+id.x;
    uint2 old=previous[i];
    uint3 packed=(uint3)round(255*n);
    float local=localLuma((float2(id.xy)+.5)/float2(w,h),1./float2(sw,sh),n);
    const uint stampMask=0x1fffffff;
    bool valid=successive && (old.y & stampMask)==((frame-1)&stampMask);
    float3 past=float3(old.x&255,(old.x>>8)&255,(old.x>>16)&255)/255.;
    const float3 Y=float3(.2126,.7152,.0722);
    float fine=dot(past-n,Y);
    float surrounding=float(old.x>>24)/255.-local;
    // A newly exposed surface can keep receiving old color for several frames
    // after it has stopped moving. Refresh the age only on coherent motion.
    uint age=valid ? (old.y>>29) : 0;
    age=(valid && abs(fine)>.025 && surrounding*sign(fine)>.5*abs(fine))
        ? 7 : (age==0 ? 0 : age-1);
    previous[i]=uint2(packed.x|(packed.y<<8)|(packed.z<<16)|((uint)round(local*255)<<24),
                      (frame & stampMask)|(age<<29));
    if (!valid) return;
    float4 output=destination[id.xy];
    if (age!=0) {
        float3 span=max(max(a,b),max(c,d))-min(min(a,b),min(c,d));
        float contrast=dot(span,Y)/max(dot(now,Y),.05);
        // Smooth revealed surfaces have little subpixel detail. Fade to the
        // reconstructed edge on textured surfaces, including hair and fabric.
        float coverage=1.-smoothstep(.045,.28,contrast);
        if (coverage>0.) {
            output.rgb=lerp(output.rgb,now,coverage);
            destination[id.xy]=output;
            if (coverage==1.) return;
        }
    }
    float3 delta=past-n;
    float travel=magnitude(delta);
    if (travel<.045) return;
    // A vacated silhouette changes both the pixel and its surroundings.
    // A single flickering coverage sample in hair usually changes only the pixel.
    if (abs(fine)<.025) return;
    float support=smoothstep(.30,.80,surrounding/fine);
    if (support==0.) return;
    float3 residual=perceptual(output.rgb)-n;
    float share=dot(residual*delta,float3(.25,.5,.25))/(travel*travel);
    if (share<=.30) return;
    float offAxis=magnitude(residual-share*delta);
    float agreement=1.-smoothstep(.02,.085,offAxis);
    // An alternating 2x2 detail pattern has weak directional support.
    // Keep its subpixel edge reconstruction when adjacent colors alternate.
    float cross=magnitude(perceptual(a)-perceptual(b)-perceptual(c)+perceptual(d));
    float strength=.67*smoothstep(.045,.14,travel)*smoothstep(.30,.82,share)*agreement;
    strength*=support*(1.-.75*smoothstep(.07,.30,cross));
    if (strength>.005) destination[id.xy]=float4(lerp(output.rgb,now,strength),output.a);
}

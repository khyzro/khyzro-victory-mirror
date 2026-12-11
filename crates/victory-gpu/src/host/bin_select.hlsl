// Uses the title shader's existing b0 and original native root signature.
// Word zero selects the diagnostic output. WORD is read without rebinding it.
cbuffer Live : register(b0) { uint4 words[2]; }
[numthreads(1, 1, 1)]
void main() {
    RWByteAddressBuffer output = ResourceDescriptorHeap[words[0].x];
    uint base = words[1][WORD - 4];
    output.Store2(0, uint2(0xb175e1ec, base));
    [unroll] for (uint i = 0; i < 5; ++i)
        output.Store(8 + i * 4, min((base + 32 * i) >> 5, 2097151u));
}

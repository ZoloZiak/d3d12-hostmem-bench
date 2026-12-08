ByteAddressBuffer src : register(t0);
RWByteAddressBuffer outb : register(u0);
cbuffer P : register(b0) { uint a; uint b; uint c; uint d; };

// a = number of 16-byte words, b = total threads (stride)
[numthreads(256, 1, 1)]
void seq_main(uint3 id : SV_DispatchThreadID)
{
    uint acc = 0;
    [loop] for (uint i = id.x; i < a; i += b) {
        uint4 v = src.Load4(i << 4);
        acc += v.x ^ v.y ^ v.z ^ v.w;
    }
    outb.Store(id.x << 2, acc);
}

// Also used, with one group of 64 threads, for the latency pass.
// a = number of 64-byte nodes, b = steps, c = byte offset of this pass's output
[numthreads(64, 1, 1)]
void chase_main(uint3 id : SV_DispatchThreadID)
{
    uint n = (id.x * 2654435761u) % a;
    [loop] for (uint s = 0; s < b; s++) {
        n = src.Load(n << 6);
    }
    outb.Store(c + (id.x << 2), n);
}

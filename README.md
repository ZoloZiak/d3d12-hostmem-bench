# d3d12-hostmem-bench

[![CI](https://github.com/ZoloZiak/d3d12-hostmem-bench/actions/workflows/ci.yml/badge.svg)](https://github.com/ZoloZiak/d3d12-hostmem-bench/actions/workflows/ci.yml)

How much does it cost to let a D3D12 GPU read memory that the CPU owns and keeps writing?

Consoles and Apple Silicon have one memory pool: the CPU writes a buffer and the GPU reads the same bytes. A PC with a discrete GPU has two pools, so anything that runs code written for unified memory on a PC (compatibility layers, emulators, ports) has to decide, for every buffer, how its bytes reach the GPU. This program measures the common answers side by side on whatever GPU it runs on, and probes what opening CPU memory directly as a D3D12 heap does to that memory.

## Strategies

| name | what happens each frame | where the GPU reads |
|---|---|---|
| `full_copy` | memcpy of the whole block into a mirror | system RAM (custom heap, write-back, L0) |
| `mirror_ram` | write watching finds dirty pages; only those are copied into the mirror | system RAM |
| `vram_copy` | dirty pages go into an upload buffer, then the GPU copies them into a DEFAULT buffer | VRAM |
| `rebar` | dirty pages are copied by the CPU straight into a `GPU_UPLOAD` (resizable BAR) buffer | VRAM |
| `inplace` | nothing: the block itself is opened as a heap with `OpenExistingHeapFromAddress` and a buffer is placed on it | the CPU's own pages in system RAM |

All strategies use the same data. The CPU block holds one random cycle through 64-byte nodes. Every frame the CPU rewrites the nodes of a chosen fraction of 64 KiB blocks (`--dirty`), then the GPU runs three compute passes over what it was given:

- `seq`: a streaming read of the block (bandwidth; `--read-fraction` limits it to the first part),
- `chase`: 4096 parallel chains of dependent loads through the nodes (random-access throughput, the pattern of shaders that walk descriptor records or linked structures),
- `lat`: 64 chains of dependent loads (the latency of one dependent load).

The results of `chase` and `lat` are checked against the CPU's own walk of the same chains, so a strategy that hands the GPU stale or wrong bytes shows `FAILED` and the program exits with code 3.

Strategies run **in turn, frame by frame** (the order rotates every frame). On laptops, clocks drift with heat; alternating spreads that drift over all strategies instead of punishing the ones that run last.

## Probes

Before measuring, the program reports whether the adapter is UMA, whether `GPU_UPLOAD` heaps (ReBAR) are supported, and then, for four kinds of 64 MiB CPU memory:

| kind | how it is made |
|---|---|
| `plain` | `VirtualAlloc` |
| `write-watched` | `VirtualAlloc` with `MEM_WRITE_WATCH` |
| `section view` | pagefile-backed `CreateFileMapping` + `MapViewOfFile` |
| `placeholder view` | `VirtualAlloc2` placeholder + `MapViewOfFile3` with `MEM_REPLACE_PLACEHOLDER` |

it checks:

- `OpenExistingHeapFromAddress` on the whole range (time, working-set and pagefile change),
- `ID3D12Device13::OpenExistingHeapFromAddress1` on 1 MiB inside the range,
- a buffer placed on the opened heap: **GPU reads CPU bytes** (CPU writes, GPU copies out, compare) and **CPU reads GPU writes** (GPU copies in, CPU reads through its own pointer),
- what still works on the pages while the heap is open: `VirtualProtect`, `VirtualFree(MEM_DECOMMIT)`,
- releasing the memory (`VirtualFree`/`UnmapViewOfFile`) after the heap is gone.

## Run it

Download the zip from [Releases](https://github.com/ZoloZiak/d3d12-hostmem-bench/releases), unpack it and double-click `run-benchmark.cmd`, or run from a terminal:

```
d3d12-hostmem-bench.exe --list
d3d12-hostmem-bench.exe
```

A run with default options takes two to five minutes. Requires Windows 10 (1803 or newer) or Windows 11 and a D3D12 GPU; nothing to install.

To build from source instead (Rust with the MSVC toolchain):

```
cargo build --release
target\release\d3d12-hostmem-bench.exe
```

Options:

```
--size-mib N        size of the CPU block (default 256, max 2048)
--frames N          measured frames per case (default 20)
--warmup N          unmeasured frames per case (default 3)
--dirty a,b,..      fractions of 64 KiB blocks written per frame (default 0,0.01,0.1,0.5,1)
--strategies a,b,.. subset of full_copy,mirror_ram,vram_copy,rebar,inplace
--read-fraction F   share of the block the seq pass reads (default 1)
--chase-threads N   parallel pointer chains of the chase pass (default 4096)
--chase-steps N     dependent loads per chain of the chase pass (default 512)
--lat-steps N       dependent loads per chain of the lat pass (default 256)
--adapter N         DXGI adapter index (default: first hardware adapter)
--warp              use the software adapter (WARP); for testing, not for numbers
--out DIR           where results go (default results)
--version           print the version
```

All strategies are kept in memory at once: with the default 256 MiB that is about 2.5 GiB of RAM plus up to 512 MiB of VRAM. Use `--size-mib 128` on machines with little memory.

Results are written to `results/<adapter>_<time>.md` (system info, probes and a table) and `.csv`. Close games and browsers while it runs; numbers are medians, the p90 column shows how noisy the run was. The exit code is 0 on success, 1 on an error and 3 when any case failed verification (results are still written).

## Reading the table

- **CPU sync ms**: what the CPU spends per frame making the GPU's copy current (write-watch query plus memcpy). `inplace` is zero by construction.
- **GPU copy ms**: time the GPU spends on copies before it can read (`vram_copy` only).
- **seq GB/s**, **chase M loads/s**, **lat ns**: how fast the GPU reads where each strategy put the data. On a discrete GPU this is where VRAM and system RAM differ; on UMA they should match.
- **frame ms**: CPU sync plus the GPU's whole submission, wall clock.
- **synced MiB**: bytes the strategy copied per frame. **extra MiB**: memory a strategy needs on top of the CPU block itself.

## First results: Intel UHD Graphics (i7-10610U, UMA)

Full run: [`data/intel-uhd-graphics_i7-10610u`](data/intel-uhd-graphics_i7-10610u). 256 MiB block, medians of 20 frames:

| strategy | dirty | CPU sync ms | GPU copy ms | seq GB/s | chase M loads/s | lat ns | frame ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| full_copy | 10% | 32.36 | 0 | 19.8 | 75.9 | 1104 | 74.6 |
| mirror_ram | 10% | 6.43 | 0 | 19.1 | 78.0 | 998 | 48.1 |
| vram_copy | 10% | 5.80 | 6.63 | 19.6 | 72.8 | 1066 | 56.7 |
| rebar | 10% | 5.57 | 0 | 18.3 | 75.7 | 1064 | 49.0 |
| inplace | 10% | 0 | 0 | 18.9 | 73.7 | 1113 | 43.4 |
| mirror_ram | 50% | 19.88 | 0 | 18.7 | 60.4 | 1414 | 72.1 |
| vram_copy | 50% | 20.39 | 48.50 | 17.8 | 56.2 | 1381 | 125.0 |
| inplace | 50% | 0 | 0 | 19.1 | 60.0 | 1394 | 50.2 |
| mirror_ram | 100% | 34.50 | 0 | 18.9 | 65.6 | 1311 | 82.6 |
| vram_copy | 100% | 33.12 | 62.87 | 16.4 | 60.8 | 1295 | 148.5 |
| inplace | 100% | 0 | 0 | 19.1 | 59.1 | 1341 | 50.2 |

What this machine shows:

1. On UMA the GPU reads equally fast wherever the data lives: seq 16-20 GB/s, chase 56-79 M loads/s and about 1-1.5 µs per dependent load for every strategy. Every copy is overhead; `inplace` keeps the GPU speed and drops the CPU sync to zero.
2. Asking what changed is cheap when little changed: about 0.8 ms per frame over 256 MiB of write-watched memory with nothing written. The copy cost then grows with the dirty share; at half the block `mirror_ram` comes close to a full copy, and with everything dirty it costs more than one.
3. `vram_copy` pays twice on UMA: the CPU copy into the upload buffer and a GPU copy of the same bytes within the same RAM.
4. Opening CPU memory as a heap works for all four kinds, including pagefile-backed section views and views mapped into placeholders, for the whole range and for part of it, and the data is coherent both ways.
5. **While a heap is open over the pages, `VirtualProtect` and `VirtualFree(MEM_DECOMMIT)` on them fail** with `ERROR_INVALID_PARAMETER`. Dirty tracking with read-only guard pages, and decommitting, cannot be used on memory that is placed in place; write watching keeps working. After the heap is released, the memory can be freed or unmapped normally.

## Discrete GPU: AMD Radeon RX 7900 XTX (24 GiB, ReBAR on)

Full run, contributed by a friend: [`data/amd-radeon-rx-7900-xtx`](data/amd-radeon-rx-7900-xtx). 256 MiB block, medians of 20 frames, GPU reads the whole block every frame:

| strategy | dirty | CPU sync ms | GPU copy ms | seq GB/s | chase M loads/s | lat ns | frame ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| full_copy | 10% | 18.73 | 0 | 3.4 | 24.0 | 3592 | 187.2 |
| mirror_ram | 10% | 3.50 | 0 | 3.4 | 24.1 | 3589 | 172.1 |
| vram_copy | 10% | 3.01 | 8.24 | 921.2 | 7916 | 295 | 12.4 |
| rebar | 10% | 10.63 | 0 | 910.9 | 6844 | 437 | 11.8 |
| inplace | 10% | 0 | 0 | 3.4 | 24.0 | 3630 | 168.4 |
| vram_copy | 100% | 21.85 | 80.44 | 887.7 | 8073 | 282 | 103.8 |
| rebar | 100% | 97.84 | 0 | 904.6 | 6074 | 452 | 99.5 |
| inplace | 100% | 0 | 0 | 3.4 | 24.1 | 3595 | 168.1 |

What this machine shows:

1. **On this run (link at PCIe 1.1, see caveat) data placement dominates and the sync cost is secondary.** Whatever the GPU reads from system RAM (`full_copy`, `mirror_ram`, `inplace`) is read at 3.4 GB/s; from VRAM (`vram_copy`, `rebar`) at about 900 GB/s. That is roughly 270x for sequential reads, 330x for dependent chases and 13x for latency (about 3.6 µs against 0.28 µs per dependent load).
2. So zero-copy `inplace` is the slowest option whenever the GPU reads the data heavily, even though its CPU sync is zero: 168 ms per frame at every dirty share, against 1.6 ms (nothing dirty) to 104 ms (everything dirty) for `vram_copy`. Mirroring in system RAM (`mirror_ram`) does not help either, because the mirror is read over PCIe as well.
3. `rebar` and `vram_copy` are close. `rebar` wins when little is dirty (1.4 against 1.6 ms with nothing dirty), but the CPU writes into VRAM at only about 2.6 GB/s, so its sync cost grows steeply. Memory that was written through the BAR also read slower afterwards: 437-452 ns per dependent load against 282-295 ns for a plain VRAM buffer.
4. The probes pass the same as on the Intel machine: all four memory kinds open as heaps, are coherent both ways, and `VirtualProtect` / `MEM_DECOMMIT` fail under an open heap.

**Caveat that changes how to read all of this:** GPU-Z on this machine showed the link as `PCIe x16 4.0 @ x16 1.1`, i.e. the card supports PCIe 4.0 but the link was at 1.1 speed (about 4 GB/s theoretical). The measured 3.4 GB/s for GPU reads of host memory, and about 3.2 GB/s for the GPU copy engine (256 MiB in 80 ms), match that link, so **this run measured the throttled link, not the architecture.** Treat the host-memory numbers as a lower bound and the 270x / 330x ratios as inflated; at PCIe 4.0 x16 (about 25 GB/s) the gap to VRAM would be several times smaller. What still holds: all probe results, the relative order of the VRAM strategies, and the fact that CPU writes through the BAR are slow. A rerun with the link at full speed is needed (see below). The test also reads the whole block each frame; `--read-fraction` models partial reads, which this run did not use.

## Share your results

Results from NVIDIA and AMD discrete GPUs, desktop and laptop, are what this project needs most. Check that the PCIe link is at full speed while the benchmark runs (GPU-Z, Bus Interface; many cards drop the link to 1.1 at idle and need load to ramp up), then run it with default options and open a [Benchmark result issue](https://github.com/ZoloZiak/d3d12-hostmem-bench/issues/new?template=result.yml) and paste the `.md` file from `results/`. Collected runs go into [`data/`](data), one folder per GPU.

## Notes and limits

- The CPU writes and the GPU reads in the same frame, one after the other. Overlap of CPU and GPU work, which real engines rely on, is not modelled.
- By default the GPU reads the whole block every frame. Real workloads read a fraction; see `--read-fraction`.
- Shaders are compiled with FXC (`cs_5_0`) at start-up; no DXC or Agility SDK is needed.
- `GetProcessMemoryInfo` does not show page pinning by an opened heap; the working-set delta is reported but is expected to be zero for already resident pages.
- The probes use 64 MiB regions. Larger regions, many small heaps and memory under pressure are not covered.

## License

MIT, see [LICENSE](LICENSE).

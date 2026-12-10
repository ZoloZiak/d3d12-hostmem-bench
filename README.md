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

A run with default options takes about three to ten minutes: it first warms the GPU and the PCIe link up for a few seconds, then goes through three read shares (the GPU touches 100%, 10% and 1% of the block per frame) times five dirty shares times the strategies. Requires Windows 10 (1803 or newer) or Windows 11 and a D3D12 GPU; nothing to install.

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
--read-fraction a,b share of the block the GPU touches per frame: the seq pass reads that share and
                    the chase pass runs that share of its steps (default 1,0.1,0.01)
--chase-threads N   parallel pointer chains of the chase pass (default 4096)
--chase-steps N     dependent loads per chain of the chase pass (default 512)
--lat-steps N       dependent loads per chain of the lat pass (default 256)
--adapter N         DXGI adapter index (default: first hardware adapter)
--warp              use the software adapter (WARP); for testing, not for numbers
--out DIR           where results go (default results)
--version           print the version
```

All strategies are kept in memory at once: with the default 256 MiB that is about 2.5 GiB of RAM plus up to 512 MiB of VRAM. Use `--size-mib 128` on machines with little memory.

Results are written to `results/<adapter>_<time>.md` (system info, probes and a table) and `.csv`. The header names the CPU, RAM, display driver and, on discrete GPUs, the PCIe link as Windows reports it (current and maximum, sampled at the start, after warm-up and after each read share). If the link was seen below the card's maximum, or system memory is read at under 6 GB/s while VRAM is far faster, the file ends its header with a `WARNING:` line: such a run measures the throttled link, not the architecture. Close games and browsers while it runs; numbers are medians, the p90 column shows how noisy the run was. The exit code is 0 on success, 1 on an error and 3 when any case failed verification (results are still written).

## Reading the table

- **read**: the share of the block the GPU touches per frame (seq bytes and chase steps scale with it). 100% is the worst case for strategies that leave data in system RAM; real workloads read a part.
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

Full run, contributed by a friend: [`data/amd-radeon-rx-7900-xtx`](data/amd-radeon-rx-7900-xtx). 256 MiB block, medians of 20 frames, GPU reads the whole block every frame. The first attempt ran with the link stuck at PCIe 1.1 (GPU-Z: `x16 4.0 @ x16 1.1`, 3.4 GB/s host reads) and is kept in [`pcie-1.1-throttled`](data/amd-radeon-rx-7900-xtx/pcie-1.1-throttled) as a warning, not as a result. The run below was repeated with the link up: host reads of 25 GB/s match PCIe 4.0 x16 (the link state itself is not recorded in the file yet).

| strategy | dirty | CPU sync ms | GPU copy ms | seq GB/s | chase M loads/s | lat ns | frame ms |
|---|---:|---:|---:|---:|---:|---:|---:|
| full_copy | 10% | 17.38 | 0 | 25.4 | 188 | 994 | 40.4 |
| mirror_ram | 10% | 3.34 | 0 | 25.0 | 189 | 978 | 25.9 |
| vram_copy | 10% | 2.82 | 1.07 | 924.6 | 7821 | 315 | 4.9 |
| rebar | 10% | 3.81 | 0 | 916.7 | 7180 | 400 | 4.8 |
| inplace | 10% | 0 | 0 | 25.5 | 186 | 1096 | 22.5 |
| mirror_ram | 50% | 13.20 | 0 | 25.4 | 186 | 992 | 35.9 |
| vram_copy | 50% | 10.54 | 5.39 | 897.2 | 6886 | 424 | 17.3 |
| rebar | 50% | 15.02 | 0 | 911.1 | 6825 | 441 | 16.2 |
| inplace | 50% | 0 | 0 | 25.5 | 189 | 1139 | 22.2 |
| mirror_ram | 100% | 19.99 | 0 | 25.5 | 188 | 988 | 43.1 |
| vram_copy | 100% | 19.88 | 10.60 | 904.9 | 7576 | 352 | 32.2 |
| rebar | 100% | 29.80 | 0 | 905.7 | 6349 | 444 | 31.3 |
| inplace | 100% | 0 | 0 | 25.1 | 186 | 1154 | 22.7 |

What this machine shows:

1. **GPU reads from system RAM are about 36x slower in sequential bandwidth, 43x in dependent chases and 3.5-4x in latency than reads from VRAM** (25 GB/s against about 900 GB/s; about 1.0-1.3 µs against 0.28 µs per dependent load). On a discrete card the placement of the data matters, unlike on UMA.
2. **`inplace` is flat at about 22.5 ms per frame whatever the dirty share**, because the whole cost is the GPU reading 256 MiB over PCIe (about 10.7 ms sequential plus 11.3 ms chasing). It never pays a sync. `vram_copy` and `rebar` cost 1.3 ms with nothing dirty and grow with the dirty share: 4.8-4.9 ms at 10%, 16-17 ms at 50%, 31-32 ms at 100%. With this read-everything workload they beat `inplace` up to roughly two thirds dirty, and lose beyond that.
3. So whether zero-copy pays depends on how much the GPU reads of each frame's data against how much the CPU writes. This run reads the whole block every frame, the worst case for reading over PCIe. With a smaller `--read-fraction` the `inplace` cost shrinks in proportion; that was not measured here.
4. `mirror_ram` is never better than `inplace` on this card: it reads from system RAM as well and adds the sync on top (26 to 43 ms against 22.5 ms).
5. `rebar` and `vram_copy` are close; `rebar` is slightly ahead at 10-100% dirty (4.8 against 4.9 ms, 31.3 against 32.2 ms) because it skips the GPU copy, but its CPU writes into VRAM are slow at large volumes (29.8 ms for 256 MiB, about 8.6 GB/s). Dependent reads of recently written memory are slower than clean VRAM for both (about 315-450 ns against 281 ns).
6. The probes pass the same as on the Intel machine: all four memory kinds open as heaps, are coherent both ways, and `VirtualProtect` / `MEM_DECOMMIT` fail under an open heap.

One run on one machine, with a frame loop in which the CPU writes and the GPU reads one after the other. Overlap of the two, which real engines rely on, is not modelled.

## Share your results

Results from NVIDIA and AMD discrete GPUs, desktop and laptop, are what this project needs most. Run it once with default options (it warms the link up itself; if the result file still ends its header with a `WARNING:` line about the PCIe link, the card was throttled: check the power plan and the BIOS PCIe speed setting and run it again), then open a [Benchmark result issue](https://github.com/ZoloZiak/d3d12-hostmem-bench/issues/new?template=result.yml) and paste the `.md` file from `results/`. Collected runs go into [`data/`](data), one folder per GPU.

## Notes and limits

- The CPU writes and the GPU reads in the same frame, one after the other. Overlap of CPU and GPU work, which real engines rely on, is not modelled.
- By default the GPU reads the whole block every frame. Real workloads read a fraction; see `--read-fraction`.
- Shaders are compiled with FXC (`cs_5_0`) at start-up; no DXC or Agility SDK is needed.
- `GetProcessMemoryInfo` does not show page pinning by an opened heap; the working-set delta is reported but is expected to be zero for already resident pages.
- The probes use 64 MiB regions. Larger regions, many small heaps and memory under pressure are not covered.

## License

MIT, see [LICENSE](LICENSE).

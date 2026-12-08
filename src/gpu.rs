use windows::core::{s, Interface, PCSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;

use crate::d3d::{committed, compile, heap_type, map};
use crate::R;

pub(crate) const SEQ_GROUP: u32 = 256;
pub(crate) const SEQ_GROUPS: u32 = 1024;
pub(crate) const SEQ_THREADS: u32 = SEQ_GROUP * SEQ_GROUPS;
pub(crate) const CHASE_GROUP: u32 = 64;
/// Threads of the latency pass (one group).
pub(crate) const LAT_THREADS: u32 = CHASE_GROUP;

pub(crate) struct Gpu {
    pub(crate) dev: ID3D12Device,
    pub(crate) queue: ID3D12CommandQueue,
    pub(crate) alloc: ID3D12CommandAllocator,
    pub(crate) list: ID3D12GraphicsCommandList,
    pub(crate) fence: ID3D12Fence,
    pub(crate) fval: u64,
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso_seq: ID3D12PipelineState,
    pub(crate) pso_chase: ID3D12PipelineState,
    pub(crate) qheap: ID3D12QueryHeap,
    pub(crate) ts_rb: ID3D12Resource,
    pub(crate) ts_ptr: *const u64,
    pub(crate) out: ID3D12Resource,
    pub(crate) out_rb: ID3D12Resource,
    pub(crate) out_rb_ptr: *const u32,
    pub(crate) freq: f64,
    pub(crate) chase_threads: u32,
}

impl Gpu {
    pub(crate) fn new(adapter: &IDXGIAdapter1, chase_threads: u32) -> R<Gpu> {
        unsafe {
            let mut dev: Option<ID3D12Device> = None;
            D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &mut dev)?;
            let dev = dev.unwrap();
            let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?;
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
            list.Close()?;
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;

            // Root signature: 4 constants (b0), a raw SRV (t0) and a raw UAV (u0), all root.
            let params = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                            Num32BitValues: 4,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR {
                            ShaderRegister: 0,
                            RegisterSpace: 0,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
            ];
            let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            };
            let mut blob: Option<ID3DBlob> = None;
            D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.unwrap();
            let root: ID3D12RootSignature = dev.CreateRootSignature(
                0,
                std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()),
            )?;

            let make_pso = |entry: PCSTR| -> R<ID3D12PipelineState> {
                let cs = compile(entry)?;
                let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: cs.GetBufferPointer(),
                        BytecodeLength: cs.GetBufferSize(),
                    },
                    NodeMask: 0,
                    CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
                    Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
                };
                Ok(dev.CreateComputePipelineState(&desc)?)
            };
            let pso_seq = make_pso(s!("seq_main"))?;
            let pso_chase = make_pso(s!("chase_main"))?;

            let mut qheap: Option<ID3D12QueryHeap> = None;
            dev.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 8,
                    NodeMask: 0,
                },
                &mut qheap,
            )?;
            let qheap = qheap.unwrap();
            let ts_rb = committed(
                &dev,
                &heap_type(D3D12_HEAP_TYPE_READBACK),
                64,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            let ts_ptr = map(&ts_rb)? as *const u64;
            let out_bytes = (SEQ_THREADS as u64 + chase_threads as u64 + LAT_THREADS as u64) * 4;
            let out = committed(
                &dev,
                &heap_type(D3D12_HEAP_TYPE_DEFAULT),
                out_bytes,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )?;
            let out_rb = committed(
                &dev,
                &heap_type(D3D12_HEAP_TYPE_READBACK),
                (chase_threads as u64 + LAT_THREADS as u64) * 4,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            let out_rb_ptr = map(&out_rb)? as *const u32;
            let freq = queue.GetTimestampFrequency()? as f64;
            Ok(Gpu {
                dev,
                queue,
                alloc,
                list,
                fence,
                fval: 0,
                root,
                pso_seq,
                pso_chase,
                qheap,
                ts_rb,
                ts_ptr,
                out,
                out_rb,
                out_rb_ptr,
                freq,
                chase_threads,
            })
        }
    }

    pub(crate) fn begin(&self) -> R<()> {
        unsafe {
            self.alloc.Reset()?;
            self.list.Reset(&self.alloc, None)?;
        }
        Ok(())
    }

    /// Records and runs one buffer-to-buffer copy, waiting for it to finish.
    pub(crate) fn copy_buffer(
        &mut self,
        dst: &ID3D12Resource,
        dst_off: u64,
        src: &ID3D12Resource,
        src_off: u64,
        bytes: u64,
    ) -> R<()> {
        self.begin()?;
        unsafe { self.list.CopyBufferRegion(dst, dst_off, src, src_off, bytes) };
        self.submit_and_wait()
    }

    pub(crate) fn submit_and_wait(&mut self) -> R<()> {
        unsafe {
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.fval += 1;
            self.queue.Signal(&self.fence, self.fval)?;
            if self.fence.GetCompletedValue() < self.fval {
                // A null event blocks until the value is reached.
                self.fence.SetEventOnCompletion(self.fval, HANDLE::default())?;
            }
        }
        Ok(())
    }
}

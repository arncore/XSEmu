# d3d12_xs coverage

The console's d3d12 interfaces a title can reach and how much of each the Core answers, in the
marked (April 2025 and later) table generation. "Built" slots hold a method of the Core's,
including the shared `IUnknown` and `ID3D12Object` ones; "Trapped" slots hold that slot's named
trap. A trap never fails silently: under `kernel.traps = log` it records `d3d12_xs
<interface>::<method> (slot n)` and returns `E_NOTIMPL`, otherwise it stops the title with that
name. A built method that can't do what it's asked returns its failure through `gpu.log_failures`.

`xs::testing::coverage` builds this table from the live tables and fails when it is stale; run it
with `XSEMU_COVERAGE_UNBUILT=1` and `--nocapture` to list the trapped methods by name.

<!-- table -->
| Interface | Slots | Built | Trapped |
|---|---|---|---|
| `ID3D12Device` | 139 | 94 | 45 |
| `ID3D12CommandQueue` | 38 | 28 | 10 |
| `ID3D12GraphicsCommandList` | 150 | 100 | 50 |
| `ID3D12XboxDmaCommandList` | 34 | 28 | 6 |
| `ID3D12CommandAllocator` | 10 | 10 | 0 |
| `ID3D12Fence` | 13 | 13 | 0 |
| `ID3D12Resource` | 20 | 13 | 7 |
| `ID3D12Heap` | 11 | 9 | 2 |
| `ID3D12DescriptorHeap` | 12 | 12 | 0 |
| `ID3D12RootSignature` | 9 | 8 | 1 |
| `ID3D12PipelineState` | 14 | 14 | 0 |
| `ID3D12QueryHeap` | 8 | 8 | 0 |
| `ID3D12CommandSignature` | 8 | 8 | 0 |
| `ID3D10Blob` | 5 | 5 | 0 |
| `ID3D12RootSignatureDeserializer` | 4 | 4 | 0 |
| `ID3D12VersionedRootSignatureDeserializer` | 5 | 5 | 0 |
| `IDXGIDevice` | 17 | 15 | 2 |
| `IDXGIAdapter` | 12 | 12 | 0 |
| `IDXGIOutput` | 22 | 14 | 8 |
| `IDXGIFactory` | 25 | 13 | 12 |

`d3d12_xs` exports the kernel binds: 6 functions and 64 IIDs.
<!-- table -->

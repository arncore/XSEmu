#include "HardwareInfo.h"

#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QPointer>
#include <QThreadPool>
#include <QTextStream>

#ifdef Q_OS_WIN
#include <windows.h>
#include <dxgi.h>
#include <d3d12.h>
#endif

#ifdef Q_OS_LINUX
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>

#include <dlfcn.h>

#include <vector>
#endif

namespace {

#ifndef Q_OS_WIN
quint64 meminfoKb(const char* field)
{
    QFile f(QStringLiteral("/proc/meminfo"));
    if (!f.open(QIODevice::ReadOnly | QIODevice::Text))
        return 0;
    const QByteArray want = QByteArray(field) + ':';
    // procfs reports a size of 0, so read it whole instead of testing atEnd()
    for (const QByteArray& line : f.readAll().split('\n')) {
        if (line.startsWith(want)) {
            const QList<QByteArray> parts = line.mid(want.size()).simplified().split(' ');
            return parts.isEmpty() ? 0 : parts.first().toULongLong();
        }
    }
    return 0;
}

QString readTrimmed(const QString& path)
{
    QFile f(path);
    if (!f.open(QIODevice::ReadOnly))
        return {};
    return QString::fromUtf8(f.readAll()).trimmed();
}
#endif

#ifdef Q_OS_WIN
// Ask the selected adapter once. Leave each feature unknown if its query fails. The layouts
// follow the public DirectX-Headers d3d12.h (MIT) so older Windows SDKs can build this too.
void askGpuFeatures(IDXGIAdapter1* adapter, HardwareInfo& hw)
{
    constexpr auto kOptions7 = static_cast<D3D12_FEATURE>(32); // D3D12_FEATURE_D3D12_OPTIONS7
    struct Options7 {
        UINT meshShaderTier;
        UINT samplerFeedbackTier;
    };
    constexpr auto kOptions16 = static_cast<D3D12_FEATURE>(45); // D3D12_FEATURE_D3D12_OPTIONS16
    struct Options16 {
        BOOL dynamicDepthBiasSupported;
        BOOL gpuUploadHeapSupported;
    };
    const HMODULE d3d12 = LoadLibraryW(L"d3d12.dll");
    if (!d3d12)
        return;
    using CreateDevice = HRESULT(WINAPI*)(IUnknown*, D3D_FEATURE_LEVEL, REFIID, void**);
    if (const auto create = reinterpret_cast<CreateDevice>(reinterpret_cast<void*>(GetProcAddress(d3d12, "D3D12CreateDevice")))) {
        ID3D12Device* device = nullptr;
        if (SUCCEEDED(create(adapter, D3D_FEATURE_LEVEL_11_0, __uuidof(ID3D12Device), reinterpret_cast<void**>(&device))) && device) {
            Options7 tiers{};
            if (SUCCEEDED(device->CheckFeatureSupport(kOptions7, &tiers, sizeof(tiers))))
                hw.meshShaders = tiers.meshShaderTier != 0; // D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
            if (hw.gpuVendorId == 0x10DE) {
                Options16 options{};
                if (SUCCEEDED(device->CheckFeatureSupport(kOptions16, &options, sizeof(options))))
                    hw.gpuUploadHeaps = options.gpuUploadHeapSupported ? GpuUploadHeaps::Supported : GpuUploadHeaps::Unsupported;
            }
            device->Release();
        }
    }
    FreeLibrary(d3d12);
}
#endif

}

quint64 HardwareInfo::availableRam()
{
#ifdef Q_OS_WIN
    MEMORYSTATUSEX m{};
    m.dwLength = sizeof(m);
    return GlobalMemoryStatusEx(&m) ? m.ullAvailPhys : 0;
#else
    return meminfoKb("MemAvailable") * 1024ULL;
#endif
}

HardwareInfo HardwareInfo::read()
{
    HardwareInfo hw;
#ifdef Q_OS_WIN
    MEMORYSTATUSEX m{};
    m.dwLength = sizeof(m);
    if (GlobalMemoryStatusEx(&m)) {
        hw.totalRamBytes = m.ullTotalPhys;
        hw.availableRamBytes = m.ullAvailPhys;
    }
    IDXGIFactory1* factory = nullptr;
    if (SUCCEEDED(CreateDXGIFactory1(__uuidof(IDXGIFactory1), reinterpret_cast<void**>(&factory))) && factory) {
        IDXGIAdapter1* adapter = nullptr;
        UINT chosen = UINT(-1);
        for (UINT i = 0; factory->EnumAdapters1(i, &adapter) != DXGI_ERROR_NOT_FOUND; ++i) {
            DXGI_ADAPTER_DESC1 desc{};
            const bool ok = SUCCEEDED(adapter->GetDesc1(&desc));
            adapter->Release();
            if (!ok || (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE))
                continue;
            // the adapter with the most dedicated memory: the one "auto" picks on a hybrid laptop
            if (desc.DedicatedVideoMemory > hw.dedicatedVramBytes || hw.gpuName.isEmpty()) {
                hw.gpuName = QString::fromWCharArray(desc.Description).trimmed();
                hw.dedicatedVramBytes = desc.DedicatedVideoMemory;
                hw.gpuVendorId = desc.VendorId;
                chosen = i;
            }
        }
        // A stand-in GPU must not inherit the real adapter's capabilities.
        if (chosen != UINT(-1) && qEnvironmentVariableIsEmpty("XSEMU_GPU") && SUCCEEDED(factory->EnumAdapters1(chosen, &adapter))) {
            askGpuFeatures(adapter, hw);
            adapter->Release();
        }
        factory->Release();
    }
#else
    hw.totalRamBytes = meminfoKb("MemTotal") * 1024ULL;
    hw.availableRamBytes = meminfoKb("MemAvailable") * 1024ULL;
#ifdef Q_OS_LINUX
    if (const auto gpu = VulkanGpus::pick(VulkanGpus::list(QStringLiteral("libvulkan.so.1")))) {
        hw.gpuName = gpu->name;
        hw.gpuVendorId = gpu->vendorId;
        hw.dedicatedVramBytes = gpu->deviceLocalBytes;
    }
#endif
    const QDir drm(QStringLiteral("/sys/class/drm"));
    for (const QString& card : drm.entryList({QStringLiteral("card?")}, QDir::Dirs | QDir::System)) {
        const QString dev = drm.filePath(card + QStringLiteral("/device"));
        const QString vram = readTrimmed(dev + QStringLiteral("/mem_info_vram_total"));
        const QString product = readTrimmed(dev + QStringLiteral("/product_name"));
        const QString vendor = readTrimmed(dev + QStringLiteral("/vendor"));
        const QString device = readTrimmed(dev + QStringLiteral("/device"));
        if (vendor.isEmpty() || hw.gpuVendorId != 0)
            continue;
        if (!product.isEmpty())
            hw.gpuName = product;
        else
            hw.gpuName = QStringLiteral("GPU %1:%2").arg(vendor.mid(2), device.mid(2));
        hw.dedicatedVramBytes = vram.toULongLong();
        hw.gpuVendorId = vendor.toUInt(nullptr, 16);
        break;
    }
#endif
    // XSEMU_GPU="10de:NVIDIA GPU (sample)" stands in for this PC's GPU (screenshot fixtures, tests);
    // a third field in GB says how much VRAM it has ("10de:NVIDIA GeForce GTX 1650:4").
    const QString stand = qEnvironmentVariable("XSEMU_GPU");
    if (!stand.isEmpty()) {
        hw.gpuVendorId = stand.section(QLatin1Char(':'), 0, 0).toUInt(nullptr, 16);
        hw.gpuName = stand.section(QLatin1Char(':'), 1, 1);
        const QString vramGb = stand.section(QLatin1Char(':'), 2);
        if (!vramGb.isEmpty())
            hw.dedicatedVramBytes = vramGb.toULongLong() * 1024ULL * 1024 * 1024;
    }
    const QString heaps = qEnvironmentVariable("XSEMU_GPU_UPLOAD_HEAPS");
    if (!heaps.isEmpty())
        hw.gpuUploadHeaps = heaps == QLatin1String("1") ? GpuUploadHeaps::Supported : GpuUploadHeaps::Unsupported;
    return hw;
}

#ifdef Q_OS_LINUX
QList<VulkanGpus::Gpu> VulkanGpus::list(const QString& library)
{
    QList<Gpu> out;
    // never closed: some drivers' loaders do not survive being unloaded
    void* lib = dlopen(QFile::encodeName(library).constData(), RTLD_NOW | RTLD_LOCAL);
    if (!lib)
        return out;
    const auto getProc = reinterpret_cast<PFN_vkGetInstanceProcAddr>(dlsym(lib, "vkGetInstanceProcAddr"));
    if (!getProc)
        return out;
    const auto create = reinterpret_cast<PFN_vkCreateInstance>(getProc(VK_NULL_HANDLE, "vkCreateInstance"));
    VkApplicationInfo app{};
    app.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO;
    app.pApplicationName = "XSEmu Launcher";
    app.apiVersion = VK_API_VERSION_1_0;
    VkInstanceCreateInfo info{};
    info.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
    info.pApplicationInfo = &app;
    VkInstance instance = VK_NULL_HANDLE;
    if (!create || create(&info, nullptr, &instance) != VK_SUCCESS)
        return out;
    const auto destroy = reinterpret_cast<PFN_vkDestroyInstance>(getProc(instance, "vkDestroyInstance"));
    const auto enumerate = reinterpret_cast<PFN_vkEnumeratePhysicalDevices>(getProc(instance, "vkEnumeratePhysicalDevices"));
    const auto properties = reinterpret_cast<PFN_vkGetPhysicalDeviceProperties>(getProc(instance, "vkGetPhysicalDeviceProperties"));
    const auto memory = reinterpret_cast<PFN_vkGetPhysicalDeviceMemoryProperties>(getProc(instance, "vkGetPhysicalDeviceMemoryProperties"));
    // the whole list or none: a device that appears between the two calls makes the second VK_INCOMPLETE
    std::vector<VkPhysicalDevice> devices;
    VkResult listed = VK_INCOMPLETE;
    for (int attempt = 0; enumerate && properties && memory && listed == VK_INCOMPLETE && attempt < 3; ++attempt) {
        uint32_t count = 0;
        if (enumerate(instance, &count, nullptr) != VK_SUCCESS || count == 0)
            break;
        devices.resize(count);
        listed = enumerate(instance, &count, devices.data());
        devices.resize(count);
    }
    if (listed == VK_SUCCESS) {
        for (VkPhysicalDevice device : devices) {
            VkPhysicalDeviceProperties p{};
            properties(device, &p);
            VkPhysicalDeviceMemoryProperties m{};
            memory(device, &m);
            Gpu gpu;
            gpu.name = QString::fromUtf8(p.deviceName, int(qstrnlen(p.deviceName, VK_MAX_PHYSICAL_DEVICE_NAME_SIZE)));
            gpu.vendorId = p.vendorID;
            switch (p.deviceType) {
            case VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: gpu.type = Type::Integrated; break;
            case VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: gpu.type = Type::Discrete; break;
            case VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU: gpu.type = Type::Virtual; break;
            case VK_PHYSICAL_DEVICE_TYPE_CPU: gpu.type = Type::Cpu; break;
            default: gpu.type = Type::Other; break;
            }
            for (uint32_t h = 0; h < qMin<uint32_t>(m.memoryHeapCount, VK_MAX_MEMORY_HEAPS); ++h) {
                if (m.memoryHeaps[h].flags & VK_MEMORY_HEAP_DEVICE_LOCAL_BIT)
                    gpu.deviceLocalBytes = qMax<quint64>(gpu.deviceLocalBytes, m.memoryHeaps[h].size);
            }
            out << gpu;
        }
    }
    if (destroy)
        destroy(instance, nullptr);
    return out;
}

std::optional<VulkanGpus::Gpu> VulkanGpus::pick(const QList<Gpu>& gpus)
{
    const auto rank = [](Type t) {
        switch (t) {
        case Type::Discrete: return 3;
        case Type::Integrated: return 2;
        case Type::Virtual:
        case Type::Other: return 1;
        case Type::Cpu: break;
        }
        return 0;
    };
    std::optional<Gpu> best;
    for (const Gpu& gpu : gpus) {
        if (rank(gpu.type) == 0)
            continue;
        if (!best || rank(gpu.type) > rank(best->type) || (rank(gpu.type) == rank(best->type) && gpu.deviceLocalBytes > best->deviceLocalBytes))
            best = gpu;
    }
    return best;
}
#endif

HardwareMonitor::HardwareMonitor(QObject* parent)
    : QObject(parent)
{
    const QPointer<HardwareMonitor> self = this;
    QThreadPool::globalInstance()->start([self] {
        const HardwareInfo hw = HardwareInfo::read();
        QMetaObject::invokeMethod(qApp, [self, hw] {
            if (!self)
                return;
            self->m_info = hw;
            self->m_ready = true;
            emit self->changed();
        });
    });
}

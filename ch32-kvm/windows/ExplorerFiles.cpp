// Serves virtual files to Explorer. USB and clipboard state remain owned by Rust.
#ifndef UNICODE
#define UNICODE
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include "ExplorerFiles.hpp"
#include "ExplorerFileRules.hpp"
#include <windows.h>
#include <shlobj.h>
#include <shldisp.h>
#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <cstddef>
#include <cstring>
#include <limits>
#include <memory>
#include <mutex>
#include <new>
#include <set>
#include <string>
#include <thread>
#include <vector>

namespace {
struct Context {
    explicit Context(WkExplorerSource callbacks) : api(callbacks) {}
    ~Context() {
        if (api.release)
            api.release(api.ctx);
    }
    WkExplorerSource api;
};
struct Transfer {
    explicit Transfer(std::shared_ptr<Context> ctx)
        : owner(std::move(ctx)), stopped(CreateEventW(nullptr, TRUE, FALSE, nullptr)) {}
    ~Transfer() {
        if (stopped)
            CloseHandle(stopped);
    }
    void cancel() {
        if (!cancelled.exchange(true)) {
            SetEvent(stopped);
            owner->api.cancel(owner->api.ctx);
        }
    }
    bool wait() const {
        // Explorer may call Read through the publishing apartment. Dispatch
        // cancellation, shutdown and a newer publication while waiting.
        DWORD slot = 0;
        HRESULT hr = CoWaitForMultipleHandles(COWAIT_DISPATCH_CALLS | COWAIT_DISPATCH_WINDOW_MESSAGES,
                                              16, 1, &stopped, &slot);
        if (FAILED(hr) && hr != RPC_S_CALLPENDING)
            WaitForSingleObject(stopped, 16);
        return !cancelled.load();
    }
    std::shared_ptr<Context> owner;
    mutable HANDLE stopped;
    std::atomic_bool cancelled{false};
};
struct Entry {
    std::wstring name;
    uint64_t size, base;
    bool directory;
};

struct CaseLess {
    bool operator()(const std::wstring &a, const std::wstring &b) const {
        return CompareStringOrdinal(a.c_str(), int(a.size()), b.c_str(), int(b.size()), TRUE) ==
               CSTR_LESS_THAN;
    }
};
struct ReadStream final : IStream {
    ReadStream(std::shared_ptr<Transfer> s, uint64_t base, uint64_t size, uint64_t position = 0)
        : source(std::move(s)), base(base), size(size), pos(position) {}
    STDMETHODIMP QueryInterface(REFIID id, void **pp) override {
        if (!pp)
            return E_POINTER;
        *pp = nullptr;
        if (id != IID_IUnknown && id != IID_IStream && id != IID_ISequentialStream)
            return E_NOINTERFACE;
        *pp = static_cast<IStream *>(this);
        AddRef();
        return S_OK;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return ++refs; }
    STDMETHODIMP_(ULONG) Release() override {
        ULONG n = --refs;
        if (!n)
            delete this;
        return n;
    }
    STDMETHODIMP Read(void *out, ULONG amount, ULONG *done) override {
        if (done)
            *done = 0;
        if (amount && !out)
            return STG_E_INVALIDPOINTER;
        std::unique_lock<std::mutex> guard(cursor, std::try_to_lock);
        if (!guard)
            return STG_E_LOCKVIOLATION;
        if (source->cancelled.load())
            return E_ABORT;
        ULONG used = 0;
        while (used < amount && pos < size) {
            if (source->cancelled.load())
                return E_ABORT;
            const uint32_t n = uint32_t(std::min<uint64_t>({amount - used, size - pos, 65536}));
            uint32_t received = 0;
            HRESULT hr = source->owner->api.read(source->owner->api.ctx, base + pos,
                                                 static_cast<BYTE *>(out) + used, n, &received);
            if (hr == E_PENDING) {
                if (received)
                    return STG_E_READFAULT;
                if (!source->wait())
                    return E_ABORT;
                continue;
            }
            if (FAILED(hr))
                return hr;
            if (!received || received > n)
                return STG_E_READFAULT;
            pos += received;
            used += received;
            if (done)
                *done = used;
        }
        return used == amount ? S_OK : S_FALSE;
    }
    STDMETHODIMP Seek(LARGE_INTEGER distance, DWORD origin, ULARGE_INTEGER *result) override {
        std::unique_lock<std::mutex> guard(cursor, std::try_to_lock);
        if (!guard)
            return STG_E_LOCKVIOLATION;
        uint64_t start = 0;
        if (origin == STREAM_SEEK_CUR)
            start = pos;
        else if (origin == STREAM_SEEK_END)
            start = size;
        else if (origin != STREAM_SEEK_SET)
            return STG_E_INVALIDFUNCTION;
        if (!wk::explorer::seekOffset(start, distance.QuadPart, pos))
            return STG_E_INVALIDFUNCTION;
        if (result)
            result->QuadPart = pos;
        return S_OK;
    }
    STDMETHODIMP Stat(STATSTG *st, DWORD) override {
        if (!st)
            return STG_E_INVALIDPOINTER;
        *st = {};
        st->type = STGTY_STREAM;
        st->cbSize.QuadPart = size;
        st->grfMode = STGM_READ;
        return S_OK;
    }
    STDMETHODIMP Clone(IStream **copy) override {
        if (!copy)
            return E_POINTER;
        *copy = nullptr;
        std::unique_lock<std::mutex> guard(cursor, std::try_to_lock);
        if (!guard)
            return STG_E_LOCKVIOLATION;
        *copy = new (std::nothrow) ReadStream(source, base, size, pos);
        return *copy ? S_OK : E_OUTOFMEMORY;
    }
    STDMETHODIMP CopyTo(IStream *dest, ULARGE_INTEGER amount, ULARGE_INTEGER *read,
                        ULARGE_INTEGER *written) override {
        if (read)
            read->QuadPart = 0;
        if (written)
            written->QuadPart = 0;
        if (!dest)
            return STG_E_INVALIDPOINTER;
        BYTE buf[16384];
        while (amount.QuadPart) {
            ULONG n = 0, m = 0;
            HRESULT hr = Read(buf, ULONG(std::min<uint64_t>(sizeof(buf), amount.QuadPart)), &n);
            if (read)
                read->QuadPart += n;
            if (FAILED(hr))
                return hr;
            if (n) {
                HRESULT w = dest->Write(buf, n, &m);
                if (written)
                    written->QuadPart += m;
                if (FAILED(w))
                    return w;
                if (m != n)
                    return STG_E_MEDIUMFULL;
            }
            if (hr == S_FALSE)
                return S_FALSE;
            amount.QuadPart -= n;
        }
        return S_OK;
    }
    STDMETHODIMP Write(const void *, ULONG, ULONG *) override { return STG_E_ACCESSDENIED; }
    STDMETHODIMP SetSize(ULARGE_INTEGER) override { return STG_E_ACCESSDENIED; }
    STDMETHODIMP Commit(DWORD) override { return S_OK; }
    STDMETHODIMP Revert() override { return STG_E_INVALIDFUNCTION; }
    STDMETHODIMP LockRegion(ULARGE_INTEGER, ULARGE_INTEGER, DWORD) override {
        return STG_E_INVALIDFUNCTION;
    }
    STDMETHODIMP UnlockRegion(ULARGE_INTEGER, ULARGE_INTEGER, DWORD) override {
        return STG_E_INVALIDFUNCTION;
    }
    std::atomic<ULONG> refs{1};
    std::shared_ptr<Transfer> source;
    const uint64_t base, size;
    uint64_t pos;
    std::mutex cursor;
};

struct Formats {
    CLIPFORMAT descriptor = CLIPFORMAT(RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW));
    CLIPFORMAT contents = CLIPFORMAT(RegisterClipboardFormatW(CFSTR_FILECONTENTS));
    CLIPFORMAT preferred = CLIPFORMAT(RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT));
    CLIPFORMAT performed = CLIPFORMAT(RegisterClipboardFormatW(CFSTR_PERFORMEDDROPEFFECT));
    CLIPFORMAT pasted = CLIPFORMAT(RegisterClipboardFormatW(CFSTR_PASTESUCCEEDED));
    bool valid() const { return descriptor && contents && preferred; }
};
class Data final : public IDataObject, public IDataObjectAsyncCapability {
  public:
    Data(std::shared_ptr<Transfer> s, std::vector<Entry> entries)
        : source(std::move(s)), files(std::move(entries)) {}
    void cancel() { source->cancel(); }
    STDMETHODIMP QueryInterface(REFIID id, void **pp) override {
        if (!pp)
            return E_POINTER;
        *pp = nullptr;
        if (id == IID_IUnknown || id == IID_IDataObject)
            *pp = static_cast<IDataObject *>(this);
        else if (id == IID_IDataObjectAsyncCapability)
            *pp = static_cast<IDataObjectAsyncCapability *>(this);
        else
            return E_NOINTERFACE;
        AddRef();
        return S_OK;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return ++refs; }
    STDMETHODIMP_(ULONG) Release() override {
        ULONG n = --refs;
        if (!n)
            delete this;
        return n;
    }
    STDMETHODIMP QueryGetData(FORMATETC *f) override {
        if (!f)
            return E_POINTER;
        if (f->dwAspect != DVASPECT_CONTENT)
            return DV_E_DVASPECT;
        if (f->ptd)
            return DV_E_DVTARGETDEVICE;
        if (f->cfFormat == formats.contents) {
            if (!(f->tymed & TYMED_ISTREAM))
                return DV_E_TYMED;
            // Some consumers probe the enumerated (-1) format before asking
            // GetData for the zero-based FILEDESCRIPTORW they actually want.
            if (f->lindex != -1 && (f->lindex < 0 || size_t(f->lindex) >= files.size()))
                return DV_E_LINDEX;
        } else if (f->cfFormat == formats.preferred || f->cfFormat == formats.descriptor) {
            if (f->lindex != -1)
                return DV_E_LINDEX;
            if (!(f->tymed & TYMED_HGLOBAL))
                return DV_E_TYMED;
        } else
            return DV_E_FORMATETC;
        return S_OK;
    }
    STDMETHODIMP GetData(FORMATETC *f, STGMEDIUM *m) override {
        if (!m)
            return E_POINTER;
        *m = {};
        HRESULT hr = QueryGetData(f);
        if (FAILED(hr))
            return hr;
        if (source->cancelled.load())
            return E_ABORT;
        if (f->cfFormat == formats.contents) {
            if (f->lindex < 0)
                return DV_E_LINDEX;
            const auto &e = files[f->lindex];
            auto stream = new (std::nothrow) ReadStream(source, e.base, e.size);
            if (!stream)
                return E_OUTOFMEMORY;
            m->tymed = TYMED_ISTREAM;
            m->pstm = stream;
            return S_OK;
        }
        const bool descriptor = f->cfFormat == formats.descriptor;
        const size_t bytes =
            descriptor ? offsetof(FILEGROUPDESCRIPTORW, fgd) + files.size() * sizeof(FILEDESCRIPTORW)
                       : sizeof(DWORD);
        HGLOBAL mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes);
        if (!mem)
            return E_OUTOFMEMORY;
        void *p = GlobalLock(mem);
        if (!p) {
            GlobalFree(mem);
            return E_OUTOFMEMORY;
        }
        if (descriptor) {
            auto group = static_cast<FILEGROUPDESCRIPTORW *>(p);
            group->cItems = UINT(files.size());
            for (size_t i = 0; i < files.size(); ++i) {
                const auto &e = files[i];
                auto &d = group->fgd[i];
                d.dwFlags = FD_UNICODE | FD_ATTRIBUTES | FD_PROGRESSUI;
                d.dwFileAttributes = e.directory ? FILE_ATTRIBUTE_DIRECTORY : FILE_ATTRIBUTE_NORMAL;
                if (!e.directory) {
                    d.dwFlags |= FD_FILESIZE;
                    d.nFileSizeLow = DWORD(e.size);
                    d.nFileSizeHigh = DWORD(e.size >> 32);
                }
                std::copy(e.name.begin(), e.name.end(), d.cFileName);
            }
        } else
            *static_cast<DWORD *>(p) = DROPEFFECT_COPY;
        GlobalUnlock(mem);
        m->tymed = TYMED_HGLOBAL;
        m->hGlobal = mem;
        return S_OK;
    }
    STDMETHODIMP EnumFormatEtc(DWORD dir, IEnumFORMATETC **out) override {
        if (!out)
            return E_POINTER;
        *out = nullptr;
        if (dir == DATADIR_SET) {
            FORMATETC status[] = {{formats.performed, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL},
                                  {formats.pasted, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL}};
            return SHCreateStdEnumFmtEtc(2, status, out);
        }
        if (dir != DATADIR_GET)
            return E_NOTIMPL;
        FORMATETC f[] = {{formats.descriptor, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL},
                         {formats.contents, nullptr, DVASPECT_CONTENT, -1, TYMED_ISTREAM},
                         {formats.preferred, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL}};
        return SHCreateStdEnumFmtEtc(3, f, out);
    }
    STDMETHODIMP SetAsyncMode(BOOL enabled) override {
        async = enabled != FALSE;
        return S_OK;
    }
    STDMETHODIMP GetAsyncMode(BOOL *out) override {
        if (!out)
            return E_POINTER;
        *out = async;
        return S_OK;
    }
    STDMETHODIMP StartOperation(IBindCtx *) override {
        inOperation = true;
        return S_OK;
    }
    STDMETHODIMP InOperation(BOOL *out) override {
        if (!out)
            return E_POINTER;
        *out = inOperation;
        return S_OK;
    }
    STDMETHODIMP EndOperation(HRESULT hr, IBindCtx *, DWORD effect) override {
        inOperation = false;
        if (FAILED(hr) || effect == DROPEFFECT_NONE)
            cancel();
        return S_OK;
    }
    STDMETHODIMP GetDataHere(FORMATETC *, STGMEDIUM *) override { return E_NOTIMPL; }
    STDMETHODIMP GetCanonicalFormatEtc(FORMATETC *, FORMATETC *f) override {
        if (!f)
            return E_POINTER;
        f->ptd = nullptr;
        return E_NOTIMPL;
    }
    STDMETHODIMP SetData(FORMATETC *f, STGMEDIUM *m, BOOL take) override {
        if (!f || !m)
            return E_POINTER;
        if (f->cfFormat != formats.pasted && f->cfFormat != formats.performed)
            return DV_E_FORMATETC;
        if (f->dwAspect != DVASPECT_CONTENT || f->lindex != -1)
            return DV_E_FORMATETC;
        if (!(f->tymed & TYMED_HGLOBAL) || m->tymed != TYMED_HGLOBAL ||
            GlobalSize(m->hGlobal) < sizeof(DWORD))
            return DV_E_TYMED;
        auto data = static_cast<const DWORD *>(GlobalLock(m->hGlobal));
        if (!data)
            return STG_E_READFAULT;
        DWORD effect = *data;
        GlobalUnlock(m->hGlobal);
        // A logical move reported by a consumer never deletes the source.
        if (f->cfFormat == formats.pasted && effect == DROPEFFECT_NONE)
            cancel();
        if (take)
            ReleaseStgMedium(m);
        return S_OK;
    }
    STDMETHODIMP DAdvise(FORMATETC *, DWORD, IAdviseSink *, DWORD *) override {
        return OLE_E_ADVISENOTSUPPORTED;
    }
    STDMETHODIMP DUnadvise(DWORD) override { return OLE_E_ADVISENOTSUPPORTED; }
    STDMETHODIMP EnumDAdvise(IEnumSTATDATA **) override { return OLE_E_ADVISENOTSUPPORTED; }
    const Formats formats;

  private:
    std::atomic<ULONG> refs{1};
    std::shared_ptr<Transfer> source;
    std::vector<Entry> files;
    bool async = true, inOperation = false;
};

constexpr UINT publishMessage = WM_APP + 43;
constexpr UINT stopMessage = WM_APP + 44;
struct Publish {
    Data *data;
    uint32_t expected, sequence = 0;
    HRESULT result = E_FAIL;
};
class Apartment {
  public:
    Apartment() : thread([this] { run(); }) {
        std::unique_lock<std::mutex> lock(bootMutex);
        boot.wait(lock, [this] { return ready; });
    }
    ~Apartment() {
        if (hwnd)
            SendMessageW(hwnd, stopMessage, 0, 0);
        if (thread.joinable())
            thread.join();
    }
    HRESULT publish(Publish &request) {
        if (FAILED(initialized))
            return initialized;
        SendMessageW(hwnd, publishMessage, 0, reinterpret_cast<LPARAM>(&request));
        return request.result;
    }

  private:
    void forget() {
        if (!current)
            return;
        Data *old = current;
        current = nullptr;
        old->cancel();
        old->Release();
    }
    void commit(Publish &r) {
        if (GetClipboardSequenceNumber() != r.expected) {
            r.result = HRESULT_FROM_WIN32(ERROR_RETRY);
            return;
        }
        r.result = OleSetClipboard(r.data);
        if (SUCCEEDED(r.result)) {
            Data *old = current;
            r.data->AddRef();
            current = r.data;
            r.sequence = GetClipboardSequenceNumber();
            if (r.sequence == 0 || OleIsCurrentClipboard(r.data) != S_OK) {
                // Another owner won the race. Release our own object only.
                forget();
                r.sequence = 0;
                r.result = HRESULT_FROM_WIN32(ERROR_RETRY);
            }
            if (old) {
                old->cancel();
                old->Release();
            }
        }
    }
    static LRESULT CALLBACK procedure(HWND w, UINT msg, WPARAM a, LPARAM b) {
        if (msg == WM_NCCREATE) {
            auto p = reinterpret_cast<CREATESTRUCTW *>(b)->lpCreateParams;
            SetWindowLongPtrW(w, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(p));
        }
        auto self = reinterpret_cast<Apartment *>(GetWindowLongPtrW(w, GWLP_USERDATA));
        if (self) {
            if (msg == publishMessage) {
                self->commit(*reinterpret_cast<Publish *>(b));
                return 0;
            }
            if (msg == WM_CLIPBOARDUPDATE) {
                if (self->current && OleIsCurrentClipboard(self->current) == S_FALSE)
                    self->forget();
                return 0;
            }
            if (msg == stopMessage) {
                if (self->current && OleIsCurrentClipboard(self->current) == S_OK)
                    OleSetClipboard(nullptr);
                self->forget();
                PostQuitMessage(0);
                return 0;
            }
        }
        return DefWindowProcW(w, msg, a, b);
    }
    void run() {
        HRESULT hr = OleInitialize(nullptr);
        const bool ole = SUCCEEDED(hr);
        const wchar_t *cls = L"WiredKVM.Portable.ExplorerFilePublisher";
        auto module = GetModuleHandleW(nullptr);
        WNDCLASSW wc{};
        wc.lpfnWndProc = procedure;
        wc.hInstance = module;
        wc.lpszClassName = cls;
        ATOM atom = 0;
        HWND window = nullptr;
        if (ole) {
            atom = RegisterClassW(&wc);
            if (atom)
                window =
                    CreateWindowExW(0, cls, L"", 0, 0, 0, 0, 0, HWND_MESSAGE, nullptr, module, this);
            if (!window || !AddClipboardFormatListener(window)) {
                const DWORD failure = GetLastError();
                hr = failure ? HRESULT_FROM_WIN32(failure) : E_FAIL;
            }
        }
        {
            std::lock_guard<std::mutex> guard(bootMutex);
            initialized = hr;
            hwnd = SUCCEEDED(hr) ? window : nullptr;
            ready = true;
        }
        boot.notify_one();
        if (SUCCEEDED(hr)) {
            MSG msg{};
            while (GetMessageW(&msg, nullptr, 0, 0) > 0) {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            RemoveClipboardFormatListener(window);
        }
        if (window)
            DestroyWindow(window);
        if (atom)
            UnregisterClassW(cls, module);
        if (ole)
            OleUninitialize();
    }
    Data *current = nullptr;
    std::mutex bootMutex;
    std::condition_variable boot;
    bool ready = false;
    HWND hwnd = nullptr;
    HRESULT initialized = E_FAIL;
    std::thread thread;
};
std::mutex serviceMutex;
// Explicit shutdown joins the STA before exit; never join from a DLL/global
// CRT teardown when Windows may already have terminated its pumping thread.
Apartment *service = nullptr;
} // namespace
extern "C" int32_t wk_explorer_publish(uint32_t expected, const WkExplorerEntry *entries, uint32_t count,
                                       WkExplorerSource api, uint32_t *published) noexcept {
    if (published)
        *published = 0;
    std::shared_ptr<Context> context;
    try {
        context = std::make_shared<Context>(api);
        if (!api.read || !api.cancel || !api.release || !published || !entries || !count ||
            count > 100000)
            return E_INVALIDARG;
        auto t = std::make_shared<Transfer>(context);
        if (!t->stopped)
            return E_OUTOFMEMORY;
        std::vector<Entry> files;
        files.reserve(count);
        std::set<std::wstring, CaseLess> names, dirs;
        for (uint32_t i = 0; i < count; ++i) {
            const auto &in = entries[i];
            if (!in.relative_name || in.size > UINT64_MAX - in.offset ||
                (in.directory != 0 && in.directory != 1) || (in.directory && in.size))
                return E_INVALIDARG;
            std::wstring name(in.relative_name);
            if (!wk::explorer::validPath(name) || !names.insert(name).second)
                return E_INVALIDARG;
            auto slash = name.rfind(L'\\');
            if (slash != std::wstring::npos && !dirs.count(name.substr(0, slash)))
                return E_INVALIDARG;
            if (in.directory)
                dirs.insert(name);
            files.push_back({std::move(name), in.size, in.offset, in.directory != 0});
        }
        std::unique_ptr<Data, void (*)(Data *)> data(new Data(t, std::move(files)),
                                                     [](Data *p) { p->Release(); });
        if (!data->formats.valid())
            return E_FAIL;
        std::lock_guard<std::mutex> lock(serviceMutex);
        if (!service)
            service = new Apartment;
        Publish r{data.get(), expected};
        HRESULT hr = service->publish(r);
        if (SUCCEEDED(hr))
            *published = r.sequence;
        return hr;
    } catch (...) {
        if (!context && api.release)
            api.release(api.ctx);
        return E_OUTOFMEMORY;
    }
}
extern "C" void wk_explorer_shutdown() noexcept {
    std::lock_guard<std::mutex> guard(serviceMutex);
    delete service;
    service = nullptr;
}

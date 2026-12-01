// Windows-only, isolated COM self-test. No clipboard mutation or filesystem IO.
#include "../windows/ExplorerFiles.cpp"
#include <cassert>
#include <iostream>

struct Fake {
    int cancels = 0, releases = 0;
    bool pendingOnce = true;
};
static int32_t sourceRead(void *ctx, uint64_t offset, void *dst, uint32_t count, uint32_t *done) {
    auto *fake = static_cast<Fake *>(ctx);
    *done = 0;
    if (fake->pendingOnce) {
        fake->pendingOnce = false;
        return E_PENDING;
    }
    const char content[] = "whole-verified-source";
    if (offset >= sizeof(content) - 1)
        return STG_E_READFAULT;
    *done = uint32_t(std::min<uint64_t>(count, sizeof(content) - 1 - offset));
    std::memcpy(dst, content + offset, *done);
    return S_OK;
}
int main() {
    assert(SUCCEEDED(OleInitialize(nullptr)));
    Fake fake;
    WkExplorerSource source{&fake, sourceRead, [](void *v) { static_cast<Fake *>(v)->cancels++; },
                            [](void *v) { static_cast<Fake *>(v)->releases++; }};
    {
        auto t = std::make_shared<Transfer>(std::make_shared<Context>(source));
        auto *d = new Data(
            t,
            {{L"folder", 0, 0, true}, {L"folder\\note.txt", 8, 6, false}, {L"empty.txt", 0, 0, false}});
        assert(d->formats.valid());
        FORMATETC f{d->formats.descriptor, nullptr, DVASPECT_CONTENT, -1, TYMED_HGLOBAL};
        STGMEDIUM medium{};
        assert(d->GetData(&f, &medium) == S_OK);
        auto *g = static_cast<FILEGROUPDESCRIPTORW *>(GlobalLock(medium.hGlobal));
        assert(g->cItems == 3 && (g->fgd[0].dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY));
        assert(!wcscmp(g->fgd[1].cFileName, L"folder\\note.txt") && g->fgd[1].nFileSizeLow == 8);
        GlobalUnlock(medium.hGlobal);
        ReleaseStgMedium(&medium);
        f.cfFormat = d->formats.contents;
        f.tymed = TYMED_ISTREAM;
        assert(d->QueryGetData(&f) == S_OK && d->GetData(&f, &medium) == DV_E_LINDEX);
        f.lindex = 1;
        assert(d->GetData(&f, &medium) == S_OK);
        IStream *stream = medium.pstm;
        char bytes[32] = {};
        ULONG n = 0;
        assert(stream->Read(bytes, 3, &n) == S_OK && n == 3 && !memcmp(bytes, "ver", 3));
        IStream *clone = nullptr;
        assert(stream->Clone(&clone) == S_OK);
        assert(clone->Read(bytes, sizeof(bytes), &n) == S_FALSE && n == 5 && !memcmp(bytes, "ified", 5));
        LARGE_INTEGER rewind{};
        assert(stream->Seek(rewind, STREAM_SEEK_SET, nullptr) == S_OK);
        assert(stream->Read(bytes, 8, &n) == S_OK && n == 8 && !memcmp(bytes, "verified", 8));
        STATSTG stat{};
        assert(stream->Stat(&stat, STATFLAG_NONAME) == S_OK && stat.cbSize.QuadPart == 8);
        IDataObjectAsyncCapability *async = nullptr;
        assert(d->QueryInterface(IID_IDataObjectAsyncCapability, (void **)&async) == S_OK);
        assert(async->StartOperation(nullptr) == S_OK &&
               async->EndOperation(E_ABORT, nullptr, DROPEFFECT_NONE) == S_OK);
        assert(stream->Read(bytes, 8, &n) == E_ABORT);
        d->cancel();
        assert(fake.cancels == 1);
        async->Release();
        clone->Release();
        ReleaseStgMedium(&medium);
        d->Release();
    }
    assert(fake.releases == 1);
    WkExplorerEntry invalid{L"../outside", 1, 0, 0};
    uint32_t seq = 0;
    assert(wk_explorer_publish(GetClipboardSequenceNumber(), &invalid, 1, source, &seq) ==
               E_INVALIDARG &&
           fake.releases == 2);
    wk_explorer_shutdown();
    OleUninitialize();
    std::cout
        << "EXPLORER_OLE_PASS NoClipboardWrite metadata indexed_stream clone cancellation ownership\n";
}

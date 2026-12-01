#pragma once
#include <stdint.h>
#include <wchar.h>

/* UTF-16 relative paths, parents before children. Offsets refer to the verified
 * incoming stream. Each call consumes one context even when publication fails.
 * read must not block: return E_PENDING for unavailable bytes. Withhold each
 * transfer's final success until the full digest passes. Callbacks are thread
 * safe and must not synchronously re-enter the publisher. */
struct WkExplorerEntry {
    const wchar_t *relative_name;
    uint64_t size;
    int32_t directory;
    uint64_t offset;
};
struct WkExplorerSource {
    void *ctx;
    int32_t (*read)(void *, uint64_t, void *, uint32_t, uint32_t *);
    void (*cancel)(void *);
    void (*release)(void *);
};
extern "C" int32_t wk_explorer_publish(uint32_t expected_sequence, const WkExplorerEntry *entries,
                                       uint32_t count, WkExplorerSource source,
                                       uint32_t *published_sequence) noexcept;
extern "C" void wk_explorer_shutdown() noexcept;

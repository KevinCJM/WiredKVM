#pragma once
#include <algorithm>
#include <cstdint>
#include <cwchar>
#include <string>

namespace wk::explorer {
// FILEDESCRIPTORW has a fixed MAX_PATH filename, including its terminator.
// Revalidate names at the OS boundary: never truncate or publish an alias.
inline bool validPath(std::wstring &name) {
    std::replace(name.begin(), name.end(), L'/', L'\\');
    if (name.empty() || name.size() >= 260 || name.back() == L'\\')
        return false;
    size_t i = 0;
    while (i < name.size()) {
        auto j = name.find(L'\\', i);
        if (j == std::wstring::npos)
            j = name.size();
        if (j == i || name[j - 1] == L'.' || name[j - 1] == L' ')
            return false;
        for (size_t k = i; k < j; ++k)
            if (name[k] < 32 || wcschr(L"<>:\"|?*", name[k]))
                return false;
        auto stem = name.substr(i, j - i);
        const auto dot = stem.find(L'.');
        if (dot != std::wstring::npos)
            stem.resize(dot);
        while (!stem.empty() && stem.back() == L' ')
            stem.pop_back();
        for (auto &c : stem)
            if (c >= L'a' && c <= L'z')
                c -= L'a' - L'A';
        if (stem == L"CON" || stem == L"PRN" || stem == L"AUX" || stem == L"NUL" || stem == L"CONIN$" ||
            stem == L"CONOUT$")
            return false;
        if (stem.size() == 4 && (stem.compare(0, 3, L"COM") == 0 || stem.compare(0, 3, L"LPT") == 0) &&
            wcschr(L"123456789\u00b9\u00b2\u00b3", stem[3]))
            return false;
        i = j + 1;
    }
    return true;
}
// Seeking past EOF is legal; a negative or overflowing file offset is not.
inline bool seekOffset(uint64_t start, int64_t delta, uint64_t &result) {
    const uint64_t magnitude = delta < 0 ? uint64_t(-(delta + 1)) + 1 : uint64_t(delta);
    if ((delta < 0 && magnitude > start) || (delta >= 0 && magnitude > UINT64_MAX - start))
        return false;
    result = delta < 0 ? start - magnitude : start + magnitude;
    return true;
}
} // namespace wk::explorer

#include "../windows/ExplorerFileRules.hpp"
#include <cassert>
#include <limits>
#include <iostream>

int main() {
    using namespace wk::explorer;
    std::wstring nested = L"目录/Report/文件.txt";
    assert(validPath(nested) && nested == L"目录\\Report\\文件.txt");
    for (const auto bad : {L"", L"../a", L"a/../b", L"a/./b", L"a//b", L"a/", L"\\net\\share",
                           L"C:\\test", L"file:stream", L"a/CoM1.txt", L"folder/con .txt",
                           L"out/LPT\u00b9.txt", L"PRN", L"x .", L"x ", L"a<q", L"sub\\nul.txt"}) {
        std::wstring path(bad);
        assert(!validPath(path));
    }
    std::wstring allowed(259, L'x'), tooLong(260, L'x');
    assert(validPath(allowed) && !validPath(tooLong));
    uint64_t result = 4;
    assert(seekOffset(2, -2, result) && result == 0);
    assert(!seekOffset(2, -3, result) && result == 0);
    assert(!seekOffset(UINT64_MAX, 1, result));
    assert(seekOffset(uint64_t(1) << 63, INT64_MIN, result) && result == 0);
    assert(!seekOffset(0, INT64_MIN, result));
    assert(seekOffset(1000, 11, result) && result == 1011);
    std::cout << "EXPLORER_RULES_PASS portable name_validation=true seek_overflow=true\n";
}

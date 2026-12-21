#include <windows.h>
#include <ntsecapi.h>
#include <cstdint>

// The temp file paths in CF_HDROP can be opened long after the app exits.
// Identify the interactive logon so cleanup never expires a live consumer.
extern "C" uint64_t wk_logon_id() {
    HANDLE token{};
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return 0;
    TOKEN_STATISTICS stats{};
    DWORD bytes = 0;
    bool ok = GetTokenInformation(token, TokenStatistics, &stats, sizeof(stats), &bytes) != FALSE;
    CloseHandle(token);
    if (!ok) return 0;
    return (uint64_t(uint32_t(stats.AuthenticationId.HighPart)) << 32) | stats.AuthenticationId.LowPart;
}
extern "C" bool wk_logon_ended(uint64_t id) {
    LUID auth{DWORD(id), LONG(id >> 32)};
    PSECURITY_LOGON_SESSION_DATA session = nullptr;
    auto status = LsaGetLogonSessionData(&auth, &session);
    if (session) LsaFreeReturnBuffer(session);
    // Access denied or a transient error is insufficient proof for deletion.
    return static_cast<uint32_t>(status) == 0xc000005f; // STATUS_NO_SUCH_LOGON_SESSION
}

/* MSVC / clang-cl 没有 <sys/time.h>；QuickJS 只用到这里面的 struct timeval + gettimeofday。
 * 仅在 Windows 构建里通过 -I src/msvc_compat 生效；其他平台走 include_next 找系统头。 */
#pragma once

#ifdef _WIN32
#include <winsock2.h>
#include <windows.h>

static __inline int gettimeofday(struct timeval *tv, void *tz) {
    (void)tz;
    FILETIME ft;
    ULARGE_INTEGER u;
    GetSystemTimeAsFileTime(&ft);
    u.LowPart = ft.dwLowDateTime;
    u.HighPart = ft.dwHighDateTime;
    u.QuadPart -= 116444736000000000ULL; /* 1601-01-01 -> 1970-01-01 */
    if (tv) {
        tv->tv_sec = (long)(u.QuadPart / 10000000ULL);
        tv->tv_usec = (long)((u.QuadPart % 10000000ULL) / 10ULL);
    }
    return 0;
}
#else
#include_next <sys/time.h>
#endif

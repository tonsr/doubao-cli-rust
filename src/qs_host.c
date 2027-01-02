/* 脚本运行时的宿主原语：一个 JSRuntime + 一份用户脚本，脚本通过 __host.* 做 IO。
 *
 * 设计约束：
 * - 每个请求一个 runtime（脚本几 KB，初始化几毫秒），不做常驻队列，避免冷合成把别的请求堵住
 * - 连接由 Rust 侧以 conn 指针 + write 回调传进来，脚本只通过 __host.write/__host.send 输出
 * - 所有二进制走 base64，脚本里不用碰裸内存
 */
#include <stdio.h>

/* Android bionic 的 stderr 在 API<23 不是符号，只有 __sF 数组（stdio.h 里按 API 版本
 * 声明成 extern FILE* / __INTRODUCED_IN(23)）。交叉编到 armv7-linux-androideabi 时
 * 会留一个未定义的 stderr 引用，链接阶段直接失败。这里退化成 __sF[2]，
 * bionic 到 Android 9 仍保留 __sF 兼容符号。 */
#if defined(__ANDROID__) && defined(__ANDROID_API__) && (__ANDROID_API__ < 23)
extern FILE __sF[];
#undef stderr
#define stderr (&__sF[2])
#endif
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <stdint.h>

#include "quickjs.h"

/* MSVC / clang-cl（Windows msvc ABI）没有 popen/clock_gettime/CLOCK_REALTIME/nanosleep */
#ifdef _WIN32
#include <windows.h>
#define popen  _popen
#define pclose _pclose
#define CLOCK_REALTIME 0
static void qs_clock_gettime(struct timespec *ts) {
    FILETIME ft;
    ULARGE_INTEGER u;
    GetSystemTimeAsFileTime(&ft);
    u.LowPart = ft.dwLowDateTime;
    u.HighPart = ft.dwHighDateTime;
    u.QuadPart -= 116444736000000000ULL;
    ts->tv_sec = (long)(u.QuadPart / 10000000ULL);
    ts->tv_nsec = (long)((u.QuadPart % 10000000ULL) * 100ULL);
}
#define clock_gettime(clk, ts) qs_clock_gettime(ts)
static int qs_nanosleep(const struct timespec *ts) {
    if (ts) Sleep((DWORD)((double)ts->tv_sec * 1000.0 + (double)ts->tv_nsec / 1000000.0));
    return 0;
}
#define nanosleep(a, b) ((void)(b), qs_nanosleep(a))
#endif

typedef struct QSHost {
    void *conn;
    int (*write)(void *conn, const void *buf, size_t n);
} QSHost;

typedef struct {
    FILE *f;
} Proc;

typedef struct QS2 {
    JSRuntime *rt;
    JSContext *ctx;
    QSHost host;
    Proc *procs;
    int nprocs;
    JSValue handle;
} QS2;

void qs2_free(QS2 *q);

/* ---------------- base64 ---------------- */
static const char B64C[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

static char *b64enc(const unsigned char *in, size_t n, size_t *outn) {
    size_t o = (n + 2) / 3 * 4;
    char *out = (char *)malloc(o + 1);
    if (!out) return NULL;
    size_t i = 0, j = 0;
    while (i + 2 < n) {
        unsigned v = (in[i] << 16) | (in[i + 1] << 8) | in[i + 2];
        out[j++] = B64C[(v >> 18) & 63];
        out[j++] = B64C[(v >> 12) & 63];
        out[j++] = B64C[(v >> 6) & 63];
        out[j++] = B64C[v & 63];
        i += 3;
    }
    if (i < n) {
        unsigned v = in[i] << 16;
        int rem = (int)(n - i);
        if (rem == 2) v |= in[i + 1] << 8;
        out[j++] = B64C[(v >> 18) & 63];
        out[j++] = B64C[(v >> 12) & 63];
        out[j++] = rem == 2 ? B64C[(v >> 6) & 63] : '=';
        out[j++] = '=';
    }
    out[j] = 0;
    if (outn) *outn = j;
    return out;
}

static int b64v(char c) {
    if (c >= 'A' && c <= 'Z') return c - 'A';
    if (c >= 'a' && c <= 'z') return c - 'a' + 26;
    if (c >= '0' && c <= '9') return c - '0' + 52;
    if (c == '+') return 62;
    if (c == '/') return 63;
    return -1;
}

static unsigned char *b64dec(const char *s, size_t n, size_t *outn) {
    unsigned char *out = (unsigned char *)malloc(n / 4 * 3 + 4);
    if (!out) return NULL;
    size_t i = 0, j = 0;
    unsigned acc = 0;
    int bits = 0;
    for (; i < n; i++) {
        if (s[i] == '=') break;
        int v = b64v(s[i]);
        if (v < 0) continue;
        acc = (acc << 6) | (unsigned)v;
        bits += 6;
        if (bits >= 8) {
            bits -= 8;
            out[j++] = (unsigned char)((acc >> bits) & 0xff);
        }
    }
    if (outn) *outn = j;
    return out;
}

/* ---------------- 小工具 ---------------- */
static char *dup_cstr2(const char *s) {
    if (!s) return NULL;
    char *p = (char *)malloc(strlen(s) + 1);
    if (p) memcpy(p, s, strlen(s) + 1);
    return p;
}

static QS2 *q2(JSContext *ctx) { return (QS2 *)JS_GetContextOpaque(ctx); }

static int raw_write(QS2 *q, const void *buf, size_t n) {
    if (!q->host.write || !q->host.conn) return -1;
    return q->host.write(q->host.conn, buf, n);
}

static JSValue host_log(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc > 0) {
        const char *s = JS_ToCString(ctx, argv[0]);
        if (s) {
            fprintf(stderr, "[js] %s\n", s);
            JS_FreeCString(ctx, s);
        }
    }
    return JS_UNDEFINED;
}

static JSValue host_now(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val; (void)argc; (void)argv;
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return JS_NewInt64(ctx, (int64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000);
}

static JSValue host_write(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 1) return JS_NewInt32(ctx, -1);
    const char *s = JS_ToCString(ctx, argv[0]);
    if (!s) return JS_NewInt32(ctx, -1);
    size_t n = 0;
    unsigned char *b = b64dec(s, strlen(s), &n);
    JS_FreeCString(ctx, s);
    int rc = (b && n) ? raw_write(q2(ctx), b, n) : 0;
    free(b);
    return JS_NewInt32(ctx, rc);
}

static JSValue host_send(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 3) return JS_NewInt32(ctx, -1);
    const char *status = JS_ToCString(ctx, argv[0]);
    const char *ctype = JS_ToCString(ctx, argv[1]);
    const char *b64 = JS_ToCString(ctx, argv[2]);
    size_t n = 0;
    unsigned char *b = b64 ? b64dec(b64, strlen(b64), &n) : NULL;
    char head[512];
    int hl = snprintf(head, sizeof(head),
                      "HTTP/1.1 %s\r\nContent-Type: %s\r\nContent-Length: %zu\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                      status ? status : "200 OK", ctype ? ctype : "application/octet-stream", n);
    int rc = raw_write(q2(ctx), head, (size_t)hl);
    if (rc >= 0 && b && n) rc = raw_write(q2(ctx), b, n);
    free(b);
    if (status) JS_FreeCString(ctx, status);
    if (ctype) JS_FreeCString(ctx, ctype);
    if (b64) JS_FreeCString(ctx, b64);
    return JS_NewInt32(ctx, rc);
}

static JSValue host_begin_chunk(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val; (void)argc; (void)argv;
    const char *head = "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nTransfer-Encoding: chunked\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    return JS_NewInt32(ctx, raw_write(q2(ctx), head, strlen(head)));
}

static JSValue host_chunk(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 1) return JS_NewInt32(ctx, -1);
    const char *s = JS_ToCString(ctx, argv[0]);
    if (!s) return JS_NewInt32(ctx, -1);
    size_t n = 0;
    unsigned char *b = b64dec(s, strlen(s), &n);
    JS_FreeCString(ctx, s);
    QS2 *q = q2(ctx);
    char len[24];
    int ll = snprintf(len, sizeof(len), "%zx\r\n", n);
    int rc = raw_write(q, len, (size_t)ll);
    if (rc >= 0 && b && n) rc = raw_write(q, b, n);
    if (rc >= 0) rc = raw_write(q, "\r\n", 2);
    free(b);
    return JS_NewInt32(ctx, rc);
}

static JSValue host_end_chunk(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val; (void)argc; (void)argv;
    return JS_NewInt32(ctx, raw_write(q2(ctx), "0\r\n\r\n", 5));
}

static JSValue host_spawn(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 1) return JS_NewInt32(ctx, -1);
    const char *cmd = JS_ToCString(ctx, argv[0]);
    if (!cmd) return JS_NewInt32(ctx, -1);
    FILE *f = popen(cmd, "r");
    JS_FreeCString(ctx, cmd);
    if (!f) return JS_NewInt32(ctx, -1);
    QS2 *q = q2(ctx);
    q->procs = (Proc *)realloc(q->procs, sizeof(Proc) * (size_t)(q->nprocs + 1));
    if (!q->procs) { pclose(f); return JS_NewInt32(ctx, -1); }
    q->procs[q->nprocs].f = f;
    return JS_NewInt32(ctx, q->nprocs++);
}

static JSValue host_read(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    QS2 *q = q2(ctx);
    int id = 0, max = 8192;
    JS_ToInt32(ctx, &id, argv[0]);
    if (argc > 1) JS_ToInt32(ctx, &max, argv[1]);
    if (id < 0 || id >= q->nprocs || !q->procs[id].f) return JS_NULL;
    if (max <= 0 || max > 262144) max = 8192;
    unsigned char *buf = (unsigned char *)malloc((size_t)max);
    if (!buf) return JS_NULL;
    size_t got = fread(buf, 1, (size_t)max, q->procs[id].f);
    if (got == 0) {
        free(buf);
        return JS_NewStringLen(ctx, "", 0); /* EOF：空串 */
    }
    size_t on = 0;
    char *b64 = b64enc(buf, got, &on);
    free(buf);
    if (!b64) return JS_NULL;
    JSValue v = JS_NewStringLen(ctx, b64, on);
    free(b64);
    return v;
}

static JSValue host_close_proc(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    QS2 *q = q2(ctx);
    int id = 0;
    if (argc > 0) JS_ToInt32(ctx, &id, argv[0]);
    if (id < 0 || id >= q->nprocs || !q->procs[id].f) return JS_UNDEFINED;
    int rc = pclose(q->procs[id].f);
    q->procs[id].f = NULL;
    return JS_NewInt32(ctx, rc < 0 ? -1 : 0);
}

static JSValue host_read_file(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 1) return JS_NULL;
    const char *path = JS_ToCString(ctx, argv[0]);
    if (!path) return JS_NULL;
    FILE *f = fopen(path, "rb");
    if (!f) { JS_FreeCString(ctx, path); return JS_NULL; }
    JS_FreeCString(ctx, path);
    fseek(f, 0, SEEK_END);
    long sz = ftell(f);
    fseek(f, 0, SEEK_SET);
    if (sz <= 0) { fclose(f); return JS_NewStringLen(ctx, "", 0); }
    unsigned char *buf = (unsigned char *)malloc((size_t)sz);
    if (!buf) { fclose(f); return JS_NULL; }
    size_t got = fread(buf, 1, (size_t)sz, f);
    fclose(f);
    size_t on = 0;
    char *b64 = b64enc(buf, got, &on);
    free(buf);
    if (!b64) return JS_NULL;
    JSValue v = JS_NewStringLen(ctx, b64, on);
    free(b64);
    return v;
}

static int write_file_common(JSContext *ctx, int argc, JSValueConst *argv, int append) {
    if (argc < 2) return -1;
    const char *path = JS_ToCString(ctx, argv[0]);
    const char *b64 = JS_ToCString(ctx, argv[1]);
    if (!path || !b64) {
        if (path) JS_FreeCString(ctx, path);
        if (b64) JS_FreeCString(ctx, b64);
        return -1;
    }
    size_t n = 0;
    unsigned char *b = b64dec(b64, strlen(b64), &n);
    FILE *f = fopen(path, append ? "ab" : "wb");
    int rc = -1;
    if (f) {
        rc = (n == 0 || fwrite(b, 1, n, f) == n) ? 0 : -1;
        fclose(f);
    }
    free(b);
    JS_FreeCString(ctx, path);
    JS_FreeCString(ctx, b64);
    return rc;
}

static JSValue host_write_file(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    return JS_NewInt32(ctx, write_file_common(ctx, argc, argv, 0));
}

static JSValue host_append_file(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    return JS_NewInt32(ctx, write_file_common(ctx, argc, argv, 1));
}

static JSValue host_size(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 1) return JS_NewInt32(ctx, -1);
    const char *path = JS_ToCString(ctx, argv[0]);
    if (!path) return JS_NewInt32(ctx, -1);
    FILE *f = fopen(path, "rb");
    long sz = -1;
    if (f) { fseek(f, 0, SEEK_END); sz = ftell(f); fclose(f); }
    JS_FreeCString(ctx, path);
    return JS_NewInt32(ctx, (int)sz);
}

static JSValue host_unlink(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 1) return JS_NewInt32(ctx, -1);
    const char *path = JS_ToCString(ctx, argv[0]);
    if (!path) return JS_NewInt32(ctx, -1);
    int rc = remove(path);
    JS_FreeCString(ctx, path);
    return JS_NewInt32(ctx, rc);
}

static JSValue host_rename(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    if (argc < 2) return JS_NewInt32(ctx, -1);
    const char *a = JS_ToCString(ctx, argv[0]);
    const char *b = JS_ToCString(ctx, argv[1]);
    int rc = -1;
    if (a && b) rc = rename(a, b);
    if (a) JS_FreeCString(ctx, a);
    if (b) JS_FreeCString(ctx, b);
    return JS_NewInt32(ctx, rc);
}

static JSValue host_sleep(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv) {
    (void)this_val;
    int ms = 0;
    if (argc > 0) JS_ToInt32(ctx, &ms, argv[0]);
    if (ms > 0) {
        struct timespec ts = {ms / 1000, (long)(ms % 1000) * 1000000L};
        nanosleep(&ts, NULL);
    }
    return JS_UNDEFINED;
}

/* ---------------- 对外 API ---------------- */
static void install_host(JSContext *ctx) {
    JSValue g = JS_GetGlobalObject(ctx);
    JSValue host = JS_NewObject(ctx);
    JS_SetPropertyStr(ctx, host, "log", JS_NewCFunction(ctx, host_log, "log", 1));
    JS_SetPropertyStr(ctx, host, "now", JS_NewCFunction(ctx, host_now, "now", 0));
    JS_SetPropertyStr(ctx, host, "write", JS_NewCFunction(ctx, host_write, "write", 1));
    JS_SetPropertyStr(ctx, host, "send", JS_NewCFunction(ctx, host_send, "send", 3));
    JS_SetPropertyStr(ctx, host, "beginChunk", JS_NewCFunction(ctx, host_begin_chunk, "beginChunk", 0));
    JS_SetPropertyStr(ctx, host, "chunk", JS_NewCFunction(ctx, host_chunk, "chunk", 1));
    JS_SetPropertyStr(ctx, host, "endChunk", JS_NewCFunction(ctx, host_end_chunk, "endChunk", 0));
    JS_SetPropertyStr(ctx, host, "spawn", JS_NewCFunction(ctx, host_spawn, "spawn", 1));
    JS_SetPropertyStr(ctx, host, "read", JS_NewCFunction(ctx, host_read, "read", 2));
    JS_SetPropertyStr(ctx, host, "closeProc", JS_NewCFunction(ctx, host_close_proc, "closeProc", 1));
    JS_SetPropertyStr(ctx, host, "readFile", JS_NewCFunction(ctx, host_read_file, "readFile", 1));
    JS_SetPropertyStr(ctx, host, "writeFile", JS_NewCFunction(ctx, host_write_file, "writeFile", 2));
    JS_SetPropertyStr(ctx, host, "appendFile", JS_NewCFunction(ctx, host_append_file, "appendFile", 2));
    JS_SetPropertyStr(ctx, host, "size", JS_NewCFunction(ctx, host_size, "size", 1));
    JS_SetPropertyStr(ctx, host, "unlink", JS_NewCFunction(ctx, host_unlink, "unlink", 1));
    JS_SetPropertyStr(ctx, host, "rename", JS_NewCFunction(ctx, host_rename, "rename", 2));
    JS_SetPropertyStr(ctx, host, "sleep", JS_NewCFunction(ctx, host_sleep, "sleep", 1));
    JS_SetPropertyStr(ctx, g, "__host", host);
    JS_FreeValue(ctx, g);
}

QS2 *qs2_new(const char *src, size_t src_len, void *conn,
             int (*write_cb)(void *conn, const void *buf, size_t n), char **err) {
    if (err) *err = NULL;
    QS2 *q = (QS2 *)calloc(1, sizeof(QS2));
    if (!q) { if (err) *err = dup_cstr2("oom"); return NULL; }
    q->host.conn = conn;
    q->host.write = write_cb;

    q->rt = JS_NewRuntime();
    if (!q->rt) { free(q); if (err) *err = dup_cstr2("JS_NewRuntime failed"); return NULL; }
    JS_SetMaxStackSize(q->rt, 2 * 1024 * 1024);
    q->ctx = JS_NewContext(q->rt);
    if (!q->ctx) { JS_FreeRuntime(q->rt); free(q); if (err) *err = dup_cstr2("JS_NewContext failed"); return NULL; }
    JS_SetContextOpaque(q->ctx, q);
    install_host(q->ctx);

    char *buf = (char *)malloc(src_len + 1);
    if (!buf) { qs2_free(q); if (err) *err = dup_cstr2("oom"); return NULL; }
    memcpy(buf, src, src_len);
    buf[src_len] = 0;
    JSValue r = JS_Eval(q->ctx, buf, src_len, "domain.js", JS_EVAL_TYPE_GLOBAL);
    free(buf);
    if (JS_IsException(r)) {
        JSValue ex = JS_GetException(q->ctx);
        const char *m = JS_ToCString(q->ctx, ex);
        if (err) *err = dup_cstr2(m ? m : "eval error");
        if (m) JS_FreeCString(q->ctx, m);
        JS_FreeValue(q->ctx, ex);
        qs2_free(q);
        return NULL;
    }
    JS_FreeValue(q->ctx, r);

    JSValue g = JS_GetGlobalObject(q->ctx);
    q->handle = JS_GetPropertyStr(q->ctx, g, "handle");
    JS_FreeValue(q->ctx, g);
    if (!JS_IsFunction(q->ctx, q->handle)) {
        if (err) *err = dup_cstr2("handle() missing");
        qs2_free(q);
        return NULL;
    }
    return q;
}

int qs2_call(QS2 *q, const char *arg, size_t arg_len, char **err) {
    if (err) *err = NULL;
    JSValue a = JS_NewStringLen(q->ctx, arg, arg_len);
    JSValue r = JS_Call(q->ctx, q->handle, JS_UNDEFINED, 1, &a);
    JS_FreeValue(q->ctx, a);
    if (JS_IsException(r)) {
        JSValue ex = JS_GetException(q->ctx);
        const char *m = JS_ToCString(q->ctx, ex);
        if (err) *err = dup_cstr2(m ? m : "call error");
        if (m) JS_FreeCString(q->ctx, m);
        JS_FreeValue(q->ctx, ex);
        return -1;
    }
    JS_FreeValue(q->ctx, r);
    return 0;
}

void qs2_free(QS2 *q) {
    if (!q) return;
    if (q->procs) {
        for (int i = 0; i < q->nprocs; i++)
            if (q->procs[i].f) pclose(q->procs[i].f);
        free(q->procs);
    }
    if (q->ctx) {
        JS_FreeValue(q->ctx, q->handle);
        JS_FreeContext(q->ctx);
    }
    if (q->rt) JS_FreeRuntime(q->rt);
    free(q);
}

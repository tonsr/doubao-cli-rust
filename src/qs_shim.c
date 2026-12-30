#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "quickjs.h"

typedef struct {
    JSRuntime *rt;
    JSContext *ctx;
    JSValue    fn;
} QS;

static char *dup_cstr(const char *s) {
    if (!s) return NULL;
    char *p = (char *)malloc(strlen(s) + 1);
    if (p) memcpy(p, s, strlen(s) + 1);
    return p;
}

static char *pull_exception(JSContext *ctx) {
    JSValue ex = JS_GetException(ctx);
    const char *msg = NULL;
    char *out = NULL;
    const char *name = NULL;
    JSValue nv = JS_GetPropertyStr(ctx, ex, "name");
    JSValue mv = JS_GetPropertyStr(ctx, ex, "message");
    if (!JS_IsUndefined(mv)) msg = JS_ToCString(ctx, mv);
    if (!JS_IsUndefined(nv)) name = JS_ToCString(ctx, nv);
    if (msg || name) {
        char buf[512];
        snprintf(buf, sizeof(buf), "%s: %s", name ? name : "Error", msg ? msg : "");
        out = dup_cstr(buf);
    }
    if (msg) JS_FreeCString(ctx, msg);
    if (name) JS_FreeCString(ctx, name);
    JS_FreeValue(ctx, nv);
    JS_FreeValue(ctx, mv);
    JS_FreeValue(ctx, ex);
    JS_FreeContext(ctx);
    return out;
}

QS *qs_new(const char *sdk, size_t sdk_len, const char *entry, size_t entry_len, char **err) {
    if (err) *err = NULL;
    QS *q = (QS *)calloc(1, sizeof(QS));
    if (!q) { if (err) *err = dup_cstr("oom"); return NULL; }

    q->rt = JS_NewRuntime();
    if (!q->rt) { if (err) *err = dup_cstr("JS_NewRuntime failed"); free(q); return NULL; }
    JS_SetMaxStackSize(q->rt, 2 * 1024 * 1024);

    q->ctx = JS_NewContext(q->rt);
    if (!q->ctx) { if (err) *err = dup_cstr("JS_NewContext failed"); JS_FreeRuntime(q->rt); free(q); return NULL; }

    JSValue g = JS_GetGlobalObject(q->ctx);
    /* 拷贝成 NUL 结尾的缓冲：quickjs 在缓冲尾部没有 0 时会多读，直接喂 .rodata 指针会解析越界 */
    char *sbuf = (char *)malloc(sdk_len + 1);
    char *ebuf = (char *)malloc(entry_len + 1);
    if (!sbuf || !ebuf) {
        free(sbuf); free(ebuf);
        if (err) *err = dup_cstr("oom");
        JS_FreeValue(q->ctx, g);
        JS_FreeContext(q->ctx);
        JS_FreeRuntime(q->rt);
        free(q);
        return NULL;
    }
    memcpy(sbuf, sdk, sdk_len); sbuf[sdk_len] = 0;
    memcpy(ebuf, entry, entry_len); ebuf[entry_len] = 0;
    JSValue s = JS_NewStringLen(q->ctx, sbuf, sdk_len);
    JS_SetPropertyStr(q->ctx, g, "__SDK_SRC", s);   /* 转移所有权 */
    JS_FreeValue(q->ctx, g);

    JSValue r = JS_Eval(q->ctx, ebuf, entry_len, "entry.js", JS_EVAL_TYPE_GLOBAL);
    free(sbuf);
    free(ebuf);
    if (JS_IsException(r)) { if (err) *err = pull_exception(q->ctx); q->ctx = NULL; JS_FreeRuntime(q->rt); free(q); return NULL; }
    JS_FreeValue(q->ctx, r);

    g = JS_GetGlobalObject(q->ctx);
    JSValue f = JS_GetPropertyStr(q->ctx, g, "__signReq");
    JS_FreeValue(q->ctx, g);
    if (!JS_IsFunction(q->ctx, f)) {
        if (err) *err = dup_cstr("__signReq missing");
        JS_FreeValue(q->ctx, f);
        JS_FreeContext(q->ctx);
        JS_FreeRuntime(q->rt);
        free(q);
        return NULL;
    }
    q->fn = f;
    return q;
}

char *qs_sign(QS *q, const char *in, size_t in_len, char **err, long *out_ms) {
    if (err) *err = NULL;
    if (!q || !q->ctx) { if (err) *err = dup_cstr("no ctx"); return NULL; }

    JSValue arg = JS_NewStringLen(q->ctx, in, in_len);
    JSValue r = JS_Call(q->ctx, q->fn, JS_UNDEFINED, 1, &arg);
    JS_FreeValue(q->ctx, arg);
    if (JS_IsException(r)) {
        if (err) *err = pull_exception(q->ctx);
        q->ctx = NULL;      /* 上下文已释放，调用方应整体丢弃 */
        return NULL;
    }
    const char *s = JS_ToCString(q->ctx, r);
    char *out = dup_cstr(s ? s : "");
    if (s) JS_FreeCString(q->ctx, s);
    JS_FreeValue(q->ctx, r);
    return out;
}

void qs_free(QS *q) {
    if (!q) return;
    if (q->ctx) {
        JS_FreeValue(q->ctx, q->fn);
        JS_FreeContext(q->ctx);
    }
    if (q->rt) JS_FreeRuntime(q->rt);
    free(q);
}

void qs_free_str(char *s) { free(s); }

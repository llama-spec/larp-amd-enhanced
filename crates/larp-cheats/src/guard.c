/* Guarded calls into the title image: any access violation or illegal instruction inside
 * game code or game-memory reads returns its Windows exception code instead of crashing.
 * Rust cannot catch SEH exceptions directly, so only the raw call/copy lives in C. */
#include <windows.h>
#include <stdint.h>
#include <string.h>

typedef struct {
    unsigned long long *args;
    unsigned long long *ret;
    int argc;
    int retc;
} larp_cheats_native_ctx;

typedef void (*larp_cheats_handler)(larp_cheats_native_ctx *);

static int caught(unsigned long code, int *out) {
    *out = (int)code;
    return EXCEPTION_EXECUTE_HANDLER;
}

int larp_cheats_call_native(void *handler, larp_cheats_native_ctx *ctx) {
    int code = 0;
    __try {
        ((larp_cheats_handler)handler)(ctx);
    } __except (caught(GetExceptionCode(), &code)) {
    }
    return code;
}

static __declspec(noinline) void copy_bytes(unsigned char *dst, const volatile unsigned char *src, size_t n) {
    for (size_t i = 0; i < n; i++) {
        dst[i] = src[i];
    }
}

int larp_cheats_read(void *dst, const void *src, size_t n) {
    int code = 0;
    __try {
        copy_bytes((unsigned char *)dst, (const volatile unsigned char *)src, n);
    } __except (caught(GetExceptionCode(), &code)) {
        memset(dst, 0, n);
    }
    return code;
}

/* void* inventory() */
int larp_cheats_call_inv(void *fn, void **out) {
    int code = 0;
    *out = NULL;
    __try {
        *out = ((void *(*)(void))fn)();
    } __except (caught(GetExceptionCode(), &code)) {
        *out = NULL;
    }
    return code;
}

/* int64_t cash_balance(void* owner, uint32_t item, uint32_t wallet) */
int larp_cheats_call_balance(void *fn, void *owner, uint32_t item, uint32_t wallet, int64_t *out) {
    int code = 0;
    *out = -1;
    __try {
        *out = ((int64_t (*)(void *, uint32_t, uint32_t))fn)(owner, item, wallet);
    } __except (caught(GetExceptionCode(), &code)) {
        *out = -1;
    }
    return code;
}

/* void grant_cash(void* owner, uint32_t* tx_out, const void* request, uint8_t mode) */
int larp_cheats_call_grant(void *fn, void *owner, uint32_t *tx_out, const void *request, uint8_t mode) {
    int code = 0;
    __try {
        ((void (*)(void *, uint32_t *, const void *, uint8_t))fn)(owner, tx_out, request, mode);
    } __except (caught(GetExceptionCode(), &code)) {
    }
    return code;
}

/* void* resolve_ped(const ScrGuid* guid) */
int larp_cheats_resolve_ped(void *fn, const void *guid, void **out) {
    int code = 0;
    *out = NULL;
    __try {
        *out = ((void *(*)(const void *))fn)(guid);
    } __except (caught(GetExceptionCode(), &code)) {
        *out = NULL;
    }
    return code;
}

/* Build + submit one verified player weapon-grant transaction without touching NPC-only
 * collection guards (`0x1404DD0A0`) or script callback tables (`0x14192D3C0`).
 *
 * Matches Scarlett 1.0.2.1 `0x14192CE10` (`GIVE_WEAPON_ITEM` native `0xF6B90B9A3B4F8493`):
 *   - zero-init 0xA0-byte 16-byte-aligned AddWeaponRequest with `*(uint64_t*)(req+0x78) = 0xA1212100ULL`
 *   - call `build_fn(&ped_guid, desc, req)` (`RVA 0x0192_DA80`) -> uint8_t ok
 *   - if ok, call `submit_fn(tx_out, &ped_guid, &owner_id, req)` (`RVA 0x0192_D2A0` -> `0x142EE4C60`) */
int larp_cheats_grant_weapon_item(
    void *build_fn,
    void *submit_fn,
    const void *ped_guid,
    const void *desc,
    uint32_t *tx_out,
    uint8_t *built_out
) {
    typedef uint8_t (*build_req_fn)(const void *, const void *, void *);
    typedef void (*submit_req_fn)(uint32_t *, const void *, uint32_t *, void *);
    __declspec(align(16)) unsigned char req[0xA0];
    uint32_t owner_id = 0;
    int code = 0;
    *built_out = 0;
    memset(req, 0, sizeof(req));
    *(uint64_t *)(req + 0x78) = 0xA1212100ULL;
    __try {
        uint8_t ok = ((build_req_fn)build_fn)(ped_guid, desc, req);
        *built_out = ok;
        if (ok) {
            ((submit_req_fn)submit_fn)(tx_out, ped_guid, &owner_id, req);
        }
    } __except (caught(GetExceptionCode(), &code)) {
    }
    return code;
}

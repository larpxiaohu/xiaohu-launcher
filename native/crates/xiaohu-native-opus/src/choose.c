/* Plain-flag dispatch for the backward MDCT.
   `src/inverse.c` is compiled with AVX2 and FMA and must never be entered on a processor without them, nor when `XIAOHU_NATIVE_OPUS_FAST` is off. */
#include <stdint.h>
#if !defined(__clang__) && !defined(__GNUC__) && defined(_MSC_VER)
#include <intrin.h>
#endif

#include "modes.h"

extern void xiaohu_mdct_inverse(const mdct_lookup *l, const float *bands, float *out, const float *window, int overlap, int shift, int stride);

/* Enables our AVX2+FMA inverse transform for `table`, or passes NULL to use libopus's own `clt_mdct_backward_c`.
   Passing NULL (`transform_by_eights(false)`) touches nothing in `src/inverse.c`. */
#if defined(__clang__) || defined(__GNUC__)
static const mdct_lookup *USED = 0;

void xiaohu_mdct_use(const mdct_lookup *table) {
   __atomic_store_n(&USED, table, __ATOMIC_RELEASE);
}

static const mdct_lookup *used_table(void) {
   return __atomic_load_n(&USED, __ATOMIC_ACQUIRE);
}
#elif defined(_MSC_VER)
static void *volatile USED = 0;

void xiaohu_mdct_use(const mdct_lookup *table) {
   _InterlockedExchangePointer(&USED, (void *)table);
}

static const mdct_lookup *used_table(void) {
   const mdct_lookup *table = (const mdct_lookup *)(uintptr_t)__iso_volatile_load64((const volatile __int64 *)&USED);
   _ReadWriteBarrier();
   return table;
}
#else
static const mdct_lookup *volatile USED = 0;

void xiaohu_mdct_use(const mdct_lookup *table) {
   USED = table;
}

static const mdct_lookup *used_table(void) {
   return USED;
}
#endif

/* What celt_decoder.c calls in place of clt_mdct_backward_c. */
void xiaohu_mdct_backward(const mdct_lookup *l, kiss_fft_scalar *in, kiss_fft_scalar * OPUS_RESTRICT out, const opus_val16 * OPUS_RESTRICT window, int overlap,
      int shift, int stride, int arch) {
   const mdct_lookup *used = used_table();
   if (used && l == used) {
      xiaohu_mdct_inverse(l, in, out, window, overlap, shift, stride);
   } else {
      clt_mdct_backward_c(l, in, out, window, overlap, shift, stride, arch);
   }
}

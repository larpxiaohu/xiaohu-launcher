/* The decoder's inverse transform with AVX2 and FMA: what clt_mdct_backward_c (celt/mdct.c) and opus_fft_impl (celt/kiss_fft.c) of libopus 1.5.2 do, step by
   step the same, on eight numbers at a time where those take one. The last bits of a sample may differ, for a product and a sum are rounded once here.

   build.rs has celt_decoder.c ask for xiaohu_mdct_backward in the place of clt_mdct_backward_c. That goes on to the library's own until xiaohu_mdct_use(1).

   The algorithm is the library's: Copyright (c) 2003-2004 Mark Borgerding, (c) 2005-2008 Xiph.Org Foundation, (c) 2007-2008 CSIRO, written by Jean-Marc Valin;
   its licence (BSD, three clauses) is third-party/opus-1.5.2/COPYING, and holds for this file, too. */
#include <immintrin.h>

#include "modes.h"
#include "opus_custom.h"

#define STAGES 8
/* For the longest transform, 480 points: 4 x 96 + 2 x 32 + 3 x 8 factors of two numbers each. */
#define ROOM 944

/* The factors of each length in the order they are used. (The library picks each out of one table of 480, some of them 60 places apart.) */
static float FACTORS[4][ROOM];
static const mdct_lookup *TABLES = 0;
static const float *WINDOW = 0;

/* Complex numbers lie as in the library: r i r i r i r i. */
static __m256 times(__m256 a, __m256 w) {
   __m256 r = _mm256_moveldup_ps(w);
   __m256 i = _mm256_movehdup_ps(w);
   __m256 turned = _mm256_permute_ps(a, 0xB1);
   return _mm256_fmaddsub_ps(a, r, _mm256_mul_ps(turned, i));
}

/* Times -i. */
static __m256 turn(__m256 a) {
   __m256 signs = _mm256_setr_ps(0.0f, -0.0f, 0.0f, -0.0f, 0.0f, -0.0f, 0.0f, -0.0f);
   return _mm256_xor_ps(_mm256_permute_ps(a, 0xB1), signs);
}

static void by_fives(float *x, const float *w, int m) {
   int u;
   __m256 ar = _mm256_set1_ps(0.30901699f);
   __m256 ai = _mm256_set1_ps(-0.95105652f);
   __m256 br = _mm256_set1_ps(-0.80901699f);
   __m256 bi = _mm256_set1_ps(-0.58778525f);
   for (u = 0; u < 2 * m; u += 8) {
      __m256 x0 = _mm256_loadu_ps(x + u);
      __m256 x1 = times(_mm256_loadu_ps(x + u + 2 * m), _mm256_loadu_ps(w));
      __m256 x2 = times(_mm256_loadu_ps(x + u + 4 * m), _mm256_loadu_ps(w + 8));
      __m256 x3 = times(_mm256_loadu_ps(x + u + 6 * m), _mm256_loadu_ps(w + 16));
      __m256 x4 = times(_mm256_loadu_ps(x + u + 8 * m), _mm256_loadu_ps(w + 24));
      __m256 s14 = _mm256_add_ps(x1, x4);
      __m256 d14 = _mm256_sub_ps(x1, x4);
      __m256 s23 = _mm256_add_ps(x2, x3);
      __m256 d23 = _mm256_sub_ps(x2, x3);
      __m256 p = _mm256_fmadd_ps(s14, ar, _mm256_fmadd_ps(s23, br, x0));
      __m256 q = turn(_mm256_fmadd_ps(d14, ai, _mm256_mul_ps(d23, bi)));
      __m256 v = _mm256_fmadd_ps(s14, br, _mm256_fmadd_ps(s23, ar, x0));
      __m256 z = turn(_mm256_fmsub_ps(d23, ai, _mm256_mul_ps(d14, bi)));
      _mm256_storeu_ps(x + u, _mm256_add_ps(x0, _mm256_add_ps(s14, s23)));
      _mm256_storeu_ps(x + u + 2 * m, _mm256_sub_ps(p, q));
      _mm256_storeu_ps(x + u + 4 * m, _mm256_add_ps(v, z));
      _mm256_storeu_ps(x + u + 6 * m, _mm256_sub_ps(v, z));
      _mm256_storeu_ps(x + u + 8 * m, _mm256_add_ps(p, q));
      w += 32;
   }
}

static void by_threes(float *x, const float *w, int m) {
   int u;
   __m256 half = _mm256_set1_ps(0.5f);
   __m256 e = _mm256_set1_ps(-0.86602540f);
   for (u = 0; u < 2 * m; u += 8) {
      __m256 x0 = _mm256_loadu_ps(x + u);
      __m256 x1 = times(_mm256_loadu_ps(x + u + 2 * m), _mm256_loadu_ps(w));
      __m256 x2 = times(_mm256_loadu_ps(x + u + 4 * m), _mm256_loadu_ps(w + 8));
      __m256 s = _mm256_add_ps(x1, x2);
      __m256 d = turn(_mm256_mul_ps(_mm256_sub_ps(x1, x2), e));
      __m256 p = _mm256_fnmadd_ps(s, half, x0);
      _mm256_storeu_ps(x + u, _mm256_add_ps(x0, s));
      _mm256_storeu_ps(x + u + 2 * m, _mm256_sub_ps(p, d));
      _mm256_storeu_ps(x + u + 4 * m, _mm256_add_ps(p, d));
      w += 16;
   }
}

static void by_fours(float *x, const float *w, int m) {
   int u;
   for (u = 0; u < 2 * m; u += 8) {
      __m256 x0 = _mm256_loadu_ps(x + u);
      __m256 x1 = times(_mm256_loadu_ps(x + u + 2 * m), _mm256_loadu_ps(w));
      __m256 x2 = times(_mm256_loadu_ps(x + u + 4 * m), _mm256_loadu_ps(w + 8));
      __m256 x3 = times(_mm256_loadu_ps(x + u + 6 * m), _mm256_loadu_ps(w + 16));
      __m256 s02 = _mm256_add_ps(x0, x2);
      __m256 d02 = _mm256_sub_ps(x0, x2);
      __m256 s13 = _mm256_add_ps(x1, x3);
      __m256 d13 = turn(_mm256_sub_ps(x1, x3));
      _mm256_storeu_ps(x + u, _mm256_add_ps(s02, s13));
      _mm256_storeu_ps(x + u + 2 * m, _mm256_add_ps(d02, d13));
      _mm256_storeu_ps(x + u + 4 * m, _mm256_sub_ps(s02, s13));
      _mm256_storeu_ps(x + u + 6 * m, _mm256_sub_ps(d02, d13));
      w += 24;
   }
}

/* Behind the first step: two fours next to each other, all `groups` of them. */
static void by_twos(float *x, int groups) {
   int g;
   __m256 w = _mm256_setr_ps(1.0f, 0.0f, 0.70710678f, -0.70710678f, 0.0f, -1.0f, -0.70710678f, -0.70710678f);
   for (g = 0; g < groups; g += 1) {
      __m256 x0 = _mm256_loadu_ps(x);
      __m256 x1 = times(_mm256_loadu_ps(x + 8), w);
      _mm256_storeu_ps(x, _mm256_add_ps(x0, x1));
      _mm256_storeu_ps(x + 8, _mm256_sub_ps(x0, x1));
      x += 16;
   }
}

/* The first step: four numbers that lie next to each other, no factors. Two such groups at a time, and the last one alone where they are odd. */
static void by_fours_first(float *x, int groups) {
   int g;
   __m256 signs = _mm256_setr_ps(0.0f, 0.0f, 0.0f, -0.0f, 0.0f, 0.0f, 0.0f, -0.0f);
   for (g = 0; g + 2 <= groups; g += 2) {
      __m256 a = _mm256_loadu_ps(x);
      __m256 b = _mm256_loadu_ps(x + 8);
      __m256 low = _mm256_permute2f128_ps(a, b, 0x20);
      __m256 high = _mm256_permute2f128_ps(a, b, 0x31);
      __m256 s = _mm256_add_ps(low, high);
      __m256 d = _mm256_sub_ps(low, high);
      __m256 p = _mm256_shuffle_ps(s, d, 0x44);
      __m256 q = _mm256_xor_ps(_mm256_shuffle_ps(s, d, 0xBE), signs);
      __m256 first = _mm256_add_ps(p, q);
      __m256 last = _mm256_sub_ps(p, q);
      _mm256_storeu_ps(x, _mm256_permute2f128_ps(first, last, 0x20));
      _mm256_storeu_ps(x + 8, _mm256_permute2f128_ps(first, last, 0x31));
      x += 16;
   }
   if (g < groups) {
      __m256 a = _mm256_loadu_ps(x);
      __m256 low = _mm256_permute2f128_ps(a, a, 0x00);
      __m256 high = _mm256_permute2f128_ps(a, a, 0x11);
      __m256 s = _mm256_add_ps(low, high);
      __m256 d = _mm256_sub_ps(low, high);
      __m256 p = _mm256_shuffle_ps(s, d, 0x44);
      __m256 q = _mm256_xor_ps(_mm256_shuffle_ps(s, d, 0xBE), signs);
      _mm256_storeu_ps(x, _mm256_permute2f128_ps(_mm256_add_ps(p, q), _mm256_sub_ps(p, q), 0x20));
   }
}

/* The transform itself, in place; what it is given lies in the order of `bitrev`. */
static void transform(const kiss_fft_state *st, const float *w, float *x) {
   int p[STAGES];
   int m[STAGES];
   int groups[STAGES];
   int at[STAGES];
   int n = 0;
   int all = 1;
   int used = 0;
   int g;
   int step;
   for (step = 0; step < STAGES && all < st->nfft; step += 1) {
      p[step] = st->factors[2 * step];
      m[step] = st->factors[2 * step + 1];
      groups[step] = all;
      at[step] = used;
      if (p[step] != 2 && m[step] > 1) {
         used += 2 * m[step] * (p[step] - 1);
      }
      all *= p[step];
      n += 1;
   }
   for (step = n - 1; step >= 0; step -= 1) {
      int size = 2 * p[step] * m[step];
      if (m[step] == 1) {
         by_fours_first(x, groups[step]);
      } else if (p[step] == 2) {
         by_twos(x, groups[step]);
      } else {
         for (g = 0; g < groups[step]; g += 1) {
            if (p[step] == 5) {
               by_fives(x + g * size, w + at[step], m[step]);
            } else if (p[step] == 3) {
               by_threes(x + g * size, w + at[step], m[step]);
            } else {
               by_fours(x + g * size, w + at[step], m[step]);
            }
         }
      }
   }
}

static __m256 backwards(__m256 a) {
   return _mm256_permutevar8x32_ps(a, _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0));
}

/* Of sixteen numbers the ones at even places, and the ones at odd places. */
static __m256 evens(__m256 a, __m256 b) {
   return _mm256_permutevar8x32_ps(_mm256_shuffle_ps(a, b, 0x88), _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7));
}

static __m256 odds(__m256 a, __m256 b) {
   return _mm256_permutevar8x32_ps(_mm256_shuffle_ps(a, b, 0xDD), _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7));
}

static void put_both(float *to, __m256 even, __m256 odd) {
   __m256 low = _mm256_unpacklo_ps(even, odd);
   __m256 high = _mm256_unpackhi_ps(even, odd);
   _mm256_storeu_ps(to, _mm256_permute2f128_ps(low, high, 0x20));
   _mm256_storeu_ps(to + 8, _mm256_permute2f128_ps(low, high, 0x31));
}

/* `n4`: a quarter of the transform's length, the points of the complex one. */
static void turn_before(const float *bands, float *y, const float *t, const opus_int16 *bitrev, int n4, int stride) {
   int i = 0;
   int k;
   int last = stride * (2 * n4 - 1);
   if (stride == 1) {
      for (i = 0; i + 8 <= n4; i += 8) {
         float pairs[16];
         __m256 up = evens(_mm256_loadu_ps(bands + 2 * i), _mm256_loadu_ps(bands + 2 * i + 8));
         __m256 down = backwards(odds(_mm256_loadu_ps(bands + 2 * n4 - 16 - 2 * i), _mm256_loadu_ps(bands + 2 * n4 - 8 - 2 * i)));
         __m256 t0 = _mm256_loadu_ps(t + i);
         __m256 t1 = _mm256_loadu_ps(t + n4 + i);
         __m256 r = _mm256_fmadd_ps(down, t0, _mm256_mul_ps(up, t1));
         __m256 im = _mm256_fmsub_ps(up, t0, _mm256_mul_ps(down, t1));
         put_both(pairs, im, r);
         for (k = 0; k < 8; k += 1) {
            y[2 * bitrev[i + k]] = pairs[2 * k];
            y[2 * bitrev[i + k] + 1] = pairs[2 * k + 1];
         }
      }
   }
   for (; i < n4; i += 1) {
      float up = bands[2 * stride * i];
      float down = bands[last - 2 * stride * i];
      y[2 * bitrev[i] + 1] = down * t[i] + up * t[n4 + i];
      y[2 * bitrev[i]] = up * t[i] - down * t[n4 + i];
   }
}

/* From both ends at once: the real part stays where its point is, the other one goes to the point as far from the other end. */
static void turn_behind(float *y, const float *t, int n4) {
   int i;
   int n2 = 2 * n4;
   for (i = 0; 2 * i + 16 <= n4; i += 8) {
      int k = n4 - 8 - i;
      __m256 f0 = _mm256_loadu_ps(y + 2 * i);
      __m256 f1 = _mm256_loadu_ps(y + 2 * i + 8);
      __m256 b0 = _mm256_loadu_ps(y + 2 * k);
      __m256 b1 = _mm256_loadu_ps(y + 2 * k + 8);
      __m256 fi = evens(f0, f1);
      __m256 fr = odds(f0, f1);
      __m256 gi = evens(b0, b1);
      __m256 gr = odds(b0, b1);
      __m256 ft0 = _mm256_loadu_ps(t + i);
      __m256 ft1 = _mm256_loadu_ps(t + n4 + i);
      __m256 gt0 = _mm256_loadu_ps(t + k);
      __m256 gt1 = _mm256_loadu_ps(t + n4 + k);
      __m256 fyr = _mm256_fmadd_ps(fr, ft0, _mm256_mul_ps(fi, ft1));
      __m256 fyi = _mm256_fmsub_ps(fr, ft1, _mm256_mul_ps(fi, ft0));
      __m256 gyr = _mm256_fmadd_ps(gr, gt0, _mm256_mul_ps(gi, gt1));
      __m256 gyi = _mm256_fmsub_ps(gr, gt1, _mm256_mul_ps(gi, gt0));
      put_both(y + 2 * i, fyr, backwards(gyi));
      put_both(y + 2 * k, gyr, backwards(fyi));
   }
   for (; i < (n4 + 1) >> 1; i += 1) {
      int k = n4 - 1 - i;
      float fi = y[2 * i];
      float fr = y[2 * i + 1];
      float gi = y[2 * k];
      float gr = y[2 * k + 1];
      y[2 * i] = fr * t[i] + fi * t[n4 + i];
      y[n2 - 1 - 2 * i] = fr * t[n4 + i] - fi * t[i];
      y[2 * k] = gr * t[k] + gi * t[n4 + k];
      y[2 * i + 1] = gr * t[n4 + k] - gi * t[k];
   }
}

/* The seam to the piece before. */
static void seam(float *out, const float *window, int overlap) {
   int i;
   for (i = 0; 2 * i + 16 <= overlap; i += 8) {
      int k = overlap - 8 - i;
      __m256 before = _mm256_loadu_ps(out + i);
      __m256 now = backwards(_mm256_loadu_ps(out + k));
      __m256 up = _mm256_loadu_ps(window + i);
      __m256 down = backwards(_mm256_loadu_ps(window + k));
      _mm256_storeu_ps(out + i, _mm256_fmsub_ps(down, before, _mm256_mul_ps(up, now)));
      _mm256_storeu_ps(out + k, backwards(_mm256_fmadd_ps(up, before, _mm256_mul_ps(down, now))));
   }
   for (; i < overlap >> 1; i += 1) {
      int k = overlap - 1 - i;
      float before = out[i];
      float now = out[k];
      out[i] = window[k] * before - window[i] * now;
      out[k] = window[i] * before + window[k] * now;
   }
}

void xiaohu_mdct_inverse(const mdct_lookup *l, const float *bands, float *out, const float *window, int overlap, int shift, int stride) {
   int i;
   int n = l->n;
   const float *t = l->trig;
   float *y = out + (overlap >> 1);
   for (i = 0; i < shift; i += 1) {
      n = n >> 1;
      t += n;
   }
   turn_before(bands, y, t, l->kfft[shift]->bitrev, n >> 2, stride);
   transform(l->kfft[shift], FACTORS[shift], y);
   turn_behind(y, t, n >> 2);
   seam(out, window, overlap);
}

/* Whether a transform is made of the steps above; if so, its factors are laid out. */
static int lay_out(const kiss_fft_state *st, float *to) {
   int step;
   int u;
   int q;
   int k;
   int at = 0;
   int all = 1;
   int shift = 0;
   if (st->shift > 0) {
      shift = st->shift;
   }
   for (step = 0; step < STAGES && all < st->nfft; step += 1) {
      int p = st->factors[2 * step];
      int m = st->factors[2 * step + 1];
      int last = all * p == st->nfft;
      if (last != (m == 1) || (last && p != 4) || (p == 2 && m != 4) || p < 2 || p > 5 || (m > 1 && (m & 3) != 0)) {
         return 0;
      }
      if (p != 2 && m > 1) {
         if (at + 2 * m * (p - 1) > ROOM) {
            return 0;
         }
         for (u = 0; u < m; u += 4) {
            for (q = 1; q < p; q += 1) {
               for (k = 0; k < 4; k += 1) {
                  int place = (u + k) * q * (all << shift);
                  to[at] = st->twiddles[place].r;
                  to[at + 1] = st->twiddles[place].i;
                  at += 2;
               }
            }
         }
      }
      all *= p;
   }
   return all == st->nfft;
}

/* Lays the factors out: returns the table pointer for `src/choose.c`, or NULL if the library's own tables are not as this file expects them. Once, before anything decodes. */
const mdct_lookup *xiaohu_mdct_prepare(void) {
   int shift;
   const OpusCustomMode *mode = opus_custom_mode_create(48000, 960, 0);
   if (!mode || mode->mdct.maxshift != 3) {
      return 0;
   }
   for (shift = 0; shift <= 3; shift++) {
      if (!lay_out(mode->mdct.kfft[shift], FACTORS[shift])) {
         return 0;
      }
   }
   TABLES = &mode->mdct;
   WINDOW = mode->window;
   return TABLES;
}

/* For the tests: the same input through the library's (`ours` 0) or the one above. `out`: 60 more than there are samples. Behind xiaohu_mdct_prepare. */
void xiaohu_mdct_try(int ours, float *in, float *out, int shift, int stride) {
   if (ours) {
      xiaohu_mdct_inverse(TABLES, in, out, WINDOW, 120, shift, stride);
   } else {
      clt_mdct_backward_c(TABLES, in, out, WINDOW, 120, shift, stride, 0);
   }
}

//! A small neural network, run once a frame on one processor thread.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! It knows nothing of the rest of the layer: a file of weights goes in
//! ([`Net::load`], the bytes of an `include_bytes!`), then once a frame the
//! inputs of that frame ([`Net::step`]). What a network remembers from frame to
//! frame lives in here; [`Net::reset`] forgets it (after a load, a cutscene, a
//! long pause). `tools/neural/netfile.py` writes the file from a torch module
//! and checks this code against it.
//!
//! - **A wrong file is no network.** `load` says why in a few words, for the one
//!   line in the log; the caller then goes on without. It never panics.
//! - **Never a NaN out.** An input that is NaN counts as its average, every input
//!   is held to the range in the file, and every number in the network to
//!   [`LIMIT`]; weights over that are refused. With at most [`WIDEST`] numbers in
//!   a layer no sum can then leave the range of an `f32`. Outputs are held to
//!   the range in the file.
//! - **No allocation after `load`.** Weights lie in blocks of 8 outputs by 4
//!   inputs, padded with zeros, so that the compiler makes plain vector code of
//!   the loops. Weights of 8 bits are widened by `load`: they make the file
//!   small, not the step faster.
//!
//! # The file
//!
//! Little endian, nothing aligned. `f32` numbers must be finite.
//!
//! ```text
//! "XNET"  u32 version (1)  u32 CRC-32 (as zlib) of all that follows
//! u32 inputs  u32 outputs  u32 layers
//! inputs  x { f32 mean, scale, lowest, highest }     v = (clamp(x) - mean) * scale
//! layers  x { u32 kind, act, a, b, n, k, d, bits; its numbers }
//! outputs x { f32 scale, offset, lowest, highest }   y = clamp(v * scale + offset)
//! ```
//!
//! Value 0 is the scaled inputs, value i the result of layer i (from 1), and a
//! layer reads values made before it: `a`, and `b` where it takes two. `n` is how
//! many numbers it makes. The last value is the output. So a residual is a `sum`
//! with an older value, and several heads are layers of their own, `join`ed.
//!
//! | kind | | its numbers |
//! |---|---|---|
//! | 0 dense | `W a + bias` | W\[n]\[a], bias\[n] |
//! | 1 gated recurrent | as torch's `GRU`, its result is its state | X\[3n]\[a], H\[3n]\[n], bias of X\[3n], bias of H\[3n]; reset, update, new |
//! | 2 causal convolution | over the frames 0, d, 2d .. (k-1)d ago, zeros before the first | W\[n]\[k]\[a], the newest frame first, bias\[n] |
//! | 3 layer norm | `(a - mean) / sqrt(variance + eps) * gain + bias` | eps, gain\[n], bias\[n] |
//! | 4 sum, 5 product | of `a` and `b` | |
//! | 6 join | `a`, then `b` | |
//! | 7 copy | of `a`, for an activation alone | |
//!
//! `act` follows the layer: 0 none, 1 relu, 2 tanh, 3 silu, 4 sigmoid, 5 exp (not
//! after kind 1, whose result is its memory). `bits` is 32 (`f32`) or 8: then each
//! of W, X and H is first one `f32` scale for each row, then the rows as `i8`, a
//! weight being scale x number. Fields a layer has no use for are 0.

/// No weight and no number between two layers is larger.
const LIMIT: f32 = 1e6;
/// The same for the scaling of inputs and outputs, which may count bytes.
const WIDE: f32 = 1e15;
/// The most numbers in a value.
const WIDEST: usize = 1024;
/// The most frames a convolution looks back over.
const LONGEST: usize = 1024;
/// All convolution rings together may hold one full-width history (4 MiB).
/// Two taps far apart cost few bytes in the file but can need the whole ring.
const HISTORY_LANES: usize = WIDEST * LONGEST / LANES;
const MOST_LAYERS: usize = 128;
const LARGEST_FILE: usize = 1 << 20;

const LANES: usize = 8;
type Lane = [f32; LANES];
const ZERO: Lane = [0.0; LANES];

fn lanes(n: usize) -> usize {
    n.div_ceil(LANES)
}

/// `a * b + c`; in one step where the build has the instruction (it does, see
/// `.cargo/config.toml`), as a call would cost more than all the rest.
#[inline(always)]
fn fma(a: f32, b: f32, c: f32) -> f32 {
    if cfg!(target_feature = "fma") {
        a.mul_add(b, c)
    } else {
        a * b + c
    }
}

/// e^x to within 4e-7 of itself, in steps the compiler can do eight at a time.
#[inline(always)]
fn exp(x: f32) -> f32 {
    // Adding this leaves the nearest whole number in the lowest bits.
    const ROUND: f32 = 12_582_912.0;
    let x = x.max(-87.0).min(88.0);
    let shifted = fma(x, std::f32::consts::LOG2_E, ROUND);
    let n = shifted - ROUND;
    let r = fma(n, 2.121_944_4e-4, fma(n, -0.693_359_4, x));
    let p = fma(r, 1.987_569_1e-4, 1.398_199_9e-3);
    let p = fma(p, r, 8.333_452e-3);
    let p = fma(p, r, 4.166_579_6e-2);
    let p = fma(p, r, 1.666_666_5e-1);
    let p = fma(p, r, 0.5);
    let p = fma(p * r, r, r) + 1.0;
    p * f32::from_bits(shifted.to_bits().wrapping_add(127) << 23)
}

#[inline(always)]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + exp(-x))
}

#[inline(always)]
fn tanh(x: f32) -> f32 {
    1.0 - 2.0 / (1.0 + exp(2.0 * x))
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    None,
    Relu,
    Tanh,
    Silu,
    Sigmoid,
    Exp,
}

#[inline(always)]
fn each(v: &mut [Lane], f: impl Fn(f32) -> f32) {
    for lane in v {
        for x in lane {
            *x = f(*x).max(-LIMIT).min(LIMIT);
        }
    }
}

/// The end of every layer: the activation, the limit, zeros behind the `n`.
fn finish(v: &mut [Lane], n: usize, act: Act) {
    match act {
        Act::None => each(v, |x| x),
        Act::Relu => each(v, |x| x.max(0.0)),
        Act::Tanh => each(v, tanh),
        Act::Silu => each(v, |x| x * sigmoid(x)),
        Act::Sigmoid => each(v, sigmoid),
        Act::Exp => each(v, exp),
    }
    v.as_flattened_mut()[n..].fill(0.0);
}

fn total(v: &[Lane]) -> f32 {
    let mut sum = ZERO;
    for lane in v {
        for l in 0..LANES {
            sum[l] += lane[l];
        }
    }
    sum.iter().sum()
}

/// Rows of weights with a bias: for every 8 rows a run of blocks, each the
/// weights of 4 columns.
struct Matrix {
    /// Blocks in a run.
    run: usize,
    weights: Vec<[Lane; 4]>,
    bias: Vec<Lane>,
}

impl Matrix {
    fn new(rows: usize, columns: usize) -> Self {
        let run = columns.div_ceil(4);
        Self {
            run,
            weights: vec![[ZERO; 4]; run * lanes(rows)],
            bias: vec![ZERO; lanes(rows)],
        }
    }

    fn set(&mut self, row: usize, column: usize, weight: f32) {
        self.weights[row / LANES * self.run + column / 4][column % 4][row % LANES] = weight;
    }

    #[inline]
    fn apply(&self, x: &[Lane], out: &mut [Lane]) {
        let (x, _) = x.as_flattened().as_chunks::<4>();
        for ((run, bias), out) in self
            .weights
            .chunks_exact(self.run)
            .zip(&self.bias)
            .zip(out.iter_mut())
        {
            // Four sums that do not wait for one another.
            let mut sums = [*bias, ZERO, ZERO, ZERO];
            for (block, x) in run.iter().zip(x) {
                for i in 0..4 {
                    for l in 0..LANES {
                        sums[i][l] = fma(block[i][l], x[i], sums[i][l]);
                    }
                }
            }
            for l in 0..LANES {
                out[l] = (sums[0][l] + sums[1][l]) + (sums[2][l] + sums[3][l]);
            }
        }
    }
}

enum Op {
    Dense(Matrix),
    /// The three gates' sums lie one after the other, each from a lane of its own.
    Gru {
        x: Matrix,
        h: Matrix,
        from_x: Vec<Lane>,
        from_h: Vec<Lane>,
    },
    /// `ring` holds the last `span` inputs, the newest at `at`.
    Conv {
        m: Matrix,
        ring: Vec<Lane>,
        window: Vec<Lane>,
        span: usize,
        apart: usize,
        at: usize,
    },
    Norm {
        eps: f32,
        gain: Vec<Lane>,
        bias: Vec<Lane>,
    },
    Sum,
    Product,
    /// `first` numbers of `a`, then those of `b`.
    Join {
        first: usize,
    },
    Copy,
}

struct Layer {
    op: Op,
    act: Act,
    a: usize,
    b: usize,
    n: usize,
}

/// `(x - offset) * scale` for an input, `x * scale + offset` for an output.
struct Range {
    scale: f32,
    offset: f32,
    low: f32,
    high: f32,
}

/// See the head of this file.
pub struct Net {
    inputs: Vec<Range>,
    layers: Vec<Layer>,
    outputs: Vec<Range>,
    /// The scaled inputs, then what each layer made last (a gated layer's state).
    values: Vec<Vec<Lane>>,
}

impl Net {
    /// The network in `file`, with nothing remembered; or why there is none.
    pub fn load(file: &[u8]) -> Result<Self, &'static str> {
        if file.len() > LARGEST_FILE {
            return Err("the file is too large");
        }
        let mut r = Reader(file);
        if r.bytes(4)? != b"XNET" {
            return Err("not a file of weights");
        }
        if r.count()? != 1 {
            return Err("a version of the file this build does not know");
        }
        let sum = r.count()?;
        if sum != crc32(r.0) as usize {
            return Err("the check sum is wrong");
        }
        let (inputs, outputs, layers) = (r.count()?, r.count()?, r.count()?);
        if !(1..=WIDEST).contains(&inputs) || !(1..=MOST_LAYERS).contains(&layers) {
            return Err("no inputs or layers, or too many");
        }
        let inputs = r.ranges(inputs, true)?;
        let mut sizes = vec![inputs.len()];
        let mut list = Vec::with_capacity(layers);
        let mut history_left = HISTORY_LANES;
        for _ in 0..layers {
            let layer = r.layer(&sizes, &mut history_left)?;
            sizes.push(layer.n);
            list.push(layer);
        }
        if sizes.last() != Some(&outputs) {
            return Err("the last layer does not make the outputs");
        }
        let outputs = r.ranges(outputs, false)?;
        if !r.0.is_empty() {
            return Err("the file goes on after its end");
        }
        let values = sizes.iter().map(|&n| vec![ZERO; lanes(n)]).collect();
        Ok(Self {
            inputs,
            layers: list,
            outputs,
            values,
        })
    }

    /// How many inputs a step takes. To be checked once, after `load`.
    pub fn inputs(&self) -> usize {
        self.inputs.len()
    }

    /// How many outputs a step gives. To be checked once, after `load`.
    pub fn outputs(&self) -> usize {
        self.outputs.len()
    }

    /// Whether a step also goes by the frames before it: then each frame is to be
    /// given once.
    pub fn remembers(&self) -> bool {
        self.layers.iter().any(|layer| match layer.op {
            Op::Gru { .. } => true,
            Op::Conv { span, .. } => span > 1,
            _ => false,
        })
    }

    /// Forgets all frames so far.
    pub fn reset(&mut self) {
        for value in &mut self.values {
            value.fill(ZERO);
        }
        for layer in &mut self.layers {
            if let Op::Conv { ring, .. } = &mut layer.op {
                ring.fill(ZERO);
            }
        }
    }

    /// One frame. `false`, and nothing done, if the slices are not as long as
    /// [`Net::inputs`] and [`Net::outputs`] say.
    pub fn step(&mut self, inputs: &[f32], outputs: &mut [f32]) -> bool {
        if inputs.len() != self.inputs.len() || outputs.len() != self.outputs.len() {
            return false;
        }
        let first = self.values[0].as_flattened_mut();
        for ((v, &x), r) in first.iter_mut().zip(inputs).zip(&self.inputs) {
            let x = if x.is_nan() {
                r.offset
            } else {
                x.max(r.low).min(r.high)
            };
            *v = ((x - r.offset) * r.scale).max(-LIMIT).min(LIMIT);
        }
        for (i, layer) in self.layers.iter_mut().enumerate() {
            let (made, rest) = self.values.split_at_mut(i + 1);
            let (a, b, out) = (&made[layer.a][..], &made[layer.b][..], &mut rest[0][..]);
            layer.run(a, b, out);
        }
        let last = self.values[self.layers.len()].as_flattened();
        for ((y, &v), r) in outputs.iter_mut().zip(last).zip(&self.outputs) {
            *y = (v * r.scale + r.offset).max(r.low).min(r.high);
        }
        true
    }
}

impl Layer {
    fn run(&mut self, a: &[Lane], b: &[Lane], out: &mut [Lane]) {
        match &mut self.op {
            Op::Dense(m) => m.apply(a, out),
            Op::Gru {
                x,
                h,
                from_x,
                from_h,
            } => {
                x.apply(a, from_x);
                h.apply(out, from_h);
                let size = out.len();
                let (reset_x, rest) = from_x.split_at(size);
                let (keep_x, new_x) = rest.split_at(size);
                let (reset_h, rest) = from_h.split_at(size);
                let (keep_h, new_h) = rest.split_at(size);
                for i in 0..size {
                    for l in 0..LANES {
                        let reset = sigmoid(reset_x[i][l] + reset_h[i][l]);
                        let keep = sigmoid(keep_x[i][l] + keep_h[i][l]);
                        let new = tanh(fma(reset, new_h[i][l], new_x[i][l]));
                        out[i][l] = fma(keep, out[i][l] - new, new);
                    }
                }
            }
            Op::Conv {
                m,
                ring,
                window,
                span,
                apart,
                at,
            } => {
                let size = a.len();
                *at = if *at + 1 == *span { 0 } else { *at + 1 };
                ring[*at * size..][..size].copy_from_slice(a);
                let mut from = *at;
                for part in window.chunks_exact_mut(size) {
                    part.copy_from_slice(&ring[from * size..][..size]);
                    from = if from >= *apart {
                        from - *apart
                    } else {
                        from + *span - *apart
                    };
                }
                m.apply(window, out);
            }
            Op::Norm { eps, gain, bias } => {
                let n = self.n as f32;
                let mean = total(a) / n;
                for (out, a) in out.iter_mut().zip(a) {
                    for l in 0..LANES {
                        out[l] = a[l] - mean;
                    }
                }
                // What lies behind the end is no part of the variance.
                out.as_flattened_mut()[self.n..].fill(0.0);
                let mut squares = ZERO;
                for out in out.iter() {
                    for l in 0..LANES {
                        squares[l] = fma(out[l], out[l], squares[l]);
                    }
                }
                let by = 1.0 / (squares.iter().sum::<f32>() / n + *eps).sqrt();
                for ((out, gain), bias) in out.iter_mut().zip(gain).zip(bias) {
                    for l in 0..LANES {
                        out[l] = fma(out[l] * by, gain[l], bias[l]);
                    }
                }
            }
            Op::Sum => {
                for ((out, a), b) in out.iter_mut().zip(a).zip(b) {
                    for l in 0..LANES {
                        out[l] = a[l] + b[l];
                    }
                }
            }
            Op::Product => {
                for ((out, a), b) in out.iter_mut().zip(a).zip(b) {
                    for l in 0..LANES {
                        out[l] = a[l] * b[l];
                    }
                }
            }
            Op::Join { first } => {
                let (one, two) = out.as_flattened_mut()[..self.n].split_at_mut(*first);
                one.copy_from_slice(&a.as_flattened()[..one.len()]);
                two.copy_from_slice(&b.as_flattened()[..two.len()]);
            }
            Op::Copy => out.copy_from_slice(a),
        }
        finish(out, self.n, self.act);
    }
}

/// What is left of the file.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let (now, rest) = self
            .0
            .split_at_checked(n)
            .ok_or("the file ends too early")?;
        self.0 = rest;
        Ok(now)
    }

    fn count(&mut self) -> Result<usize, &'static str> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    }

    fn number(&mut self, limit: f32) -> Result<f32, &'static str> {
        let x = f32::from_bits(self.count()? as u32);
        if x.abs() <= limit {
            Ok(x)
        } else {
            Err("a number in the file is out of range")
        }
    }

    fn lanes(&mut self, n: usize) -> Result<Vec<Lane>, &'static str> {
        let mut v = vec![ZERO; lanes(n)];
        for x in &mut v.as_flattened_mut()[..n] {
            *x = self.number(LIMIT)?;
        }
        Ok(v)
    }

    fn ranges(&mut self, n: usize, input: bool) -> Result<Vec<Range>, &'static str> {
        let mut list = Vec::with_capacity(n);
        for _ in 0..n {
            let (one, two) = (self.number(WIDE)?, self.number(WIDE)?);
            let (offset, scale) = if input { (one, two) } else { (two, one) };
            let (low, high) = (self.number(WIDE)?, self.number(WIDE)?);
            if low > high {
                return Err("a range in the file is upside down");
            }
            list.push(Range {
                scale,
                offset,
                low,
                high,
            });
        }
        Ok(list)
    }

    /// `rows` by `columns` weights without their bias. `place` says where the
    /// file's row and column lie in the padded matrix of `size`.
    fn matrix(
        &mut self,
        (rows, columns): (usize, usize),
        size: (usize, usize),
        bits: usize,
        place: impl Fn(usize, usize) -> (usize, usize),
    ) -> Result<Matrix, &'static str> {
        // Before anything of that size is allocated.
        // The widest convolution has 1024 * 1024 columns. Its unpadded
        // matrix can reach 2^32 bytes, so compare one row at a time.
        let row_bytes = if bits == 8 { 4 + columns } else { columns * 4 };
        if self.0.len() / row_bytes < rows {
            return Err("the file ends too early");
        }
        let mut scales = Vec::new();
        if bits == 8 {
            for _ in 0..rows {
                scales.push(self.number(LIMIT / 128.0)?);
            }
        }
        let mut m = Matrix::new(size.0, size.1);
        for row in 0..rows {
            for column in 0..columns {
                let weight = match scales.get(row) {
                    Some(scale) => scale * f32::from(self.bytes(1)?[0] as i8),
                    None => self.number(LIMIT)?,
                };
                let (row, column) = place(row, column);
                m.set(row, column, weight);
            }
        }
        Ok(m)
    }

    /// The biases of three gates, each from a lane of its own.
    fn gates(&mut self, n: usize) -> Result<Vec<Lane>, &'static str> {
        let mut all = self.lanes(n)?;
        all.extend(self.lanes(n)?);
        all.extend(self.lanes(n)?);
        Ok(all)
    }

    fn layer(&mut self, sizes: &[usize], history_left: &mut usize) -> Result<Layer, &'static str> {
        const FIT: &str = "a layer does not fit the one before it";
        let (kind, act, a, b) = (self.count()?, self.count()?, self.count()?, self.count()?);
        let (n, k, d, bits) = (self.count()?, self.count()?, self.count()?, self.count()?);
        let act = match act {
            0 => Act::None,
            1 => Act::Relu,
            2 => Act::Tanh,
            3 => Act::Silu,
            4 => Act::Sigmoid,
            5 => Act::Exp,
            _ => return Err("an activation this build does not know"),
        };
        let (Some(&from_a), Some(&from_b)) = (sizes.get(a), sizes.get(b)) else {
            return Err("a layer reads a value made after it");
        };
        if !(1..=WIDEST).contains(&n) {
            return Err("a layer is empty or too wide");
        }
        if kind <= 2 && bits != 8 && bits != 32 {
            return Err("weights of neither 8 nor 32 bits");
        }
        let op = match kind {
            0 => {
                let mut m = self.matrix((n, from_a), (n, from_a), bits, |r, c| (r, c))?;
                m.bias = self.lanes(n)?;
                Op::Dense(m)
            }
            1 => {
                if act != Act::None {
                    return Err("an activation on a layer's memory");
                }
                let wide = lanes(n) * LANES;
                let gate = |r: usize, c: usize| (r / n * wide + r % n, c);
                let mut x = self.matrix((3 * n, from_a), (3 * wide, from_a), bits, gate)?;
                let mut h = self.matrix((3 * n, n), (3 * wide, n), bits, gate)?;
                x.bias = self.gates(n)?;
                h.bias = self.gates(n)?;
                let sums = vec![ZERO; 3 * lanes(n)];
                Op::Gru {
                    x,
                    h,
                    from_x: sums.clone(),
                    from_h: sums,
                }
            }
            2 => {
                if !(1..=LONGEST).contains(&k) || !(1..=LONGEST).contains(&d) {
                    return Err("a convolution over no frames, or too many");
                }
                let span = (k - 1) * d + 1;
                if span > LONGEST {
                    return Err("a convolution over no frames, or too many");
                }
                let kept = span * lanes(from_a);
                *history_left = history_left
                    .checked_sub(kept)
                    .ok_or("the convolution history is too large")?;
                let wide = lanes(from_a) * LANES;
                let mut m = self.matrix((n, k * from_a), (n, k * wide), bits, |r, c| {
                    (r, c / from_a * wide + c % from_a)
                })?;
                m.bias = self.lanes(n)?;
                let ring = vec![ZERO; kept];
                let window = vec![ZERO; k * lanes(from_a)];
                // Over one frame alone the ring is that frame, and nothing lies apart.
                Op::Conv {
                    m,
                    ring,
                    window,
                    span,
                    apart: d % span,
                    at: 0,
                }
            }
            3 if n == from_a => {
                let eps = self.number(1.0)?;
                if eps < 1e-12 {
                    return Err("a layer norm that may divide by nothing");
                }
                Op::Norm {
                    eps,
                    gain: self.lanes(n)?,
                    bias: self.lanes(n)?,
                }
            }
            4 if n == from_a && n == from_b => Op::Sum,
            5 if n == from_a && n == from_b => Op::Product,
            6 if n == from_a + from_b => Op::Join { first: from_a },
            7 if n == from_a => Op::Copy,
            3..=7 => return Err(FIT),
            _ => return Err("a layer this build does not know"),
        };
        Ok(Layer { op, act, a, b, n })
    }
}

/// The check sum of zlib, bit by bit: 100 KB once, at the start.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |sum, &b| {
        (0..8).fold(sum ^ u32::from(b), |s, _| {
            (s >> 1) ^ (0xEDB8_8320 & (s & 1).wrapping_neg())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by `tools/neural/test_netfile.py`: a net with every kind of layer
    /// and activation, in 32 and in 8 bits, and what torch makes of 40 frames of
    /// inputs, both as plain `f32`.
    const FULL: &[u8] = include_bytes!("testdata/net32.bin");
    const SMALL: &[u8] = include_bytes!("testdata/net8.bin");
    const FRAMES: &[u8] = include_bytes!("testdata/inputs.bin");
    const WANTED: [&[u8]; 2] = [
        include_bytes!("testdata/want32.bin"),
        include_bytes!("testdata/want8.bin"),
    ];

    fn floats(bytes: &[u8]) -> Vec<f32> {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| f32::from_le_bytes(b))
            .collect()
    }

    fn run(net: &mut Net, frames: &[f32]) -> Vec<f32> {
        let mut all = Vec::new();
        for frame in frames.chunks_exact(net.inputs()) {
            let mut y = vec![f32::NAN; net.outputs()];
            assert!(net.step(frame, &mut y));
            all.extend(y);
        }
        all
    }

    /// The same bytes with a check sum that fits them.
    fn signed(mut file: Vec<u8>) -> Vec<u8> {
        let sum = crc32(&file[12..]);
        file[8..12].copy_from_slice(&sum.to_le_bytes());
        file
    }

    #[test]
    fn does_what_torch_does() {
        for (file, want) in [FULL, SMALL].into_iter().zip(WANTED) {
            let mut net = Net::load(file).unwrap();
            let (got, want) = (run(&mut net, &floats(FRAMES)), floats(want));
            assert_eq!(got.len(), want.len());
            for (i, (got, want)) in got.iter().zip(&want).enumerate() {
                assert!(
                    (got - want).abs() <= 2e-5 * want.abs().max(1.0),
                    "{i}: {got} {want}"
                );
            }
        }
    }

    #[test]
    fn reset_forgets_everything() {
        let mut net = Net::load(FULL).unwrap();
        let first = run(&mut net, &floats(FRAMES));
        assert_ne!(run(&mut net, &floats(FRAMES)), first);
        net.reset();
        assert_eq!(run(&mut net, &floats(FRAMES)), first);
    }

    #[test]
    fn bad_inputs_do_no_harm() {
        let mut net = Net::load(FULL).unwrap();
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN,
            1e-45,
            -0.0,
        ];
        for shift in 0..100 {
            let frame: Vec<f32> = (0..net.inputs())
                .map(|i| bad[(i * (shift + 1) + shift) % bad.len()])
                .collect();
            for y in run(&mut net, &frame) {
                assert!(y.is_finite());
            }
        }
        // NaN is the average.
        let average: Vec<f32> = net.inputs.iter().map(|r| r.offset).collect();
        net.reset();
        let want = run(&mut net, &average);
        net.reset();
        assert_eq!(run(&mut net, &vec![f32::NAN; average.len()]), want);
        // Slices of a wrong length are left alone.
        let mut y = vec![7.0; net.outputs()];
        assert!(!net.step(&average[1..], &mut y));
        assert!(!net.step(&average, &mut y[1..]));
        assert!(y.iter().all(|&y| y == 7.0));
    }

    #[test]
    fn a_wrong_file_is_no_network() {
        assert!(Net::load(&[]).is_err());
        for file in [FULL, SMALL] {
            for n in 0..file.len() {
                if n % 13 == 0 {
                    assert!(Net::load(&file[..n]).is_err(), "{n} bytes");
                }
                let mut file = file.to_vec();
                file[n] ^= 1 << (n % 8);
                assert!(Net::load(&file).is_err(), "byte {n}");
            }
        }
        // Cut short or too long, with a check sum that fits.
        for n in (12..FULL.len()).step_by(4) {
            assert!(Net::load(&signed(FULL[..n].to_vec())).is_err(), "{n} bytes");
        }
        let mut longer = FULL.to_vec();
        longer.push(0);
        assert!(Net::load(&signed(longer)).is_err());
    }

    /// Nonsense with a check sum that fits: refused, or a network that still
    /// gives numbers.
    #[test]
    fn distant_taps_share_one_history_budget() {
        // Each layer reads the input directly, two taps 1023 frames apart.
        let mut file = Vec::new();
        for _ in 0..2 {
            for field in [2u32, 0, 0, 0, 1, 2, 1023, 8] {
                file.extend(field.to_le_bytes());
            }
            file.resize(file.len() + 4 + 2 * WIDEST + 4, 0);
        }
        let mut reader = Reader(&file);
        let mut left = HISTORY_LANES;
        assert!(reader.layer(&[WIDEST], &mut left).is_ok());
        assert_eq!(left, 0);
        assert!(matches!(
            reader.layer(&[WIDEST], &mut left),
            Err("the convolution history is too large")
        ));
    }

    #[test]
    fn nonsense_neither_panics_nor_gives_nan() {
        let mut loaded = 0;
        for file in [FULL, SMALL] {
            for i in 12..file.len() {
                for with in [0x7f, 0xff, file[i] ^ 1] {
                    let mut file = file.to_vec();
                    file[i] = with;
                    let Ok(mut net) = Net::load(&signed(file)) else {
                        continue;
                    };
                    loaded += 1;
                    let frames = vec![1e9; net.inputs() * 3];
                    assert!(
                        run(&mut net, &frames).iter().all(|y| y.is_finite()),
                        "byte {i}"
                    );
                }
            }
        }
        assert!(loaded > 1000, "{loaded}");
    }

    #[test]
    fn functions_are_close() {
        for i in -9000..=9000 {
            let x = i as f32 * 0.01;
            let near = |got: f32, want: f64| (f64::from(got) - want).abs() < 3e-7;
            let wide = f64::from(x);
            assert!(near(tanh(x), wide.tanh()), "tanh {x}");
            assert!(near(sigmoid(x), 1.0 / (1.0 + (-wide).exp())), "sigmoid {x}");
            if (-87.0..=88.0).contains(&x) {
                assert!(
                    (f64::from(exp(x)) / wide.exp() - 1.0).abs() < 4e-7,
                    "exp {x}"
                );
            }
        }
    }
}
